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
    AccountChecked(bool),
    GoListed(bool),
    Challenge(Verification),
    Complete,
    Disconnected,
    RevocationUnconfirmed,
    Canceled(bool),
    PlanRequired,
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
    let methods = row["auth_methods"].as_array()?;
    let view = &frame["oauth_by_provider"][id];
    if providers.next().is_some()
        || row["custom"] != false
        || row["origin"] != "builtin"
        || !(methods.is_empty() || methods.as_slice() == ["oauth"])
        || view["provider"] != id
        || view["managed_external"] != false
    {
        return None;
    }
    let mut status = Status {
        registrations: Vec::new(),
        revision: frame["credential_revision_by_provider"][id].as_u64()?,
        available: !methods.is_empty(),
        local_removal_only: false,
        stored: view["stored"].as_bool()?,
        connected: view["connected"].as_bool()?,
        usable: view["usable"].as_bool()?,
        needs_refresh: view["needs_refresh"].as_bool()?,
    };
    if provider == Provider::ChatGpt {
        super::chatgpt::read(row, view, &mut status)?;
    } else if view["disconnect_only"] != true
        || !status.stored
        || status.connected
        || status.usable
        || status.needs_refresh
        || (provider == Provider::Xai
            && view.get("key_after_disconnect").is_some_and(|v| v != false))
    {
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
    let address = take_string(frame, "verification_url")?;
    let seconds = frame["expires_in"].as_u64()?;
    if provider != Provider::ChatGpt
        || frame.as_object()?.len() != 6
        || frame["auth_flow"] != "pkce"
        || !(1..=300).contains(&seconds)
    {
        return None;
    }
    Some(Verification {
        new_registration: super::chatgpt::new_registration(&address)?,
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
        "cloud:provider:checked" if provider.is_some() || frame["provider"] == super::keys::GO => {
            let status = &frame["connection"];
            let listed = frame.get("error").is_none()
                && status["state"] == "ready"
                && status["checked_at"]
                    .as_f64()
                    .is_some_and(|time| time.is_finite() && time > 0.);
            if frame["provider"] == super::keys::GO {
                Body::GoListed(listed)
            } else {
                Body::AccountChecked(listed)
            }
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
            if matches!(provider, Some(Provider::Workspace | Provider::ChatGpt))
                && frame["revoked"] != true =>
        {
            Body::RevocationUnconfirmed
        }
        "cloud:oauth:disconnected" => Body::Disconnected,
        "cloud:oauth:cancelled" => Body::Canceled(frame["cancelled"].as_bool()?),
        "cloud:oauth:error"
            if provider == Some(Provider::ChatGpt) && frame["code"] == "plan_required" =>
        {
            Body::PlanRequired
        }
        "cloud:oauth:busy" => Body::Busy,
        "cloud:oauth:error" | "cloud:oauth:disconnect:error" => Body::Error,
        _ => return None,
    };
    Some(Reply { id, provider, body })
}
