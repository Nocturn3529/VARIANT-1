use super::{Registration, Status};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use url::form_urlencoded;
use uuid::{Uuid, Variant};

const AUTHORIZE: &str = "https://auth.openai.com/api/accounts/authorize?";
const RESOURCE: &str = "https://api.openai.com/v1";
const DIRECT: &str = "chatgpt.tokens.use.direct";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";

pub(super) fn read(row: &Value, view: &Value, status: &mut Status) -> Option<()> {
    let stored = status.stored;
    let local = match view.get("local_removal_only") {
        None => false,
        Some(value) => value.as_bool()?,
    };
    let verified = stored && !local;
    if row["api_style"] != "chatgpt.responses"
        || row["auth_style"] != "oauth"
        || row["base_url"] != RESOURCE
        || row["base_url_editable"] != false
        || row["api_key_configured"] != false
        || row["credential_count"] != 0
        || view["adapter"] != "chatgpt.responses"
        || view["transport"] != "responses"
        || view["token_type"] != "Bearer"
        || view["account_id_present"] != verified
        || view["client_id_set"] != verified
        || view["auth_flow"] != if stored { "pkce" } else { "" }
        || view["scope"] != if verified { DIRECT } else { "" }
        || view.get("disconnect_only").is_some_and(|v| v != false)
        || view.get("client_id").is_some()
        || (!stored && status.connected)
        || (!status.connected && (status.usable || status.needs_refresh))
        || (status.usable && status.needs_refresh)
    {
        return None;
    }
    let registrations = view["registrations"].as_array()?;
    if local {
        if !stored || status.connected || row["configured"] != false || !registrations.is_empty() {
            return None;
        }
        status.local_removal_only = true;
    }
    if registrations.len() > super::MAX_REGISTRATIONS {
        return None;
    }
    let mut seen = HashSet::new();
    for entry in registrations {
        let id = entry["id"].as_str()?;
        if entry.as_object()?.len() != 2
            || id.len() != 16
            || !id
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            || !seen.insert(id)
        {
            return None;
        }
        status.registrations.push(Registration {
            id: id.to_owned(),
            active: entry["active"].as_bool()?,
        });
    }
    (status.registrations.iter().filter(|r| r.active).count() == usize::from(verified))
        .then_some(())
}

fn callback(uri: &str) -> bool {
    uri.strip_prefix("http://127.0.0.1:")
        .and_then(|s| s.strip_suffix("/auth/callback"))
        .is_some_and(|port| {
            port.parse::<u16>()
                .is_ok_and(|n| n >= 1024 && n.to_string() == port)
        })
}

fn proof(s: &str) -> bool {
    s.len() == 43
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

// A link is private even though it carries no tokens. Never accept a generic
// host-supplied URL, a second destination, extra scopes or identity hints.
// The host separately binds an issued client to the reviewed registration.
pub(super) fn new_registration(address: &str) -> Option<bool> {
    let query = address.strip_prefix(AUTHORIZE)?;
    if query.len() > 4096
        || query.split('&').any(str::is_empty)
        || !query
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'#' | b'\\' | b';'))
    {
        return None;
    }
    let mut fields = HashMap::new();
    for (name, value) in form_urlencoded::parse(query.as_bytes()) {
        if fields.insert(name, value).is_some() {
            return None;
        }
    }
    let client = fields.remove("client_id")?;
    let new = client == "dynamic_agent_client";
    if new {
        if fields.remove("agent_name_hint")? != "VARIANT-1" {
            return None;
        }
    } else if !(1..=256).contains(&client.len())
        || !client
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return None;
    }
    let host = fields.remove("ext_agent_host_id")?;
    let uuid = Uuid::try_parse(host.strip_prefix("urn:uuid:")?).ok()?;
    let state = fields.remove("state")?;
    let nonce = fields.remove("nonce")?;
    let challenge = fields.remove("code_challenge")?;
    (uuid.get_version_num() == 4
        && uuid.get_variant() == Variant::RFC4122
        && uuid.urn().to_string() == host
        && fields.remove("response_type")? == "code"
        && fields.remove("resource")? == RESOURCE
        && fields.remove("scope")? == SCOPES
        && fields.remove("code_challenge_method")? == "S256"
        && callback(&fields.remove("redirect_uri")?)
        && proof(&state)
        && proof(&nonce)
        && proof(&challenge)
        && state != nonce
        && nonce != challenge
        && state != challenge
        && fields.is_empty())
    .then_some(new)
}
