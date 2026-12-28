//! Synthetic account frames shared by unit tests and isolated native smoke.
//! No token, provider request, real registration, browser or callback listener.
use super::Provider;
use serde_json::{Value, json};

pub(crate) const REGISTRATION: &str = "00001234abcdef01";

pub(crate) fn config(id: &str, saved: bool, stored: bool) -> Value {
    json!({
        "type":"config", "request_id":id,
        "providers":[{
            "name":"chatgpt","origin":"builtin","custom":false,
            "auth_style":"oauth","auth_methods":["oauth"],"api_style":"chatgpt.responses",
            "base_url":"https://api.openai.com/v1","base_url_editable":false,
            "configured":stored,"api_key_configured":false,"credential_count":0
        }],
        "credential_revision_by_provider":{"chatgpt":if stored {19} else {18}},
        "oauth_by_provider":{"chatgpt":{
            "provider":"chatgpt","stored":stored,"connected":stored,"usable":stored,
            "adapter":"chatgpt.responses","transport":"responses","managed_external":false,
            "auth_flow":if stored {"pkce"}else{""},"token_type":"Bearer",
            "scope":if stored {"chatgpt.tokens.use.direct"}else{""},
            "account_id_present":stored,"client_id_set":stored,"needs_refresh":false,
            "registrations":if saved || stored {json!([{"id":REGISTRATION,"active":stored}])} else {json!([])}
        }}
    })
}

pub(crate) fn legacy(frame: &mut Value, provider: Provider) {
    let id = provider.id();
    frame["providers"].as_array_mut().unwrap().push(json!({
        "name":id,"origin":"builtin","custom":false,"auth_style":"oauth",
        "configured":false,"auth_methods":["oauth"]
    }));
    frame["credential_revision_by_provider"][id] = json!(37);
    frame["oauth_by_provider"][id] = json!({
        "provider":id,"stored":true,"connected":false,"usable":false,"needs_refresh":false,
        "managed_external":false,"disconnect_only":true
    });
    if provider == Provider::Xai {
        frame["oauth_by_provider"][id]["policy"] = json!("subscription_first");
        frame["oauth_by_provider"][id]["key_after_disconnect"] = json!(false);
    }
}

pub(crate) fn pending(id: &str, saved: bool) -> Value {
    let mut address = url::Url::parse("https://auth.openai.com/api/accounts/authorize").unwrap();
    {
        let mut fields = address.query_pairs_mut();
        if saved {
            fields.append_pair("client_id", "synthetic_public_registration");
        } else {
            fields.append_pair("client_id", "dynamic_agent_client");
            fields.append_pair("agent_name_hint", "VARIANT-1");
        }
        fields.extend_pairs([
            (
                "ext_agent_host_id",
                "urn:uuid:00000000-0000-4000-a000-000000000001",
            ),
            ("response_type", "code"),
            ("redirect_uri", "http://127.0.0.1:58111/auth/callback"),
            (
                "scope",
                "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
            ),
            ("resource", "https://api.openai.com/v1"),
            ("state", &"S".repeat(43)),
            ("nonce", &"N".repeat(43)),
            ("code_challenge", &"C".repeat(43)),
            ("code_challenge_method", "S256"),
        ]);
    }
    json!({"type":"cloud:oauth:pending","request_id":id,"provider":"chatgpt",
        "auth_flow":"pkce","verification_url":address.as_str(),"expires_in":300})
}
#[cfg(test)]
pub(crate) fn key(frame: &mut Value, id: &str, base: &str) {
    frame["providers"].as_array_mut().unwrap().push(json!({
        "name":id,"origin":"builtin","custom":false,"auth_style":"api_key",
        "base_url_editable":false,"auth_methods":["api_key"],"base_url":base,"credential_count":1,
        "configured":true,"api_key_configured":true,
        "api_key_review":{"guard":"ab".repeat(32),"revision":23,"count":1,"base_url":base}
    }));
    frame["credential_revision_by_provider"][id] = json!(23);
    frame["credentials_by_provider"][id] =
        json!([{"id":"test-1","enabled":true,"status":"ready","priority":0,"base_url":base}]);
}
