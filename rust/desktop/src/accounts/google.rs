use serde_json::Value;
use url::form_urlencoded;
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

pub const ID: &str = "google-antigravity-native";
pub(super) const UNCERTAIN: &str = "Google AI enrollment may already have happened. Check your Google account before trying again.";
const BASE: &str = "https://daily-cloudcode-pa.googleapis.com";
const AUTH: &str = "https://accounts.google.com/o/oauth2/v2/auth?";
pub(super) const FLOW: &str = "authorization_code_pkce";
const SCOPE: &str = concat!(
    "https://www.googleapis.com/auth/cloud-platform ",
    "https://www.googleapis.com/auth/userinfo.email ",
    "https://www.googleapis.com/auth/userinfo.profile ",
    "https://www.googleapis.com/auth/cclog ",
    "https://www.googleapis.com/auth/experimentsandconfigs"
);

pub(super) fn client(row: &Value, view: &Value) -> Option<String> {
    let id = view["client_id"].as_str()?;
    let prefix = id.strip_suffix(".apps.googleusercontent.com")?;
    let stored = view["stored"].as_bool()?;
    ((1..=128).contains(&prefix.len())
        && !prefix.starts_with('-')
        && !prefix.ends_with('-')
        && prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && row["origin"] == "builtin"
        && row["custom"] == false
        && row["base_url"] == BASE
        && row["base_url_editable"] == false
        && row["api_style"] == "google_ai.generate_content"
        && row["auth_style"] == "oauth"
        && row["auth_methods"].as_array()?.as_slice() == ["oauth"]
        && row["api_key_configured"] == false
        && row["credential_count"] == 0
        && view["provider"] == ID
        && view["google_pkce"] == true
        && view["managed_external"] == false
        && view["adapter"] == "google_ai.generate_content"
        && view["transport"] == "cloud_code_assist"
        && view["auth_flow"] == if stored { FLOW } else { "" })
    .then(|| id.to_owned())
}

fn redirect(uri: &str) -> bool {
    let Some(port) = uri
        .strip_prefix("http://127.0.0.1:")
        .and_then(|s| s.strip_suffix("/oauth-callback"))
    else {
        return false;
    };
    port.parse::<u16>()
        .is_ok_and(|n| n >= 1024 && n.to_string() == port)
}

fn token(value: &str) -> bool {
    value.len() == 43
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn query(client: &str, redirect: &str, state: &str, challenge: &str) -> Zeroizing<String> {
    Zeroizing::new(
        form_urlencoded::Serializer::new(String::new())
            .extend_pairs([
                ("client_id", client),
                ("redirect_uri", redirect),
                ("response_type", "code"),
                ("scope", SCOPE),
                ("state", state),
                ("access_type", "offline"),
                ("prompt", "consent select_account"),
                ("code_challenge", challenge),
                ("code_challenge_method", "S256"),
            ])
            .finish(),
    )
}

pub(super) fn valid_address(address: &str, client: &str) -> bool {
    let Some(suffix) = address.strip_prefix(AUTH).filter(|s| s.len() <= 2048) else {
        return false;
    };
    let mut fields = form_urlencoded::parse(suffix.as_bytes());
    let Some((_, target)) = fields.nth(1) else {
        return false;
    };
    let Some((_, state)) = fields.nth(2) else {
        return false;
    };
    let Some((_, challenge)) = fields.nth(2) else {
        return false;
    };
    redirect(&target)
        && token(&state)
        && token(&challenge)
        && state != challenge
        && query(client, &target, &state, &challenge).as_str() == suffix
}

#[cfg(any(test, feature = "smoke"))]
pub(crate) mod fixture {
    use super::*;
    use serde_json::json;
    pub const CLIENT: &str = "1234-ui.apps.googleusercontent.com";

    pub fn config(id: &str, stored: bool, revision: u64) -> Value {
        json!({"type":"config","request_id":id,"credential_revision_by_provider":{(ID):revision},
            "providers":[{"name":ID,"origin":"builtin","custom":false,"auth_methods":["oauth"],"api_style":"google_ai.generate_content",
                "auth_style":"oauth","base_url":BASE,"base_url_editable":false,"api_key_configured":false,"credential_count":0}],
            "oauth_by_provider":{(ID):{"provider":ID,"google_pkce":true,"adapter":"google_ai.generate_content",
                "transport":"cloud_code_assist","client_id":CLIENT,"managed_external":false,"stored":stored,"connected":stored,
                "usable":stored,"needs_refresh":false,"auth_flow":if stored {FLOW}else{""}}}})
    }

    pub fn pending(id: &str) -> Value {
        let suffix = query(
            CLIENT,
            "http://127.0.0.1:51121/oauth-callback",
            &"A".repeat(43),
            &"B".repeat(43),
        );
        json!({"type":"cloud:oauth:pending","request_id":id,"provider":ID,"auth_flow":FLOW,
               "verification_url":format!("{AUTH}{}",suffix.as_str()),"expires_in":600})
    }
}
