use super::{ChatProfile, Endpoint};
use reqwest::Url;
use serde_json::Value;

pub const ID: &str = "azure-foundry";
pub const NAME: &str = "Azure AI Foundry";
pub const MODEL: &str = "azure-foundry_model";

pub fn named(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().replace('_', "-").as_str(),
        ID | "azure" | "azure-ai-foundry"
    )
}

pub fn valid_base(raw: &str) -> bool {
    let Some(path) = raw.strip_prefix("https://").filter(|_| raw.len() <= 500) else {
        return false;
    };
    let mut segments = path.split('/');
    let host = segments.next().unwrap_or_default();
    host.contains('.')
        && host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && segments.all(|segment| {
            !matches!(segment, "" | "." | "..")
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-~".contains(&b))
        })
        && Url::parse(raw).is_ok_and(|url| {
            url.domain() == Some(host) && url.as_str().trim_end_matches('/') == raw
        })
}

pub fn valid_model(model: &str) -> bool {
    (1..=300).contains(&model.len())
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:".contains(&b))
        && !["fernet:", "dpapi:", "plain:"]
            .iter()
            .any(|prefix| model.to_ascii_lowercase().contains(prefix))
}

pub fn compatible(cloud: &Value) -> bool {
    if !cloud.is_object()
        || cloud["oauth"].get(ID).is_some()
        || cloud["credential_revisions"]
            .get(ID)
            .is_some_and(|v| !v.is_u64())
        || cloud.get(MODEL).is_some_and(|v| !v.is_string())
        || cloud
            .as_object()
            .into_iter()
            .flat_map(|m| m.keys())
            .any(|key| key != MODEL && key.strip_suffix("_model").is_some_and(named))
        || cloud["custom_endpoints"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|row| row["id"].as_str().is_some_and(named))
    {
        return false;
    }
    for group in [
        "keys",
        "credential_pools",
        "credential_revisions",
        "provider_options",
        "oauth",
        "pool_cursors",
        "pool_strategies",
    ] {
        if cloud.get(group).is_some_and(|map| {
            map.as_object()
                .is_none_or(|values| values.keys().any(|key| key != ID && named(key)))
        }) {
            return false;
        }
    }
    cloud["provider_options"].get(ID).is_none_or(|options| {
        options.as_object().is_some_and(|row| {
            row.iter().all(|(key, value)| match key.as_str() {
                "base_url" => value.is_string(),
                "context_windows" => value.is_object(),
                "context_window" | "context_window_tokens" => value.is_u64(),
                "enabled" => value == true,
                "synthetic_auth" | "discover_models" => value == false,
                "profile" => value.as_object().is_some_and(|p| p.is_empty()),
                _ => false,
            })
        })
    })
}

pub fn configured(cloud: &Value) -> Option<(&str, &str)> {
    let base = cloud["provider_options"][ID]["base_url"].as_str()?;
    let model = cloud[MODEL].as_str()?;
    (valid_base(base) && valid_model(model) && compatible(cloud)).then_some((base, model))
}

pub fn bound(cloud: &Value, base: &str) -> bool {
    cloud["keys"].get(ID).is_none_or(|key| key == "")
        && cloud["credential_pools"].get(ID).is_none_or(|pool| {
            pool.as_array().is_some_and(|rows| {
                rows.iter().all(|row| {
                    row["base_url"] == base && row["secret"].as_str().is_some_and(|s| !s.is_empty())
                })
            })
        })
}

pub(super) fn profile(cloud: &Value) -> Option<ChatProfile> {
    let (base, model) = configured(cloud)?;
    let mut profile = ChatProfile::new(Endpoint::Cloud, base, model, None).ok()?;
    profile.builtin = Some(ID);
    Some(profile)
}
