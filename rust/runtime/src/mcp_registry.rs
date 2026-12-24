mod spec;
mod store;

use crate::artifacts::{
    canonical,
    files::{regular_or_missing, Directory},
};
use crate::extensions::catalog;
use anyhow::{anyhow, ensure, Context, Result};
use hmac::{Hmac, Mac};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

pub(crate) use spec::resource as validate_resource;
pub use spec::{spec_digest, validate_spec};
pub use store::RegistrationStamp;

pub(crate) fn installed_spec(descriptor: &Value) -> Result<Value> {
    spec::normalize(field(descriptor, "id")?, descriptor, true)
}

pub type CredentialLookup = Arc<dyn Fn(&CredentialRequest) -> Result<Option<String>> + Send + Sync>;

pub struct CredentialRequest {
    pub server_id: String,
    pub chat_id: String,
    pub generation: u64,
    pub package_id: String,
    pub package_digest: String,
    pub descriptor_digest: String,
    pub destination: String,
    pub transport: String,
    pub target: String,
    pub name: String,
    pub reference: String,
}

#[derive(Clone)]
pub struct McpRegistry {
    database: PathBuf,
    db: Arc<Mutex<Connection>>,
    credentials: Option<CredentialLookup>,
    key: Arc<[u8; 32]>,
}

fn digest(spec: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(canonical(spec.clone())?)))
}

fn chat_scope(chat: &str) -> Result<()> {
    ensure!(
        chat.len() <= 512 && chat.trim() == chat && !chat.chars().any(char::is_control),
        "invalid MCP chat identity"
    );
    Ok(())
}

fn field<'a>(row: &'a Value, field: &str) -> Result<&'a str> {
    row[field]
        .as_str()
        .filter(|v| !v.is_empty())
        .context("invalid MCP server identity")
}

pub(crate) fn open_connector_db(data_root: &Path, name: &str) -> Result<(PathBuf, Connection)> {
    ensure!(
        matches!(name, "extensions.sqlite3" | "mcp-requests.sqlite3"),
        "invalid MCP database"
    );
    let directory = Directory::open(&data_root.join("extensions"), true)?;
    let database = directory.path.join(name);
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let path = directory.path.join(format!("{name}{suffix}"));
        if regular_or_missing(&path)? {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(
                    path.symlink_metadata()?.nlink() == 1,
                    "shared MCP database file"
                );
            }
        }
    }
    let db = Connection::open_with_flags(
        &database,
        OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;",
    )?;
    Ok((database, db))
}

impl McpRegistry {
    pub fn open(data_root: &Path) -> Result<Self> {
        let (database, db) = open_connector_db(data_root, "extensions.sqlite3")?;
        db.execute_batch(include_str!("mcp_registry/schema.sql"))?;
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|_| anyhow!("MCP registry key unavailable"))?;
        Ok(Self {
            database,
            db: Arc::new(Mutex::new(db)),
            credentials: None,
            key: Arc::new(key),
        })
    }

    pub fn database(&self) -> &Path {
        &self.database
    }

    pub fn owns(&self, data_root: &Path) -> bool {
        Directory::open(&data_root.join("extensions"), false)
            .is_ok_and(|d| d.path.join("extensions.sqlite3") == self.database)
    }

    pub fn with_credentials(mut self, lookup: CredentialLookup) -> Self {
        self.credentials = Some(lookup);
        self
    }

    fn installed(&self, row: &Value) -> Result<Option<(Value, Value)>> {
        let id = field(row, "id")?;
        let descriptor = &row["descriptor"];
        let package = field(row, "package_digest")?;
        let package_id = field(row, "package_id")?;
        spec::identifier(package_id)?;
        ensure!(
            package.len() == 64
                && package.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
                && row["kind"] == "mcp_server"
                && descriptor["id"] == id,
            "invalid MCP server contribution"
        );
        let hash = digest(descriptor)?;
        ensure!(
            row["descriptor_digest"] == hash,
            "MCP descriptor digest changed"
        );
        let source = self
            .database
            .parent()
            .unwrap()
            .join("packages")
            .join(package)
            .join("source");
        if let Some(root) = row.get("package_root") {
            ensure!(
                root.as_str().is_some_and(|path| Path::new(path) == source),
                "invalid MCP package root"
            );
        }
        let Ok(spec) = installed_spec(descriptor) else {
            return Ok(None);
        };
        let public = json!({"id":id,"package_id":package_id,"package_digest":package,
            "kind":"mcp_server","descriptor_digest":hash,
            "descriptor":{"id":id,"transport":spec["transport"]}});
        Ok(Some((public, spec)))
    }

    pub fn resolve(&self, chat: &str, installed: Vec<Value>) -> Result<Vec<Value>> {
        chat_scope(chat)?;
        self.ensure_owner(chat)?;
        ensure!(
            installed.len() <= store::MAX_SERVERS,
            "too many installed MCP servers"
        );
        let mut result = BTreeMap::new();
        let mut reserved = BTreeSet::new();
        for server in installed {
            let id = field(&server, "id")?.to_owned();
            ensure!(
                reserved.insert(id.clone()),
                "duplicate MCP server identifier"
            );
            if let Some((row, _)) = self.installed(&server)? {
                result.insert(id, row);
            }
        }
        for server in self.enabled()? {
            ensure!(
                !reserved.contains(&server.id),
                "duplicate MCP server identifier"
            );
            if server.spec.is_some() {
                result.insert(server.id.clone(), server.row()?);
            }
        }
        ensure!(result.len() <= store::MAX_SERVERS, "too many MCP servers");
        Ok(result.into_values().collect())
    }

    fn selected(&self, chat: &str, row: &Value) -> Result<Value> {
        let id = field(row, "id")?;
        spec::identifier(id)?;
        if row.get("descriptor").is_some() {
            ensure!(!self.direct_exists(id)?, "duplicate MCP server identifier");
            let installed = catalog::resolved(self.database.parent().unwrap(), "mcp_server", chat)
                .map_err(|_| anyhow!("MCP extension registration unavailable"))?;
            let mut matches = installed.into_iter().filter(|item| item["id"] == id);
            let current = matches
                .next()
                .context("MCP extension registration unavailable")?;
            let (safe, spec) = self
                .installed(&current)?
                .context("MCP extension configuration unavailable")?;
            ensure!(
                matches.next().is_none() && safe == *row,
                "MCP extension registration changed"
            );
            Ok(spec)
        } else {
            let server = self.find_enabled(id)?;
            ensure!(server.row()? == *row, "MCP registration changed");
            server.spec.context("MCP registration unavailable")
        }
    }

    pub fn materialize(&self, chat: &str, row: &Value) -> Result<Value> {
        self.materialize_pinned(chat, row).map(|(value, _)| value)
    }

    pub fn materialize_pinned(&self, chat: &str, row: &Value) -> Result<(Value, String)> {
        chat_scope(chat)?;
        self.ensure_owner(chat)?;
        let mut spec = self.selected(chat, row)?;
        let id = field(row, "id")?;
        let refs = spec
            .as_object_mut()
            .unwrap()
            .remove("credential_refs")
            .unwrap_or_default();
        let mut injected = false;
        for target in ["env", "headers"] {
            let Some(names) = refs[target].as_object() else {
                continue;
            };
            for (name, item) in names {
                let (reference, prefix) = spec::reference(target, item)?;
                let destination = if target == "headers" {
                    field(&spec, "url")?
                } else {
                    spec["command"][0]
                        .as_str()
                        .context("missing MCP executable")?
                };
                let request = CredentialRequest {
                    server_id: id.into(),
                    chat_id: chat.into(),
                    generation: row["registry_generation"].as_u64().unwrap_or_default(),
                    package_id: row["package_id"].as_str().unwrap_or_default().into(),
                    package_digest: row["package_digest"].as_str().unwrap_or_default().into(),
                    descriptor_digest: field(row, "descriptor_digest")?.into(),
                    destination: destination.into(),
                    transport: field(&spec, "transport")?.into(),
                    target: target.into(),
                    name: name.clone(),
                    reference: reference.into(),
                };
                let lookup = self
                    .credentials
                    .as_ref()
                    .context("MCP credential unavailable")?;
                let value = lookup(&request)
                    .ok()
                    .flatten()
                    .context("MCP credential unavailable")?;
                self.ensure_owner(chat)?;
                spec::secret(target, &value)?;
                spec[target][name] = format!("{prefix}{value}").into();
                injected = true;
            }
        }
        if injected {
            self.selected(chat, row)?;
            if let Some(headers) = refs["headers"].as_object() {
                spec["_private_headers"] = json!(headers.keys().collect::<Vec<_>>());
            }
        }
        spec["id"] = id.into();
        let mut materialized = row.clone();
        if row.get("descriptor").is_some() {
            let root = self
                .database
                .parent()
                .unwrap()
                .join("packages")
                .join(field(row, "package_digest")?)
                .join("source");
            materialized["package_root"] = json!(Directory::open(&root, false)?.path);
            materialized["descriptor"] = spec;
        } else {
            materialized
                .as_object_mut()
                .unwrap()
                .extend(std::mem::take(spec.as_object_mut().unwrap()));
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key.as_slice())
            .map_err(|_| anyhow!("MCP session key unavailable"))?;
        mac.update(chat.as_bytes());
        mac.update(&[0]);
        mac.update(&canonical(materialized.clone())?);
        Ok((materialized, format!("{:x}", mac.finalize().into_bytes())))
    }
}
