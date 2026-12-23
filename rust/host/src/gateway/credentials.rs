use super::{config, store, text, CredentialResolver, Gateway, State};
use crate::credentials::CredentialStore;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use zeroize::Zeroizing;

type Fields = BTreeMap<String, Vec<String>>;
const LIMIT: u64 = 16 << 20;
const NAME: &str = "messaging_credentials.json";
const SAVE_ERROR: &str = "Could not save the messaging credential change.";
const REFRESH_ERROR: &str = "The change was saved. The messaging gateway could not refresh.";
const RESTART: &str = "The change was saved. Restart messaging to reconnect this adapter.";
pub(super) const UNAVAILABLE: &str = "Messaging credentials are unavailable.";

#[derive(Clone)]
pub struct MessagingCredentials {
    path: PathBuf,
    definitions: Arc<Fields>,
    store: Arc<CredentialStore>,
    writes: Arc<Mutex<()>>,
}

pub struct OperatorCredentials(MessagingCredentials);

fn authority(data: &Value) -> Result<[u8; 32]> {
    let prefix = if cfg!(windows) { "dpapi:" } else { "fernet:" };
    for row in data["values"].as_object().context(UNAVAILABLE)?.values() {
        for item in row.as_object().context(UNAVAILABLE)?.values() {
            let token = item.as_str().context(UNAVAILABLE)?;
            ensure!(
                token.is_empty() || token.strip_prefix(prefix).is_some_and(|s| !s.is_empty()),
                UNAVAILABLE
            );
        }
    }
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, data)?;
    Ok(digest.finalize().into())
}

impl OperatorCredentials {
    pub(super) fn list(&self) -> Result<Fields> {
        self.0.list()
    }

    pub(super) fn authority(&self) -> Result<[u8; 32]> {
        authority(&self.0.read()?)
    }

    pub(super) fn live_key(&self, name: &str) -> Result<[u8; 32]> {
        let document = self.0.read()?;
        let field = self.0.primary(name)?;
        let value = document["values"][name][field]
            .as_str()
            .filter(|s| !s.is_empty() && protected(s))
            .context(UNAVAILABLE)?;
        Ok(Sha256::digest(value.as_bytes()).into())
    }

    pub(super) fn open_live(&self, name: &str, expected: &[u8; 32]) -> Result<Zeroizing<String>> {
        let document = self.0.read()?;
        ensure!(authority(&document)? == *expected, UNAVAILABLE);
        self.0.resolve_in(name, &document)?.context(UNAVAILABLE)
    }

    pub(super) fn permits_setup(&self) -> bool {
        let path = &self.0.path;
        match store::check(path, false) {
            Ok(true) => true,
            Ok(false) => matches!(
                store::check(&path.with_file_name("connector_auth.json"), false),
                Ok(false)
            ),
            Err(_) => false,
        }
    }

    pub(super) fn save_reviewed(
        &self,
        name: &str,
        secret: Option<&str>,
        expected: [u8; 32],
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        ensure!(matches!(name, "telegram" | "discord"), UNAVAILABLE);
        let field = self.0.primary(name)?;
        self.0.update_checked(
            |doc| {
                ensure!(
                    self.permits_setup() && authority(doc)? == expected,
                    UNAVAILABLE
                );
                check()
            },
            |values| {
                if let Some(value) = secret {
                    values[name][field] = self.0.store.seal(value)?.encoded().into();
                } else {
                    let row = values[name].as_object_mut().context(UNAVAILABLE)?;
                    row.remove(field).context(UNAVAILABLE)?;
                    if row.is_empty() {
                        values.as_object_mut().context(UNAVAILABLE)?.remove(name);
                    }
                }
                Ok(())
            },
        )
    }
}

fn fields(definition: &Value) -> Vec<String> {
    definition["fields"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["secret"] == true)
        .map(|f| text(f, "key").to_owned())
        .collect()
}

fn normalize(adapter: &str) -> String {
    adapter.trim().to_ascii_lowercase().replace('-', "_")
}

fn protected(v: &str) -> bool {
    v.is_empty() || v.starts_with("dpapi:") || v.starts_with("fernet:")
}

impl MessagingCredentials {
    pub fn open(profile: impl AsRef<Path>, store: Arc<CredentialStore>) -> Result<Self> {
        let root = profile.as_ref();
        ensure!(
            root.is_absolute() && root.is_dir(),
            "invalid messaging credential profile"
        );
        let path = root.canonicalize()?.join("config").join(NAME);
        let catalog: Vec<Value> = serde_json::from_str(include_str!("catalog.json"))?;
        let definitions = catalog
            .iter()
            .map(|row| (text(row, "id").to_string(), fields(row)))
            .collect();
        Ok(Self {
            path,
            definitions: Arc::new(definitions),
            store,
            writes: Arc::new(Mutex::new(())),
        })
    }

    pub fn operator(&self) -> OperatorCredentials {
        OperatorCredentials(self.clone())
    }

    pub fn resolver(&self) -> CredentialResolver {
        let service = self.clone();
        Arc::new(move |adapter| service.resolve_in(adapter, &service.read()?))
    }

    fn resolve_in(&self, adapter: &str, document: &Value) -> Result<Option<Zeroizing<String>>> {
        ensure!(
            matches!(adapter, "telegram" | "discord"),
            "unsupported messaging link"
        );
        let key = self.primary(adapter)?;
        let Some(value) = document["values"][adapter][key]
            .as_str()
            .filter(|v| !v.is_empty())
        else {
            return Ok(None);
        };
        let bytes = self.store.unseal(value)?;
        let token = std::str::from_utf8(&bytes)
            .ok()
            .context("invalid messaging credential")?;
        Ok(Some(Zeroizing::new(token.to_owned())))
    }

    pub(super) fn plugin_fields(
        &self,
        state: &State,
        adapter: &str,
        reveal: bool,
    ) -> Result<(Value, [u8; 32])> {
        use sha2::{Digest, Sha256};
        ensure!(
            state
                .credentials
                .as_ref()
                .is_some_and(|c| c.0.path == self.path)
                && !matches!(adapter, "telegram" | "discord"),
            "invalid messaging credential authority"
        );
        let doc = self.read()?;
        let row = &doc["values"][adapter];
        let digest = Sha256::digest(serde_json::to_vec(row)?).into();
        let mut values = json!({});
        let mut token = Value::from("");
        if let Some(keys) = self.definitions.get(adapter) {
            let specs = state
                .catalog
                .iter()
                .find(|item| item["id"] == adapter)
                .and_then(|item| item["fields"].as_array())
                .context("messaging adapter unavailable")?;
            for (i, key) in keys.iter().enumerate() {
                let Some(value) = row[key].as_str().filter(|v| !v.is_empty()) else {
                    ensure!(
                        !specs
                            .iter()
                            .any(|s| s["key"] == *key && s["required"] == true),
                        "required messaging credential missing"
                    );
                    continue;
                };
                ensure!(protected(value), "unprotected messaging credential");
                if reveal {
                    let bytes = self.store.unseal(value)?;
                    let secret = std::str::from_utf8(&bytes).ok().context(UNAVAILABLE)?;
                    values[key] = secret.into();
                    if i == 0 {
                        token = secret.into();
                    }
                }
            }
        } else {
            ensure!(
                row.is_null(),
                "custom credential fields require an explicit schema"
            );
        }
        Ok((json!({"token": token, "credentials": values}), digest))
    }

    fn primary(&self, adapter: &str) -> Result<&str> {
        self.definitions
            .get(adapter)
            .and_then(|keys| keys.first())
            .map(String::as_str)
            .context("unknown messaging credential")
    }

    fn read(&self) -> Result<Value> {
        if !store::check(&self.path, false)? {
            return Ok(json!({"version":2,"values":{}}));
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(&self.path)?;
        let info = file.metadata()?;
        ensure!(
            info.is_file() && info.len() <= LIMIT,
            "invalid messaging credential file"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                info.uid() == unsafe { libc::getuid() }
                    && info.nlink() == 1
                    && info.mode() & 0o022 == 0,
                "untrusted messaging credential file"
            );
        }
        let mut bytes = Zeroizing::new(Vec::new());
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == info.len(),
            "messaging credential file changed"
        );
        let mut doc: Value = serde_json::from_slice(&bytes)
            .ok()
            .context("invalid messaging credential file")?;
        ensure!(doc.is_object(), "invalid messaging credentials");
        if doc.get("values").is_none() {
            ensure!(
                doc.get("version").is_none_or(|v| v == 1),
                "unsupported messaging credentials"
            );
            let legacy = doc
                .as_object_mut()
                .unwrap()
                .remove("tokens")
                .context("missing messaging credentials")?;
            let mut map = json!({});
            for (adapter, value) in legacy.as_object().context("invalid legacy credentials")? {
                ensure!(value.is_string(), "invalid legacy messaging credential");
                let key = self.primary(adapter).unwrap_or("token");
                map[adapter][key] = value.clone();
            }
            doc["values"] = map;
        } else {
            ensure!(
                doc.get("version").is_none_or(|v| v == 2) && doc.get("tokens").is_none(),
                "unsupported messaging credentials"
            );
        }
        doc["version"] = 2.into();
        for settings in doc["values"]
            .as_object()
            .context("invalid messaging credentials")?
            .values()
        {
            ensure!(
                settings
                    .as_object()
                    .is_some_and(|v| v.values().all(Value::is_string)),
                "invalid messaging credential record"
            );
        }
        Ok(doc)
    }

    pub fn list(&self) -> Result<Fields> {
        let data = self.read()?;
        let mut out = BTreeMap::new();
        for (name, defined) in self.definitions.iter() {
            let mut keys: Vec<_> = defined
                .iter()
                .filter(|key| {
                    data["values"][name][*key]
                        .as_str()
                        .is_some_and(|v| !v.is_empty())
                })
                .cloned()
                .collect();
            if !keys.is_empty() {
                keys.sort();
                out.insert(name.clone(), keys);
            }
        }
        Ok(out)
    }

    fn update(&self, change: impl FnOnce(&mut Value) -> Result<()>) -> Result<()> {
        self.update_checked(|_| Ok(()), change)
    }

    fn update_checked(
        &self,
        verify: impl Fn(&Value) -> Result<()>,
        change: impl FnOnce(&mut Value) -> Result<()>,
    ) -> Result<()> {
        let _guard = self
            .writes
            .lock()
            .map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
        store::check(&self.path, true)?;
        let guard_path = self
            .path
            .with_file_name(".native-messaging-credentials.lock");
        store::check(&guard_path, false)?;
        let lock = store::private_file(&guard_path, false)?;
        let _lock = crate::FileLock::acquire(lock).context("messaging credential store busy")?;
        let mut doc = self.read()?;
        let before = doc.clone();
        verify(&before)?;
        change(&mut doc["values"])?;
        if doc == before {
            return Ok(());
        }
        for fields in doc["values"].as_object().unwrap().values() {
            ensure!(
                fields
                    .as_object()
                    .is_some_and(|m| m.values().all(|v| v.as_str().is_some_and(protected))),
                "unprotected messaging credential"
            );
        }
        let bytes = serde_json::to_vec_pretty(&doc)?;
        ensure!(
            bytes.len() as u64 <= LIMIT,
            "messaging credentials too large"
        );
        let dir = self
            .path
            .parent()
            .context("invalid messaging credential path")?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        ensure!(
            self.read()? == before,
            "messaging credentials changed during save"
        );
        verify(&before)?;
        file.persist(&self.path)?;
        #[cfg(unix)]
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    }

    pub fn set(&self, adapter: &str, field: &str, value: &str) -> Result<()> {
        let name = normalize(adapter);
        let key = if field.is_empty() {
            self.primary(&name)?
        } else {
            field.trim()
        };
        ensure!(
            self.definitions
                .get(&name)
                .is_some_and(|keys| keys.iter().any(|item| item == key)),
            "invalid messaging credential field"
        );
        let encrypted = self.store.seal(value.trim())?;
        self.update(|values| {
            values[&name][key] = encrypted.encoded().into();
            Ok(())
        })
    }

    pub fn clear(&self, adapter: &str, field: &str) -> Result<()> {
        let name = normalize(adapter);
        let keys = self
            .definitions
            .get(&name)
            .context("invalid messaging credential adapter")?;
        ensure!(
            !keys.is_empty() && (field.is_empty() || keys.iter().any(|item| item == field)),
            "invalid messaging credential field"
        );
        self.update(|values| {
            let Some(m) = values.get_mut(&name).and_then(Value::as_object_mut) else {
                return Ok(());
            };
            m.retain(|key, _| {
                if field.is_empty() {
                    !keys.contains(key)
                } else {
                    key != field
                }
            });
            if m.is_empty() {
                values.as_object_mut().unwrap().remove(&name);
            }
            Ok(())
        })
    }
}

impl Gateway {
    pub fn with_credentials(self, hooks: OperatorCredentials) -> Result<Self> {
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
            ensure!(
                hooks.0.path == state.config.with_file_name(NAME)
                    && state.credentials.is_none()
                    && !state
                        .transports
                        .values()
                        .any(|weak| weak.strong_count() > 0),
                "messaging credential authority unavailable"
            );
            state.credentials = Some(hooks);
        }
        Ok(self)
    }
}

pub(super) struct Change {
    wire: Value,
    valid: bool,
    value: Option<Zeroizing<String>>,
}

impl Change {
    pub(super) fn parse(msg: &Value) -> Self {
        let operation = text(msg, "type");
        let adapter = normalize(text(msg, "adapter"));
        let field = text(msg, "field").trim();
        let valid = msg.get("field").is_none_or(Value::is_string)
            && msg.get("adapter").is_some_and(Value::is_string)
            && (text(msg, "field").is_empty() || !field.is_empty());
        let value = if operation == "messaging:credential:set" {
            msg.get("value")
                .or_else(|| msg.get("token"))
                .and_then(Value::as_str)
                .map(|v| Zeroizing::new(v.trim().to_owned()))
        } else {
            None
        };
        let wire = json!({"type":operation,"request_id":text(msg,"request_id"),"adapter":adapter,"field":field});
        Self { wire, valid, value }
    }

    fn save(&self, state: &State) -> Result<()> {
        let hooks = state.credentials.as_ref().context(UNAVAILABLE)?;
        let name = text(&self.wire, "adapter");
        let field = text(&self.wire, "field");
        let fields = fields(
            state
                .catalog
                .iter()
                .find(|row| row["id"] == name)
                .context("unknown messaging credential")?,
        );
        ensure!(
            self.valid
                && !fields.is_empty()
                && (field.is_empty() || fields.iter().any(|key| key == field)),
            "invalid messaging credential"
        );
        if self.wire["type"] == "messaging:credential:set" {
            let secret = self
                .value
                .as_ref()
                .filter(|s| !s.is_empty())
                .context("empty messaging credential")?;
            hooks.0.set(
                name,
                if field.is_empty() { &fields[0] } else { field },
                secret,
            )
        } else {
            hooks.0.clear(name, field)
        }
    }

    pub(super) fn apply(self, state: &mut State) -> Vec<Value> {
        let accepted = self.save(state).is_ok();
        let name = text(&self.wire, "adapter");
        let mut stopped = false;
        if accepted {
            let rev = state
                .credential_revisions
                .entry(name.to_owned())
                .or_default();
            *rev = rev.wrapping_add(1);
            if let Some(binding) = state
                .transports
                .get(name)
                .and_then(std::sync::Weak::upgrade)
            {
                stopped = binding.health.snapshot().0;
                binding.health.disable();
            }
            state.failed.remove(name);
        }
        let mut snapshot = config::public(state);
        let error = if !accepted {
            SAVE_ERROR
        } else if snapshot.get("credential_error").is_some() {
            REFRESH_ERROR
        } else if stopped {
            RESTART
        } else {
            ""
        };
        let mut replies = if accepted {
            vec![snapshot.clone()]
        } else {
            vec![]
        };
        replies.extend(config::write_result(&self.wire, accepted, error));
        if !error.is_empty() {
            snapshot["credential_error"] = error.into();
            replies.push(snapshot);
        }
        replies
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn reviewed_credential_rechecks_the_encrypted_document_and_permit_before_replacement(
    ) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let key = dir.path().join("key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&key)?
                .write_all(fernet::Fernet::generate_key().as_bytes())?;
        }
        let store = MessagingCredentials::open(dir.path(), Arc::new(CredentialStore::open(&key)?))?;
        let operator = store.operator();
        let stale = operator.authority()?;
        store.set("telegram", "", "local-fixture-original")?;
        let current = operator.authority()?;
        let before = std::fs::read(&store.path)?;
        for secret in [Some("fixture-replacement"), None] {
            assert!(operator
                .save_reviewed("telegram", secret, stale, || Ok(()))
                .is_err());
            let checked = Cell::new(0);
            let rejected = operator.save_reviewed("telegram", secret, current, || {
                checked.set(checked.get() + 1);
                ensure!(checked.get() == 1, "permit withdrawn");
                Ok(())
            });
            assert!(rejected.is_err());
            assert_eq!(checked.get(), 2);
            assert_eq!(std::fs::read(&store.path)?, before);
        }
        Ok(())
    }
}
