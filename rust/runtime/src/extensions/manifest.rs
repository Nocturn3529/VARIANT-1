use super::{catalog, digest, sha, source::Snapshot};
use crate::skills::parse_skill;
use anyhow::{bail, ensure, Context, Result};
use regex::Regex;
use semver::Version;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;
use variant1_kernel_supervisor::bridge::parse_payload;

pub(super) const MANIFEST: &str = "variant1.plugin.json";

fn server_metadata(item: &Value) -> Value {
    let id = item["id"].as_str().unwrap_or_default();
    match crate::mcp_registry::installed_spec(item) {
        Ok(spec) => json!({"id":id,"transport":spec["transport"]}),
        Err(_) => json!({"id":id,"configuration_required":true}),
    }
}

pub(super) fn public_manifest(mut manifest: Value) -> Value {
    if let Some(servers) = manifest.pointer_mut("/entrypoints/mcp_servers") {
        *servers = Value::Array(
            servers
                .as_array()
                .into_iter()
                .flatten()
                .map(server_metadata)
                .collect(),
        );
    }
    manifest
}

pub(super) fn project(rows: &mut [Value]) {
    for row in rows {
        if let Some(manifest) = row.get_mut("manifest") {
            *manifest = public_manifest(manifest.take());
        }
        if row["kind"] == "mcp_server" {
            row["descriptor"] = server_metadata(&row["descriptor"]);
        }
    }
}

const HANDLERS: &[&str] = &[
    "capabilities",
    "artifact_renderers",
    "research_providers",
    "automation_triggers",
    "automation_actions",
    "model_providers",
    "kernel_serializers",
    "messaging_adapters",
];
const RESOURCES: &[&str] = &[
    "skills",
    "commands",
    "panels",
    "settings_sections",
    "deck_destinations",
    "context_tabs",
    "composer_actions",
    "artifact_viewers",
    "connection_types",
];

pub(super) fn identifier(id: &str) -> Result<()> {
    static ID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{1,127}$").unwrap());
    ensure!(ID.is_match(id), "invalid extension identifier: {id}");
    Ok(())
}

pub(super) fn permits(version: &Version, expression: &str) -> Result<bool> {
    for token in expression.split_whitespace() {
        let op = [">=", "<=", "==", ">", "<", "="]
            .into_iter()
            .find(|op| token.starts_with(op))
            .with_context(|| format!("unsupported compatibility constraint: {token}"))?;
        let expected = &token[op.len()..];
        let order = if expected.matches('.').count() < 2 {
            let parts = expected
                .split('.')
                .map(str::parse::<u64>)
                .collect::<Result<Vec<_>, _>>()?;
            [version.major, version.minor, version.patch]
                .as_slice()
                .cmp(&parts)
        } else {
            version.cmp_precedence(&Version::parse(expected)?)
        };
        let matches = match op {
            ">=" => !order.is_lt(),
            "<=" => !order.is_gt(),
            ">" => order.is_gt(),
            "<" => order.is_lt(),
            _ => order.is_eq(),
        };
        if !matches {
            return Ok(false);
        }
    }
    Ok(true)
}

fn text<'a>(item: &'a Value, key: &str, fallback: &'a str) -> &'a str {
    item[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
}

fn skill(item: &mut Value, path: &str, bytes: &[u8], snapshot: &Snapshot) -> Result<()> {
    let input = std::str::from_utf8(bytes)?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let (meta, body) = parse_skill(&input);
    for (key, default, max) in [
        ("name", item["id"].as_str().unwrap().to_owned(), 200),
        ("description", "(no description)".to_owned(), 500),
    ] {
        let fallback = meta.get(key).filter(|s| !s.is_empty()).unwrap_or(&default);
        item[key] = text(item, key, fallback)
            .trim()
            .chars()
            .take(max)
            .collect::<String>()
            .into();
    }
    item["body_sha256"] = sha(body.as_bytes()).into();
    item["body_chars"] = body.chars().count().into();
    let prefix = &path[..path.rfind('/').map_or(0, |i| i + 1)];
    item["resources"] = Value::Array(
        snapshot
            .rows
            .iter()
            .filter_map(|row| {
                let path = row["path"].as_str()?.strip_prefix(prefix)?;
                Some(json!({"path":path,"sha256":row["sha256"],"bytes":row["bytes"]}))
            })
            .collect(),
    );
    Ok(())
}

fn contribution(kind: &str, mut item: Value, root: &Path, snapshot: &Snapshot) -> Result<Value> {
    ensure!(item.is_object(), "contribution must be an object");
    let id = text(&item, "id", "").to_owned();
    identifier(&id)?;
    if HANDLERS.contains(&kind) {
        let handler = text(&item, "handler", "");
        ensure!(
            handler.split_once(':').is_some_and(
                |(module, symbol)| !module.trim().is_empty() && !symbol.trim().is_empty()
            ),
            "{kind}.{id}.handler must be module:symbol"
        );
    }
    match kind {
        "capabilities" => {
            let effect = text(&item, "effect_class", "read");
            ensure!(
                matches!(effect, "pure" | "read" | "write" | "external_effect"),
                "invalid capability effect class"
            );
            ensure!(
                item["parallel_safe"] != true || matches!(effect, "pure" | "read"),
                "effectful handler cannot be parallel safe"
            );
        }
        "messaging_adapters" => {
            ensure!(
                text(&item, "effect_class", "external_effect") == "external_effect",
                "messaging effect must be external_effect"
            );
            let interval = item["poll_interval_s"].as_f64().unwrap_or(2.0);
            ensure!((0.1..=60.0).contains(&interval), "invalid poll_interval_s");
            item["effect_class"] = "external_effect".into();
            item["poll_interval_s"] = interval.into();
        }
        "mcp_server" => match text(&item, "transport", "stdio") {
            "stdio" => ensure!(
                item["command"]
                    .as_array()
                    .is_some_and(|argv| !argv.is_empty() && argv.iter().all(Value::is_string)),
                "MCP command must be an argument array"
            ),
            "sse" | "streamable_http" => ensure!(
                text(&item, "url", "").starts_with("https://")
                    || text(&item, "url", "").starts_with("http://"),
                "MCP server requires HTTP(S) URL"
            ),
            _ => bail!("unsupported MCP transport"),
        },
        _ => {}
    }
    for field in ["path", "entry", "input_schema"] {
        if kind == "mcp_server" || item[field].is_null() || item[field] == "" {
            continue;
        }
        let path = catalog::relative(
            item[field]
                .as_str()
                .context("invalid contribution path")?
                .trim(),
        )?;
        let relative = path
            .components()
            .map(|part| part.as_os_str().to_str().unwrap())
            .collect::<Vec<_>>()
            .join("/");
        let data = snapshot.bytes(root, &relative)?;
        if field == "input_schema" {
            ensure!(
                parse_payload(&data)?.is_object(),
                "input schema must be an object"
            );
        }
        if kind == "skills" && field == "path" {
            skill(&mut item, &relative, &data, snapshot)?;
        }
        item[field] = relative.into();
        item[format!("{field}_sha256")] = sha(&data).into();
    }
    let hash = digest(&item)?;
    Ok(json!({"kind":kind,"id":id,"descriptor":item,"descriptor_digest":hash}))
}

pub(super) struct Manifest {
    pub id: String,
    pub version: Version,
    pub name: String,
    pub raw: Value,
    pub contributions: Vec<Value>,
}

impl Manifest {
    pub fn read(root: &Path, snapshot: &Snapshot) -> Result<Self> {
        let mut raw = parse_payload(&snapshot.bytes(root, MANIFEST)?)?;
        ensure!(raw["schema_version"] == 2, "schema_version must be 2");
        let id = text(&raw, "id", "").trim().to_ascii_lowercase();
        let name = text(&raw, "name", "").trim().to_owned();
        identifier(&id)?;
        ensure!(
            (1..=200).contains(&name.chars().count()),
            "plugin name is required, up to 200 characters"
        );
        let version = Version::parse(text(&raw, "version", "").trim())
            .context("version must be SemVer major.minor.patch")?;
        ensure!(
            version.build.is_empty(),
            "unsupported extension build suffix"
        );
        raw["id"] = id.clone().into();
        raw["name"] = name.clone().into();
        raw["version"] = version.to_string().into();
        for key in [
            "compatibility",
            "entrypoints",
            "dependencies",
            "contributes",
        ] {
            ensure!(
                raw[key].is_null() || raw[key].is_object(),
                "{key} must be an object"
            );
        }
        let python = &raw["entrypoints"]["python"];
        if !python.is_null() {
            ensure!(
                !text(python, "module", "").trim().is_empty(),
                "entrypoints.python.module is required"
            );
            ensure!(
                text(python, "environment", "isolated") == "isolated",
                "Python entrypoint requires isolated environment"
            );
        }
        let plugins = &raw["dependencies"]["plugins"];
        if !plugins.is_null() {
            for (dep, range) in plugins
                .as_object()
                .context("dependencies.plugins must be an object")?
            {
                identifier(dep)?;
                ensure!(
                    range.as_str().is_some_and(|s| !s.trim().is_empty()),
                    "plugin dependency range required"
                );
            }
        }
        let mut contributions = Vec::new();
        let mut ids = BTreeSet::new();
        let mut add = |kind: &str, rows: &Value| -> Result<()> {
            for row in rows.as_array().context("contributions must be an array")? {
                let item = contribution(kind, row.clone(), root, snapshot)?;
                let key = (kind.to_owned(), item["id"].as_str().unwrap().to_owned());
                ensure!(
                    ids.insert(key),
                    "duplicate contribution: {kind}/{}",
                    item["id"]
                );
                contributions.push(item);
            }
            Ok(())
        };
        if let Some(groups) = raw["contributes"].as_object() {
            for (kind, rows) in groups {
                ensure!(
                    HANDLERS.contains(&kind.as_str()) || RESOURCES.contains(&kind.as_str()),
                    "unknown contribution kind: {kind}"
                );
                add(kind, rows)?;
            }
        }
        if let Some(rows) = raw["entrypoints"].get("mcp_servers") {
            add("mcp_server", rows)?;
        }
        Ok(Self {
            id,
            version,
            name,
            raw,
            contributions,
        })
    }

    pub fn check(&self, host: &Version, python: impl FnOnce() -> Result<Version>) -> Result<()> {
        self.check_platform(host)?;
        let compatibility = &self.raw["compatibility"];
        let requested = text(compatibility, "python", "");
        if !requested.is_empty() {
            ensure!(
                permits(&python()?, requested)?,
                "package is incompatible with this Python version"
            );
        }
        Ok(())
    }

    pub(super) fn check_platform(&self, host: &Version) -> Result<()> {
        let compatibility = &self.raw["compatibility"];
        ensure!(
            permits(host, text(compatibility, "variant1", ""))?,
            "package is incompatible with this VARIANT-1 version"
        );
        if let Some(platforms) = compatibility["platforms"].as_array() {
            let os = match std::env::consts::OS {
                "macos" => "darwin",
                "windows" => "win32-x64",
                other => other,
            };
            ensure!(
                platforms.is_empty()
                    || platforms
                        .iter()
                        .any(|p| p.as_str().is_some_and(|s| s.eq_ignore_ascii_case(os))),
                "package does not support {os}"
            );
        }
        Ok(())
    }
}
