use super::*;

fn builtin(provider: &str, base: &str) -> Discovery {
    let profile = ChatProfile::builtin_loopback(provider, "models", base).unwrap();
    Discovery::new(profile, Some("synthetic-token-01")).unwrap()
}

#[test]
fn go_lists_only_chat_models_at_the_fixed_workspace_endpoint() {
    let profile = ChatProfile::builtin("opencode-go", "models").unwrap();
    let check = Discovery::new(profile, Some("synthetic-token-01")).unwrap();
    assert_eq!(check.target, "https://opencode.ai/inference/go/v1/models");
    assert_eq!(check.headers[AUTHORIZATION], "Bearer synthetic-token-01");
    let rows = details(
        &check,
        json!({"data":[
            {"id":"embed","type":"embedding"},
            {"id":"decision","type":"decision"},
            {"id":"../other","type":"chat"},
            {"id":"kimi-k3","type":"chat","limit":{"context":262144},
              "api":{"base_url":"https://example.invalid"}},
            {"id":"kimi-k3","type":"chat"}
        ]}),
    )
    .unwrap();
    assert_eq!(rows, vec![json!({"id":"kimi-k3","context_length":262144})]);
}

#[test]
fn subscription_discovery_uses_the_fixed_regional_messages_api_headers() {
    for (provider, expected) in [
        (
            "minimax-oauth",
            "https://api.minimax.io/anthropic/v1/models",
        ),
        (
            "minimax-oauth-cn",
            "https://api.minimaxi.com/anthropic/v1/models",
        ),
    ] {
        let profile = ChatProfile::subscription(provider, "models").unwrap();
        let listing = Discovery::new(profile, Some("synthetic-listing-only")).unwrap();
        assert_eq!(listing.target, expected);
        assert_eq!(listing.headers["x-api-key"], "synthetic-listing-only");
        assert!(listing.headers["x-api-key"].is_sensitive());
        assert_eq!(listing.headers["anthropic-version"], "2023-06-01");
        assert!(!listing.headers.contains_key("authorization"));
        let data = json!({"data":[{"id":"MiniMax-M2.7","context_window":123000,"label":"synthetic-listing-only"},
            {"id":"reflected-synthetic-listing-only"},{"name":"ignored"}]});
        assert_eq!(
            details(&listing, data).unwrap(),
            vec![json!({"id":"MiniMax-M2.7","context_length":123000})]
        );
    }
}

#[test]
fn nebius_targets_the_verbose_listing_for_the_exact_provider() {
    for base in ["http://127.0.0.1:1711", "http://127.0.0.1:1711/v1"] {
        let listing = builtin("nebius-token-factory", base);
        assert_eq!(
            listing.target,
            "http://127.0.0.1:1711/v1/models?verbose=true"
        );
        assert_eq!(
            builtin("openai", base).target,
            "http://127.0.0.1:1711/v1/models"
        );
    }
}

fn details(request: &Discovery, payload: Value) -> Option<Vec<Value>> {
    request.details(&serde_json::to_vec(&payload).unwrap())
}

#[test]
fn codex_requires_a_bound_device_grant_and_parses_the_first_party_listing() {
    let mut fixture = crate::models::client::codex_tests::Fixture::new();
    let access = fixture.access();
    let request = access
        .subscription_discovery(&fixture.settings, CODEX)
        .unwrap();
    assert_eq!(
        request.target,
        "https://chatgpt.com/backend-api/codex/models?client_version=1.0.0"
    );
    assert_eq!(request.headers["authorization"], "Bearer synthetic-access");
    assert_eq!(request.headers["chatgpt-account-id"], "synthetic-account");
    assert!(request.headers["chatgpt-account-id"].is_sensitive());
    assert_eq!(request.headers["accept"], "application/json");
    assert_eq!(request.headers["content-type"], "application/json");
    assert_eq!(request.headers["originator"], "VARIANT-1");
    assert_eq!(request.headers["user-agent"], "VARIANT-1/0.1.0");
    assert!(!request.headers.contains_key("session_id"));
    assert!(!request.headers.contains_key("x-api-key"));
    let rows = json!([
        {"slug":"gpt-5.6-luna","id":"gpt-alternative","context_length":5000000,"display_name":"ignored"},
        {"slug":"gpt-5.6-luna","visibility":"list"},
        {"id":"gpt-5.5","model":"gpt-ignore"},
        {"model":"gpt-5.3-codex-spark"},
        {"slug":"gpt-hidden","visibility":" Hidden "},{"id":"gpt-denied","visibility":"hide"},
        {"slug":"gpt-synthetic-account"},{"id":"gpt-synthetic-access"},{"id":"gpt-5 /path"},
        {"model":"o3"}, {"id":"gpt-"}, "gpt-bare", null, {}
    ]);
    let expected = vec![
        json!({"id":"gpt-5.6-luna"}),
        json!({"id":"gpt-5.5"}),
        json!({"id":"gpt-5.3-codex-spark"}),
    ];
    assert_eq!(
        details(&request, json!({"models":rows,"data":[{"id":"gpt-other"}]})).unwrap(),
        expected
    );
    assert_eq!(details(&request, json!({"data":rows})).unwrap(), expected);
    assert!(details(&request, json!([{"id":"gpt-test"}])).is_none());
    fixture.settings["cloud"]["provider_options"][CODEX] = json!({"discover_models":false});
    assert!(fixture
        .access()
        .subscription_discovery(&fixture.settings, CODEX)
        .is_err());
}

#[test]
fn gemini_uses_generating_names_and_input_limit_only() {
    let discovery = builtin("gemini", "http://127.0.0.1:1711/gemini/v1beta");
    assert_eq!(
        discovery.target,
        "http://127.0.0.1:1711/gemini/v1beta/models?pageSize=100"
    );
    let payload = json!({"models":[
        {"id":"forged", "name":"models/gemini-1", "inputTokenLimit":24000,"outputTokenLimit":2,
            "supportedGenerationMethods":["generateContent"],"description":"synthetic-token-01"},
        {"name":"models/gemini-1","inputTokenLimit":42,"supportedGenerationMethods":["generateContent"]},
        {"name":"models/gemini-2","supportedGenerationMethods":["embedContent","streamGenerateContent"]},
        {"name":"models/gemini-3","supportedGenerationMethods":["embedContent"]},
        {"name":"models/no-method"},
        {"id":"id-only","supportedGenerationMethods":["generateContent"]},
        {"name":"models/invalid/path","supportedGenerationMethods":["generateContent"]},
        {"name":"models/secret-synthetic-token-01","supportedGenerationMethods":["generateContent"]},
        {"name":"models/bad","supportedGenerationMethods":"generateContent"}
    ], "nextPageToken":"synthetic-token-01"});
    assert_eq!(
        details(&discovery, payload).unwrap(),
        vec![
            json!({"id":"gemini-1","context_length":24000}),
            json!({"id":"gemini-2"})
        ]
    );
    assert!(details(&discovery, json!({"data":[{"id":"x"}]})).is_none());
    assert!(details(&discovery,json!({"models":[{"name":"models/embedding","supportedGenerationMethods":["embedContent"]}]})).is_none());
    assert_eq!(details(&discovery, json!({"models":[]})), Some(vec![]));
}

#[test]
fn custom_listings_keep_their_shapes_bound_names_and_reject_reflected_credentials() {
    let profile = ChatProfile::gemini("http://127.0.0.1:1711/v1", "model").unwrap();
    let probe = Discovery::loopback(profile, Some("synthetic-token-01")).unwrap();
    assert_eq!(probe.target, "http://127.0.0.1:1711/v1/models");
    let rows = json!([
        {"id":"first","context_window":16000,"name":"secret","headers":{"Authorization":"secret"}},
        "β", "first", {"name":"models/second","context_length":false,"inputTokenLimit":1},
        null,5,"", " ", "trailing\n", "over\nline", "a".repeat(301),
        "Bearer synthetic-token-01", "model-synthetic-token-01", "synthetic-token-01"
    ]);
    let expected = vec![
        json!({"id":"first","context_length":16000}),
        json!({"id":"β"}),
        json!({"id":"second","context_length":1}),
    ];
    for payload in [rows.clone(), json!({"data":rows}), json!({"models":rows})] {
        assert_eq!(details(&probe, payload).unwrap(), expected);
    }
    let many = json!((0..550).map(|n| n.to_string()).collect::<Vec<_>>());
    let bounded = details(&probe, many).unwrap();
    assert_eq!(bounded.len(), 500);
    assert_eq!(bounded.last().unwrap()["id"], "499");
}

#[test]
fn provider_details_keep_only_exact_integer_windows_and_qualified_openrouter_options() {
    let openrouter = builtin("openrouter", "http://127.0.0.1:1711/v1");
    let payload = json!({"data":[
        {"id":"model","context_length": 2147483647,"reasoning":{
            "supported_efforts":["high","unknown","high","low"],"mandatory":true,
            "default_effort":"high","default_enabled":true,"key":"synthetic-token-01"
        }, "url":"synthetic-token-01","api_key":"synthetic-token-01"},
        {"id":"levels","context_length":2147483648u64,"reasoning":{"supported_efforts":null}},
        {"id":"flag","context_length":1.0, "supported_parameters":["reasoning","secret"]},
        {"id":"invalid","context_length":"50000","reasoning":{"mandatory":"true"}},
        {"id":"missing","context_length":0,"reasoning":{"supported_efforts":["SECRET"]}},
        {"id":"plain","context_length":-1,"supported_parameters":["none"]},
        {"name":"skip-bare-name"},"bare","echo synthetic-token-01",{"id":"echo synthetic-token-01"}
    ]});
    assert_eq!(
        details(&openrouter, payload.clone()).unwrap(),
        vec![
            json!({"id":"model","context_length":2147483647,"reasoning":{
                "supported_efforts":["low","high"],"mandatory":true,"default_effort":"high","default_enabled":true
            }}),
            json!({"id":"levels","reasoning":{"supported_efforts":null}}),
            json!({"id":"flag","reasoning":{}}),
            json!({"id":"invalid"}),
            json!({"id":"missing"}),
            json!({"id":"plain"})
        ]
    );
    let other = builtin("openai", "http://127.0.0.1:1711/v1");
    let result = details(&other, payload).unwrap();
    assert_eq!(result.len(), 6);
    assert!(result.iter().all(|row| row.get("reasoning").is_none()));
    assert!(other
        .details(br#"{"data":[{"id":"x","context_length":{"$serde_json::private::Number":"9"}}]}"#)
        .is_none());
}
