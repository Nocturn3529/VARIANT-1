use super::{Device, PREFIX, Region, Status};
use serde_json::Value;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub(crate) enum Body {
    Config([Option<Status>; 2]),
    Challenge(Device),
    Complete,
    Disconnected,
    Canceled(bool),
    Busy,
    Error,
    Invalid,
}

pub(crate) struct Reply {
    pub(super) id: String,
    pub(super) region: Option<Region>,
    pub(super) body: Body,
}

pub(crate) fn intercept(frame: &Value) -> bool {
    frame["type"]
        .as_str()
        .is_some_and(|kind| kind.starts_with("cloud:oauth:"))
        || frame["request_id"]
            .as_str()
            .is_some_and(|s| s.starts_with(PREFIX))
}

fn status(frame: &Value, region: Region) -> Option<Status> {
    let id = region.id();
    let mut providers = frame["providers"]
        .as_array()?
        .iter()
        .filter(|row| row["name"] == id);
    let provider = providers.next()?;
    if providers.next().is_some()
        || provider.get("custom").is_some_and(|v| v != false)
        || provider.get("auth_style").is_some_and(|v| v != "oauth")
        || provider.get("origin").is_some_and(|v| v != "builtin")
    {
        return None;
    }
    let methods = provider["auth_methods"].as_array()?;
    let view = &frame["oauth_by_provider"][id];
    if view.get("provider").is_some_and(|v| v != id) {
        return None;
    }
    let status = Status {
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

fn challenge(frame: &mut Value, region: Region, now: Instant) -> Option<Device> {
    let address = take_string(frame, "verification_url");
    let code = take_string(frame, "user_code")?;
    let address = address?;
    let seconds = frame["expires_in"].as_u64()?;
    if !(1..=86400).contains(&seconds)
        || !(1..=64).contains(&code.len())
        || !code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || address.len() > 2048
    {
        return None;
    }
    let path = address
        .strip_prefix("https://")?
        .strip_prefix(region.domain())?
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
    Some(Device {
        code,
        address,
        expires: now + Duration::from_secs(seconds),
    })
}

pub(crate) fn parse(mut frame: Value, now: Instant) -> Option<Reply> {
    let id = frame["request_id"].as_str()?;
    uuid::Uuid::try_parse(id.strip_prefix(PREFIX)?).ok()?;
    let id = id.to_owned();
    let kind = frame["type"].as_str()?;
    let region = Region::ALL
        .into_iter()
        .find(|r| frame["provider"] == r.id());
    let body = match kind {
        "config" => Body::Config(Region::ALL.map(|r| status(&frame, r))),
        "error" => {
            return Some(Reply {
                id,
                region: None,
                body: Body::Error,
            });
        }
        _ if region.is_none() => return None,
        "cloud:oauth:pending" => {
            challenge(&mut frame, region?, now).map_or(Body::Invalid, Body::Challenge)
        }
        "cloud:oauth:complete" => Body::Complete,
        "cloud:oauth:disconnected" => Body::Disconnected,
        "cloud:oauth:cancelled" => Body::Canceled(frame["cancelled"].as_bool()?),
        "cloud:oauth:busy" => Body::Busy,
        "cloud:oauth:error" | "cloud:oauth:disconnect:error" => Body::Error,
        _ => return None,
    };
    Some(Reply { id, region, body })
}
