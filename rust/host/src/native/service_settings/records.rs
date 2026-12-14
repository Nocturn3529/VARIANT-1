use super::{ensure, field, json, Conflict, Context, Result, Value, FAILED};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use variant1_host::credentials::{service_key, CredentialPools, CredentialStore};

const FIXED: [(&str, &str, &str, &str); 4] = [
    (
        "browser",
        "browserbase",
        "Browserbase",
        "https://api.browserbase.com",
    ),
    (
        "browser",
        "browser-use",
        "Browser Use",
        "https://api.browser-use.com",
    ),
    (
        "browser",
        "firecrawl",
        "Firecrawl",
        "https://api.firecrawl.dev",
    ),
    (
        "models",
        "huggingface",
        "Hugging Face",
        "https://huggingface.co",
    ),
];

pub(super) fn fixed(service: &str, provider: &str) -> Option<&'static str> {
    FIXED
        .iter()
        .find(|(s, p, _, _)| *s == service && *p == provider)
        .map(|row| row.3)
}

fn identity(settings: &Value, name: &str) -> Result<Vec<String>> {
    let cloud = &settings["cloud"];
    let mut ids = Vec::new();
    let mut legacy = true;
    if let Some(rows) = cloud["credential_pools"].get(name) {
        for row in rows.as_array().context(FAILED)? {
            if field(row, "secret").is_empty() {
                continue;
            }
            let id = field(row, "id");
            ensure!(
                id == row["id"]
                    && !id.is_empty()
                    && id.len() <= 160
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
                FAILED
            );
            let priority = match row.get("priority") {
                Some(v) => v.as_i64().context(FAILED)?,
                None => 0,
            };
            let enabled = row["enabled"] != false;
            legacy &= id != "legacy-primary";
            ids.push(format!("[\"{id}\", {enabled}, {priority}]"));
        }
    }
    if legacy && !field(&cloud["keys"], name).is_empty() {
        ids.push("[\"legacy-primary\", true, -1000]".to_owned());
    }
    Ok(ids)
}

pub(super) fn revision(
    settings: &Value,
    name: &str,
    account: bool,
) -> Result<(String, &'static str)> {
    let ids = identity(settings, name)?;
    let source = if !ids.is_empty() {
        "stored"
    } else if account {
        "account"
    } else {
        ""
    };
    let bytes = format!("[\"{name}\", [{}], \"{source}\"]", ids.join(", "));
    Ok((format!("{:x}", Sha256::digest(bytes.as_bytes())), source))
}

pub(super) fn compare(
    settings: &Value,
    service: &str,
    provider: &str,
    expected: &str,
    account: bool,
) -> Result<()> {
    let name = service_key(service, provider)?;
    ensure!(revision(settings, &name, account)?.0 == expected, Conflict);
    Ok(())
}

fn fixed_status(settings: &Value, key: &Path, service: &str, provider: &str) -> Result<bool> {
    Ok(
        fixed_credential(settings, key, service, provider, |value| !value.is_empty())?
            .unwrap_or(false),
    )
}

pub(super) fn models(settings: &Value, key: &Path) -> Result<Option<String>> {
    fixed_credential(settings, key, "models", "huggingface", str::to_owned)
}

pub(super) fn node(settings: &Value, key: &Path, id: &str, base: &str) -> Result<Option<String>> {
    let provider = service_key("node", id)?;
    let option = &settings["cloud"]["provider_options"][&provider];
    if option.is_null() {
        return Ok(None);
    }
    ensure!(
        option.is_object()
            && option["enabled"] != false
            && option["base_url"]
                .as_str()
                .is_some_and(|url| url.trim_end_matches('/') == base),
        FAILED
    );
    let pools = CredentialPools::from_settings(settings, CredentialStore::open(key)?)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let lease = pools
        .resolve_service("node", id, base, None, now)?
        .context(FAILED)?;
    Ok(Some(lease.with_secret_for(base, str::to_owned)?))
}

pub(super) fn browser(
    settings: &Value,
    key: &Path,
    provider: &str,
    origin: &str,
) -> Result<Option<String>> {
    ensure!(fixed("browser", provider) == Some(origin), FAILED);
    fixed_credential(settings, key, "browser", provider, str::to_owned)
}

fn fixed_credential<T>(
    settings: &Value,
    key: &Path,
    service: &str,
    provider: &str,
    apply: impl FnOnce(&str) -> T,
) -> Result<Option<T>> {
    let target = fixed(service, provider).context(FAILED)?;
    let name = service_key(service, provider)?;
    let options = &settings["cloud"]["provider_options"];
    ensure!(options.is_object() || options.is_null(), FAILED);
    if let Some(config) = options.get(&name) {
        ensure!(
            config.is_object()
                && config.get("enabled").is_none_or(|enabled| enabled == true)
                && config.get("base_url").is_none_or(|base| {
                    base.as_str().is_some_and(|value| {
                        value.is_empty() || value.trim_end_matches('/') == target
                    })
                }),
            FAILED
        );
    }
    let pools = CredentialPools::from_settings(settings, CredentialStore::open(key)?)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let Some(lease) = pools.resolve_service(service, provider, target, None, now)? else {
        return Ok(None);
    };
    ensure!(
        lease.provider() == name && lease.base_url() == target,
        FAILED
    );
    Ok(Some(lease.with_secret_for(target, apply)?))
}

pub(super) fn fixed_edit(
    settings: &mut Value,
    key: &Path,
    service: &str,
    provider: &str,
    expected: &str,
    secret: Option<&str>,
    verify: impl FnOnce(&Value, &CredentialStore) -> Result<()>,
) -> Result<()> {
    let target = fixed(service, provider).context(FAILED)?;
    let store = CredentialStore::open(key)?;
    verify(settings, &store)?;
    compare(settings, service, provider, expected, false)?;
    let name = service_key(service, provider)?;
    if settings.get("cloud").is_none() {
        settings["cloud"] = json!({});
    }
    let cloud = &mut settings["cloud"];
    ensure!(
        cloud.is_object()
            && cloud
                .get("credential_revisions")
                .is_none_or(Value::is_object),
        FAILED
    );
    let mut changed = false;
    for section in ["credential_pools", "keys", "pool_cursors"] {
        if let Some(values) = cloud.get_mut(section) {
            changed |= values
                .as_object_mut()
                .context(FAILED)?
                .remove(&name)
                .is_some();
        }
    }
    if let Some(value) = secret {
        let mut bytes = [0u8; 6];
        getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!(FAILED))?;
        let id = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let encoded = store.seal(value)?;
        cloud["credential_pools"][&name] = json!([{"id":id,"label":format!("{provider} {service} credential"),
        "secret":encoded.encoded(),"base_url":target,"priority":0,"enabled":true,"status":"ready","failures":0,"cooldown_until":0}]);
        changed = true;
    }
    if changed {
        let revision = match cloud["credential_revisions"].get(&name) {
            Some(v) => v.as_u64().context(FAILED)?,
            None => 0,
        };
        cloud["credential_revisions"][&name] = revision.checked_add(1).context(FAILED)?.into();
    }
    if secret.is_some() {
        ensure!(fixed_status(settings, key, service, provider)?, FAILED);
    }
    Ok(())
}

fn entry(
    service: &str,
    provider: &str,
    group: &str,
    category: &str,
    name: &str,
    description: &str,
    editable: bool,
) -> Value {
    json!({"id":format!("{service}:{provider}"),"service":service,"provider":provider,
        "name":name,"group":group,"description":description,"settings_category":category,
        "editable":editable,"configured":false,"stored":false,"source":"","revision":""})
}

pub(super) fn definitions(web: &Value, voice: &Value, messaging: &Value) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for (service, group, category, registry) in [
        ("web", "Web search", "search", web),
        ("stt", "Speech input", "voice", &voice["stt"]),
        ("tts", "Speech output", "voice", &voice["tts"]),
    ] {
        for def in registry["providers"].as_array().context(FAILED)? {
            let editable = matches!(field(def, "auth"), "api_key" | "optional" | "shared");
            let mut row = entry(
                service,
                field(def, "id"),
                group,
                category,
                field(def, "name"),
                field(def, "description"),
                editable,
            );
            row["configured"] = (editable && def["configured"] == true).into();
            rows.push(row);
        }
    }
    for (service, id, name, _) in FIXED {
        let (group, category, description) = if service == "browser" {
            (
                "Browser",
                "browser",
                "Credential for cloud browser sessions.",
            )
        } else {
            (
                "Model downloads",
                "local-models",
                "Access token for gated model downloads.",
            )
        };
        rows.push(entry(service, id, group, category, name, description, true));
    }
    for def in messaging["adapters"].as_array().into_iter().flatten() {
        let id = field(def, "id");
        let name = field(def, "display_name");
        let mut row = entry(
            "messaging",
            id,
            "Messaging",
            "messaging",
            if name.is_empty() { id } else { name },
            field(def, "description"),
            false,
        );
        row["configured"] = (def["credential_configured"] == true).into();
        rows.push(row);
    }
    Ok(rows)
}

pub(super) fn project(settings: &Value, key: Option<&Path>, mut row: Value) -> Result<Value> {
    let service = field(&row, "service");
    if service == "messaging" {
        return Ok(row);
    }
    let provider = field(&row, "provider");
    let name = service_key(service, provider)?;
    let account = matches!(service, "tts" | "stt") && row["configured"] == true;
    let (revision, source) = revision(settings, &name, account)?;
    if fixed(service, provider).is_some() {
        row["configured"] = (source == "stored"
            && key.is_some_and(|key| {
                fixed_status(settings, key, service, provider).unwrap_or(false)
            }))
        .into();
    }
    row["stored"] = (source == "stored").into();
    row["source"] = source.into();
    row["revision"] = revision.into();
    Ok(row)
}
