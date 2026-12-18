use super::{Connection, Helper, PREFIX, Provider, Status, Verification};
use serde_json::Value;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub(super) struct Snapshot {
    pub keys: Vec<super::keys::Profile>,
    pub foundry: Option<super::foundry::Foundry>,
    pub rows: [Option<Status>; Provider::ALL.len()],
    pub helpers: [Option<super::helper::Service>; Helper::ALL.len()],
}

pub(super) enum Body {
    Config(Box<Snapshot>),
    Access(super::access::Access),
    AccessSaved(bool),
    Endpoints(super::endpoints::Receipt),
    Key(super::keys::Receipt),
    Foundry(super::foundry::Receipt),
    HelperChecked(Helper, Connection),
    #[cfg(all(unix, not(feature = "bundled")))]
    GoogleChecked(bool),
    Challenge(Verification),
    Complete,
    Disconnected,
    RevocationUnconfirmed,
    Canceled(bool),
    #[cfg(all(unix, not(feature = "bundled")))]
    EnrollmentUnconfirmed,
    Busy,
    Error,
    Invalid,
}

pub(crate) struct Reply {
    pub(super) id: String,
    pub(super) provider: Option<Provider>,
    pub(super) body: Body,
}

pub(crate) fn intercept(frame: &Value) -> bool {
    frame["type"].as_str().is_some_and(|kind| {
        kind.starts_with("cloud:oauth:")
            || kind.starts_with("credentials:access")
            || kind == "cloud:provider:checked"
            || kind.starts_with("cloud:custom-endpoint:")
            || kind.starts_with("cloud:foundry:")
            || kind.starts_with("cloud:credential:")
    }) || frame["request_id"]
        .as_str()
        .is_some_and(|s| s.starts_with(PREFIX))
}

fn status(frame: &Value, provider: Provider) -> Option<Status> {
    let id = provider.id();
    let mut providers = frame["providers"]
        .as_array()?
        .iter()
        .filter(|row| row["name"] == id);
    let row = providers.next()?;
    if providers.next().is_some()
        || row.get("custom").is_some_and(|v| v != false)
        || row.get("origin").is_some_and(|v| v != "builtin")
    {
        return None;
    }
    let methods = row["auth_methods"].as_array()?;
    let view = &frame["oauth_by_provider"][id];
    if view.get("provider").is_some_and(|v| v != id) {
        return None;
    }
    if view.get("managed_external").is_some_and(|v| v != false) {
        return None;
    }
    if provider == Provider::Workspace && !super::workspace::supported(row, view) {
        return None;
    }
    if provider == Provider::Codex
        && (row["api_style"] != "openai_codex.responses"
            || view["adapter"] != "openai_codex.responses"
            || view["transport"] != "responses"
            || view["managed_external"] != false
            || (view["stored"] == true && view["auth_flow"] != "device_code"))
    {
        return None;
    }
    match provider {
        #[cfg(not(feature = "bundled"))]
        Provider::Xai => {}
        _ if row.get("auth_style").is_some_and(|v| v != "oauth") => return None,
        _ => {}
    }
    let status = Status {
        #[cfg(all(unix, not(feature = "bundled")))]
        google_client: if provider == Provider::Google {
            Some(super::google::client(row, view)?)
        } else {
            None
        },
        #[cfg(not(feature = "bundled"))]
        personal: if provider == Provider::Xai {
            Some(super::personal::Personal::parse(row, view)?)
        } else {
            None
        },
        revision: frame["credential_revision_by_provider"][id].as_u64()?,
        available: methods.iter().any(|method| method == "oauth"),
        stored: view["stored"].as_bool()?,
        connected: view["connected"].as_bool()?,
        usable: view["usable"].as_bool()?,
        needs_refresh: view["needs_refresh"].as_bool()?,
    };
    if !status.stored && (status.connected || status.usable || status.needs_refresh) {
        return None;
    }
    Some(status)
}

fn take_string(frame: &mut Value, key: &str) -> Option<Zeroizing<String>> {
    match frame.get_mut(key)?.take() {
        Value::String(text) => Some(Zeroizing::new(text)),
        _ => None,
    }
}

fn challenge(frame: &mut Value, provider: Provider, now: Instant) -> Option<Verification> {
    let address = take_string(frame, "verification_url");
    #[cfg(not(feature = "bundled"))]
    let has_code = frame.get("user_code").is_some();
    let code = take_string(frame, "user_code");
    let address = address?;
    let seconds = frame["expires_in"].as_u64()?;
    #[cfg(not(feature = "bundled"))]
    if provider == Provider::Xai {
        if has_code
            || frame["auth_flow"] != "pkce"
            || !(1..=300).contains(&seconds)
            || !super::personal::valid_address(&address)
        {
            return None;
        }
        return Some(Verification {
            code: None,
            address,
            expires: now + Duration::from_secs(seconds),
        });
    }
    #[cfg(all(unix, not(feature = "bundled")))]
    if provider == Provider::Google {
        if has_code
            || frame["auth_flow"] != super::google::FLOW
            || !(1..=600).contains(&seconds)
            || address.len() > 2048
        {
            return None;
        }
        return Some(Verification {
            code: None,
            address,
            expires: now + Duration::from_secs(seconds),
        });
    }
    let code = code?;
    if !(1..=86400).contains(&seconds)
        || !(1..=64).contains(&code.len())
        || !code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || address.len() > 2048
    {
        return None;
    }
    if provider == Provider::Workspace {
        if !super::workspace::valid_challenge(&address, &code, seconds) {
            return None;
        }
    } else if provider == Provider::Codex {
        if address.as_str() != "https://auth.openai.com/codex/device" {
            return None;
        }
    } else {
        let path = address
            .strip_prefix("https://")?
            .strip_prefix(provider.domain())?
            .strip_prefix('/')?;
        let path = match path.split_once('?') {
            Some((path, query)) if query.strip_prefix("user_code=") == Some(code.as_str()) => path,
            Some(_) => return None,
            None => path,
        };
        if path.starts_with('/')
            || path.contains("//")
            || path.split('/').any(|p| matches!(p, "." | ".."))
            || !path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_'))
        {
            return None;
        }
    }
    Some(Verification {
        code: Some(code),
        address,
        expires: now + Duration::from_secs(seconds),
    })
}

pub(crate) fn parse(mut frame: Value, now: Instant) -> Option<Reply> {
    let id = frame["request_id"].as_str()?;
    uuid::Uuid::try_parse(id.strip_prefix(PREFIX)?).ok()?;
    let id = id.to_owned();
    let kind = frame["type"].as_str()?;
    let provider = Provider::ALL
        .into_iter()
        .find(|r| frame["provider"] == r.id());
    let body = match kind {
        _ if kind.starts_with("cloud:custom-endpoint:") => {
            super::endpoints::Receipt::parse(&frame).map_or(Body::Invalid, Body::Endpoints)
        }
        "credentials:access" if frame.as_object()?.len() == 3 => Body::Access(
            super::access::Access::parse(frame.get_mut("access")?.take())?,
        ),
        "credentials:access:saved"
            if frame
                .as_object()?
                .keys()
                .all(|k| matches!(k.as_str(), "type" | "request_id" | "ok" | "error")) =>
        {
            let ok = frame["ok"].as_bool()?;
            if ok && frame.get("error").is_some() {
                return None;
            }
            Body::AccessSaved(ok)
        }
        "config" => Body::Config(Box::new(Snapshot {
            keys: super::keys::profiles(&frame),
            foundry: super::foundry::Foundry::parse(&frame),
            rows: Provider::ALL.map(|r| status(&frame, r)),
            helpers: Helper::ALL.map(|helper| helper.config(&frame)),
        })),
        "cloud:credential:accepted" | "cloud:credential:rejected"
            if frame["provider"] != super::foundry::ID =>
        {
            Body::Key(super::keys::Receipt::parse(&frame)?)
        }
        "cloud:foundry:saved" | "cloud:credential:accepted" | "cloud:credential:rejected" => {
            Body::Foundry(super::foundry::Receipt::parse(&frame)?)
        }
        #[cfg(all(unix, not(feature = "bundled")))]
        "cloud:provider:checked" if provider == Some(Provider::Google) => {
            let status = &frame["connection"];
            Body::GoogleChecked(
                status["state"] == "ready"
                    && status["checked_at"]
                        .as_f64()
                        .is_some_and(|time| time.is_finite() && time > 0.),
            )
        }
        "cloud:provider:checked" => {
            let helper = Helper::ALL
                .into_iter()
                .find(|h| frame["provider"] == h.id())?;
            Body::HelperChecked(helper, Connection::parse(&frame["connection"])?)
        }
        "error" => {
            return Some(Reply {
                id,
                provider: None,
                body: Body::Error,
            });
        }
        _ if provider.is_none() => return None,
        "cloud:oauth:pending" => {
            challenge(&mut frame, provider?, now).map_or(Body::Invalid, Body::Challenge)
        }
        "cloud:oauth:complete" => Body::Complete,
        "cloud:oauth:disconnected"
            if provider == Some(Provider::Workspace) && frame["revoked"] != true =>
        {
            Body::RevocationUnconfirmed
        }
        "cloud:oauth:disconnected" => Body::Disconnected,
        #[cfg(all(unix, not(feature = "bundled")))]
        "cloud:oauth:cancelled" | "cloud:oauth:error"
            if provider == Some(Provider::Google) && frame["may_have_applied"] == true =>
        {
            Body::EnrollmentUnconfirmed
        }
        "cloud:oauth:cancelled" => Body::Canceled(frame["cancelled"].as_bool()?),
        "cloud:oauth:busy" => Body::Busy,
        "cloud:oauth:error" | "cloud:oauth:disconnect:error" => Body::Error,
        _ => return None,
    };
    Some(Reply { id, provider, body })
}
