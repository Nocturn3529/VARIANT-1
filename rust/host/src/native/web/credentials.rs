use super::{ensure, json, Context, Result, Value, FAILED};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use variant1_host::credentials::{service_key, CredentialPools, CredentialStore};

const SECTIONS: [&str; 7] = [
    "credential_pools",
    "keys",
    "pool_strategies",
    "pool_cursors",
    "credential_revisions",
    "provider_options",
    "oauth",
];

pub(super) fn destination(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "brave-free" => "https://api.search.brave.com",
        "exa" => "https://api.exa.ai",
        "firecrawl" => "https://api.firecrawl.dev",
        "keenable" => "https://api.keenable.ai/v1",
        "parallel" => "https://api.parallel.ai",
        "tavily" => "https://api.tavily.com",
        "xai" => "https://api.x.ai/v1",
        _ => return None,
    })
}

pub(super) fn stamp(settings: &Value) -> Result<[u8; 32]> {
    let cloud = &settings["cloud"];
    ensure!(cloud.is_null() || cloud.is_object(), FAILED);
    let mut state = Sha256::new();
    for section in SECTIONS {
        if let Some(values) = cloud.get(section).filter(|v| !v.is_null()) {
            for (name, value) in values.as_object().context(FAILED)? {
                if name.starts_with("service-web-") {
                    serde_json::to_writer(&mut state, &(section, name, value))?;
                }
            }
        }
    }
    Ok(state.finalize().into())
}

fn has_token(cloud: &Value, name: &str) -> bool {
    cloud["credential_pools"]
        .get(name)
        .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
        || cloud["keys"].get(name).is_some_and(|v| v != "")
}

pub(in crate::native) fn exact(config: &Value, provider: &str) -> Result<&'static str> {
    let target = destination(provider).context(FAILED)?;
    if let Some(value) = config[provider].get("base_url") {
        ensure!(
            value
                .as_str()
                .is_some_and(|s| s.trim_end_matches('/') == target),
            FAILED
        );
    }
    Ok(target)
}

pub(super) fn lookup<T>(
    settings: &Value,
    config: &Value,
    key: Option<&Path>,
    provider: &str,
    read: impl FnOnce(&str) -> T,
) -> Result<Option<T>> {
    let name = service_key("web", provider)?;
    let cloud = &settings["cloud"];
    if !has_token(cloud, &name) {
        return Ok(None);
    }
    let target = exact(config, provider)?;
    if let Some(options) = cloud["provider_options"].get(&name) {
        ensure!(
            options.is_object()
                && options.get("enabled").is_none_or(|flag| flag == true)
                && options.get("base_url").is_none_or(|value| value
                    .as_str()
                    .is_some_and(|s| s.is_empty() || s.trim_end_matches('/') == target)),
            FAILED
        );
    }
    let store = CredentialStore::open(key.context(FAILED)?)?;
    let pools = CredentialPools::from_settings(settings, store)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let lease = pools
        .resolve_service("web", provider, target, None, now)?
        .context(FAILED)?;
    ensure!(
        lease.provider() == name && lease.base_url() == target,
        FAILED
    );
    lease.with_secret_for(target, |value| {
        let token = value.trim();
        ensure!(
            !token.is_empty() && token.len() <= 8192 && token.bytes().all(|c| c.is_ascii_graphic()),
            FAILED
        );
        Ok(Some(read(token)))
    })?
}

pub(super) fn edit(
    settings: &mut Value,
    config: &Value,
    key: &Path,
    store: &CredentialStore,
    provider: &str,
    value: Option<&str>,
) -> Result<()> {
    let name = service_key("web", provider)?;
    ensure!(destination(provider).is_some(), FAILED);
    if settings.get("cloud").is_none() {
        settings["cloud"] = json!({});
    }
    let cloud = &mut settings["cloud"];
    ensure!(cloud.is_object(), FAILED);
    let mut changed = false;
    for section in ["keys", "credential_pools", "pool_cursors"] {
        if let Some(table) = cloud.get_mut(section) {
            changed |= table
                .as_object_mut()
                .context(FAILED)?
                .remove(&name)
                .is_some();
        }
    }
    if let Some(raw) = value {
        let target = exact(config, provider)?;
        let token = store.seal(raw)?;
        let mut bytes = [0u8; 6];
        getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!(FAILED))?;
        let id = bytes.iter().map(|v| format!("{v:02x}")).collect::<String>();
        cloud["credential_pools"][&name] = json!([{"id":id,"label":format!("{provider} web credential"),
            "secret":token.encoded(),"base_url":target,"priority":0,"enabled":true,
            "status":"ready","failures":0,"cooldown_until":0}]);
        changed = true;
    }
    if changed {
        let revision = match cloud["credential_revisions"].get(&name) {
            Some(value) => value.as_u64().context(FAILED)?,
            None => 0,
        };
        cloud["credential_revisions"][&name] = revision.checked_add(1).context(FAILED)?.into();
    }
    if let Some(raw) = value {
        ensure!(
            lookup(settings, config, Some(key), provider, |token| token == raw)? == Some(true),
            FAILED
        );
    }
    Ok(())
}
