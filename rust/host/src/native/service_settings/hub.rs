use super::{document, records, Context, Result, Value, FAILED};
use crate::native::web::Web;
use anyhow::ensure;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use variant1_host::credentials::{service_key, CredentialPools};

pub(in crate::native) const ORIGIN: &str = "https://huggingface.co";

fn destination(config: &Value, origin: &str) -> bool {
    config.is_object()
        && config.get("enabled").is_none_or(|enabled| enabled == true)
        && config.get("base_url").is_none_or(|base| {
            base.as_str()
                .is_some_and(|s| s.is_empty() || s == origin || s == format!("{origin}/"))
        })
}

fn revision(settings: &Value) -> Result<String> {
    let name = service_key("models", "huggingface")?;
    metadata(settings, &name, ORIGIN)?.context(FAILED)
}

pub(super) fn metadata(settings: &Value, name: &str, origin: &str) -> Result<Option<String>> {
    let cloud = &settings["cloud"];
    let mut hash = Sha256::new();
    hash.update(origin.as_bytes());
    for field in [
        "provider_options",
        "credential_pools",
        "keys",
        "pool_strategies",
        "pool_cursors",
        "credential_revisions",
    ] {
        let map = &cloud[field];
        ensure!(map.is_null() || map.is_object(), FAILED);
        hash.update(field.as_bytes());
        hash.update(serde_json::to_vec(&map[name])?);
    }
    let options = &cloud["provider_options"][name];
    ensure!(options.is_null() || destination(options, origin), FAILED);
    let pool = &cloud["credential_pools"][name];
    let legacy = &cloud["keys"][name];
    let rows = if pool.is_null() {
        &[][..]
    } else {
        pool.as_array().context(FAILED)?.as_slice()
    };
    let token = match rows {
        [] if legacy.is_null() || legacy == "" => return Ok(None),
        [] => legacy.as_str().context(FAILED)?,
        [row] => {
            ensure!(
                (legacy.is_null() || legacy == "")
                    && destination(row, origin)
                    && row["id"].as_str().is_some_and(|s| !s.is_empty()
                        && s.len() <= 160
                        && s.bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))),
                FAILED
            );
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            let (end, start) = CredentialPools::validity(row)?;
            ensure!(start <= now && end.is_none_or(|end| now < end), FAILED);
            row["secret"].as_str().context(FAILED)?
        }
        _ => anyhow::bail!(FAILED),
    };
    let prefix = if cfg!(windows) { "dpapi:" } else { "fernet:" };
    ensure!(
        token
            .strip_prefix(prefix)
            .is_some_and(|value| !value.is_empty()),
        FAILED
    );
    Ok(Some(format!("{:x}", hash.finalize())))
}

pub(in crate::native) fn available(web: &Web) -> Option<String> {
    let (directory, key) = web.service_storage();
    key?;
    document::inspect(directory, revision).ok()
}

pub(in crate::native) fn lookup(
    web: &Web,
    expected: String,
) -> Result<impl Fn() -> Result<String> + Send + Sync + 'static> {
    let (directory, key) = web.service_storage();
    let dir = directory.to_owned();
    let key = key.context(FAILED)?.to_owned();
    Ok(move || {
        document::inspect(&dir, |settings| {
            ensure!(revision(settings)? == expected, FAILED);
            records::models(settings, &key)?
                .filter(|s| !s.trim().is_empty())
                .context(FAILED)
        })
    })
}
