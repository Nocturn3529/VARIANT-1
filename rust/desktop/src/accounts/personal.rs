use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Personal {
    pub policy: &'static str,
    pub key_after_disconnect: bool,
}

impl Personal {
    pub(super) fn parse(row: &Value, view: &Value) -> Option<Self> {
        if row["custom"] != false
            || row["origin"] != "builtin"
            || !matches!(row["auth_style"].as_str(), Some("api_key" | "oauth"))
            || !matches!(
                row["api_style"].as_str(),
                Some("openai.chat_completions" | "xai.responses")
            )
            || !row["auth_methods"]
                .as_array()?
                .iter()
                .any(|method| method == "oauth")
            || view["provider"] != "xai"
            || view["managed_external"] != false
            || view["personal_pkce"] != true
            || view["auth_flow"] != "pkce"
            || view["adapter"] != "xai.responses"
            || view["transport"] != "responses"
        {
            return None;
        }
        let key_after_disconnect = view["key_after_disconnect"].as_bool()?;
        let policy = match view["policy"].as_str()? {
            "subscription_first" => "subscription_first",
            "subscription_only" if !key_after_disconnect => "subscription_only",
            "try_both" => "try_both",
            _ => return None,
        };
        Some(Self {
            policy,
            key_after_disconnect,
        })
    }

    pub fn description(self) -> &'static str {
        match self.policy {
            "subscription_first" => "This profile uses your subscription first.",
            "subscription_only" => "This profile only uses your subscription.",
            _ => "This profile can also use an API key. API requests can incur charges.",
        }
    }
}

pub(super) fn valid_address(address: &str) -> bool {
    if address.len() > 2048 || !address.bytes().all(|b| b.is_ascii_graphic()) {
        return false;
    }
    let Some((endpoint, query)) = address.split_once('?') else {
        return false;
    };
    if !matches!(
        endpoint,
        "https://auth.x.ai/oauth2/auth"
            | "https://auth.x.ai/oauth2/authorize"
            | "https://accounts.x.ai/oauth2/auth"
            | "https://accounts.x.ai/oauth2/authorize"
    ) {
        return false;
    }
    let mut fields = HashMap::with_capacity(10);
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return false;
        };
        if fields.len() == 10 || fields.insert(key, value).is_some() {
            return false;
        }
    }
    let field = |key: &str| fields.get(key).copied().unwrap_or_default();
    let challenge = field("code_challenge");
    let state = field("state");
    let nonce = field("nonce");
    field("response_type") == "code"
        && field("client_id") == "b1a00492-073a-47ea-816f-4c329264a828"
        && field("redirect_uri") == "http%3A%2F%2F127.0.0.1%3A56121%2Fcallback"
        && field("scope") == "openid+profile+email+offline_access+grok-cli%3Aaccess+api%3Aaccess"
        && field("code_challenge_method") == "S256"
        && field("plan") == "generic"
        && field("referrer") == "variant1-dev"
        && challenge != state
        && state != nonce
        && challenge != nonce
        && [challenge, state, nonce].iter().all(|value| {
            value.len() == 43
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
}
