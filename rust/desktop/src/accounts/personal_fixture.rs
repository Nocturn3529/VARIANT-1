use serde_json::{Value, json};

pub(crate) fn config(id: &str, stored: bool) -> Value {
    json!({
        "type":"config", "request_id":id,
        "providers":[{
            "name":"xai","custom":false,"origin":"builtin",
            "auth_style":if stored {"oauth"} else {"api_key"},
            "api_style":if stored {"xai.responses"} else {"openai.chat_completions"},
            "auth_methods":if stored {json!(["oauth"])} else {json!(["api_key","oauth"])}
        }],
        "credential_revision_by_provider":{"xai":if stored {37} else {38}},
        "oauth_by_provider":{"xai":{
            "provider":"xai","stored":stored,"connected":stored,"usable":stored,
            "needs_refresh":false,"managed_external":false,"personal_pkce":true,
            "policy":"subscription_first","key_after_disconnect":true,"auth_flow":"pkce",
            "adapter":"xai.responses","transport":"responses"
        }}
    })
}

pub(crate) fn pending(id: &str) -> Value {
    let mut address = url::Url::parse("https://auth.x.ai/oauth2/authorize").unwrap();
    address.query_pairs_mut().extend_pairs([
        ("response_type", "code"),
        ("client_id", "b1a00492-073a-47ea-816f-4c329264a828"),
        ("redirect_uri", "http://127.0.0.1:56121/callback"),
        (
            "scope",
            "openid profile email offline_access grok-cli:access api:access",
        ),
        ("code_challenge", &"C".repeat(43)),
        ("code_challenge_method", "S256"),
        ("state", &"S".repeat(43)),
        ("nonce", &"N".repeat(43)),
        ("plan", "generic"),
        ("referrer", "variant1-dev"),
    ]);
    json!({"type":"cloud:oauth:pending","request_id":id,"provider":"xai","auth_flow":"pkce",
        "verification_url":address.as_str(),"expires_in":300})
}
