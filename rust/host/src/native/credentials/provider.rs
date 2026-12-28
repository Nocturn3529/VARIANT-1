use super::{field, INVALID};
use anyhow::{ensure, Context, Result};
use reqwest::Url;
use serde_json::Value;
use variant1_host::models::{foundry, ChatProfile, DesktopProvider};

pub(super) fn canonical(raw: &str) -> Option<String> {
    if raw == foundry::ID {
        return Some(foundry::ID.into());
    }
    if raw.starts_with("custom-") {
        return (raw.len() > 7 && raw.len() <= 80 && id(raw)).then(|| raw.to_owned());
    }
    ChatProfile::builtin_providers()
        .chain([DesktopProvider::LmStudio.id()])
        .find(|p| p.eq_ignore_ascii_case(raw))
        .map(str::to_owned)
}

pub(super) fn id(raw: &str) -> bool {
    (1..=160).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

pub(super) fn label(name: &str) -> String {
    ChatProfile::builtin_name(name)
        .or_else(|| (name == foundry::ID).then_some(foundry::NAME))
        .or_else(|| {
            (name == DesktopProvider::LmStudio.id()).then(|| DesktopProvider::LmStudio.name())
        })
        .map(|s| format!("{s} API key"))
        .unwrap_or_else(|| "API key".to_owned())
}

pub(super) fn known<'a>(settings: &'a Value, provider: &str) -> Result<Option<&'a Value>> {
    let cloud = &settings["cloud"];
    if ChatProfile::builtin_base(provider).is_some()
        || provider == DesktopProvider::LmStudio.id()
        || provider == foundry::ID
    {
        return Ok(None);
    }
    ensure!(provider.starts_with("custom-"), INVALID);
    let mut entries = cloud["custom_endpoints"]
        .as_array()
        .context(INVALID)?
        .iter()
        .enumerate()
        .filter(|(_, row)| field(row, "id") == provider);
    let (index, row) = entries.next().context(INVALID)?;
    ensure!(
        index < 64 && row["id"] == provider && entries.next().is_none(),
        INVALID
    );
    Ok(Some(row))
}

fn canonical_base(input: &str) -> Result<String> {
    let base = input.trim_end_matches('/');
    let url = Url::parse(base)?;
    ensure!(
        base.len() <= 8192
            && url.as_str().trim_end_matches('/') == base
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && !base.contains('\\')
            && !["%2f", "%5c", "%2e", "%25"]
                .iter()
                .any(|e| url.path().to_lowercase().contains(e))
            && (url.scheme() == "https"
                || url.scheme() == "http"
                    && url
                        .host_str()
                        .and_then(|v| v.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok())
                        .is_some_and(|ip| ip.is_loopback())),
        INVALID
    );
    Ok(base.to_owned())
}

pub(super) const OLD_GO: &str = "https://opencode.ai/zen/go/v1";

pub(super) fn target(settings: &Value, provider: &str) -> Result<String> {
    let custom = known(settings, provider)?;
    let cloud = &settings["cloud"];
    if provider == foundry::ID {
        return Ok(foundry::configured(cloud).context(INVALID)?.0.into());
    }
    let options = &cloud["provider_options"][provider];
    for row in custom.into_iter().chain(std::iter::once(options)) {
        ensure!(
            (row.is_null() || row.is_object())
                && row.get("enabled").is_none_or(|v| v == true)
                && row.get("synthetic_auth").is_none_or(|v| v == false)
                && row
                    .get("profile")
                    .is_none_or(|v| v.as_object().is_some_and(|m| m.is_empty())),
            INVALID
        );
    }
    let configured = options
        .get("base_url")
        .map(|s| canonical_base(s.as_str().context(INVALID)?))
        .transpose()?;
    if let Some(row) = custom {
        let model = std::iter::once(&row["model"])
            .chain(row["models"].as_array().into_iter().flatten().take(500))
            .filter_map(Value::as_str)
            .find(|name| !name.trim().is_empty())
            .context(INVALID)?;
        let profile = ChatProfile::custom(settings, provider, model)?;
        let base = canonical_base(row["base_url"].as_str().context(INVALID)?)?;
        ensure!(
            profile.base_url().trim_end_matches('/') == base
                && configured.as_ref().is_none_or(|other| other == &base),
            INVALID
        );
        return Ok(base);
    }
    if provider == DesktopProvider::LmStudio.id() {
        ensure!(DesktopProvider::LmStudio.enabled(cloud), INVALID);
        return Ok(DesktopProvider::LmStudio.base().to_owned());
    }
    let fixed = ChatProfile::builtin_base(provider).context(INVALID)?;
    let Some(base) = configured else {
        return Ok(fixed.to_owned());
    };
    if provider == "opencode-go" && base == OLD_GO {
        // Only the key manager offers this migration. The model client
        // continues to reject both the previous option and old credentials.
        return Ok(fixed.to_owned());
    }
    if base != fixed {
        let ip = Url::parse(&base)?
            .host_str()
            .context(INVALID)?
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()?;
        ensure!(ip.is_loopback(), INVALID);
    }
    Ok(base)
}
