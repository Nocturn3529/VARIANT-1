use serde_json::{json, Value};
use std::collections::BTreeMap;
use variant1_host::{
    credentials::CredentialStore,
    models::{ChatOptions, ModelAccess, ModelCatalog},
};

const BASE: &str = "http://127.0.0.1:17081/v1";
const PRIVATE: &str = "private-fixture-marker";

fn fixture(provider: &str, selected: &str) -> Value {
    json!({
        "mode":"cloud",
        "cloud":{"provider":provider,"model":selected,
            "provider_options":{(provider):{"base_url":BASE,"synthetic_auth":true}}},
        "action_surface":{"support_matrix":[{"profile":"trusted-local.v1","status":"developer"}]}
    })
}

fn route(provider: &str, model: &str) -> Value {
    json!({"mode":"cloud","provider":provider,"model":model})
}

fn live(config: &Value, rows: Vec<Value>) -> ModelCatalog {
    let provider = config["cloud"]["provider"].as_str().unwrap().to_owned();
    ModelCatalog::with_discovered(config, None, &BTreeMap::from([(provider, rows)])).unwrap()
}

#[test]
fn checked_rows_bind_to_existing_provider_policy_and_default() {
    let mut config = fixture("opencode-go", "seed");
    config["action_surface"]["support_matrix"] = json!([
        {"profile":"trusted-local.v1","provider":"opencode-go","adapter":"openai.*","status":"qualified"},
        {"profile":"trusted-local.v1","model":"blocked","status":"revoked"},
    ]);
    let before = config.clone();
    let catalog = live(
        &config,
        vec![
            json!({"id":"gpt-6-luna","context_window":49000,
           "provider":"other","base_url":PRIVATE,"headers":{"X":PRIVATE},"api_key":PRIVATE,
           "mode":"local","synthetic_auth":false,"wire_transport":"ignored","profile":{"name":PRIVATE},
           "reasoning":{"default_effort":"low","mandatory":false},"adapter":"anthropic.messages"}),
            json!({"id":"gpt-6-luna","context_length":90000}),
            json!({"id":"blocked","selectable":true}),
            json!({"id":"gemini-4-argon","adapter":"openai.responses"}),
            json!({"id":"claude-3"}),
            json!({"id":"\nname"}),
            json!({"id":"a".repeat(301)}),
            json!("without-id"),
            json!({"name":"name-only"}),
        ],
    );
    assert_eq!(config, before);
    assert_eq!(catalog.len(), 2);
    assert_eq!(catalog.default, route("opencode-go", "seed"));
    assert_eq!(catalog.providers[0]["models"][0]["id"], "seed");
    assert_eq!(catalog.providers[0]["discovery"], "live");
    assert!(!catalog.providers.to_string().contains(PRIVATE));
    let selected = route("opencode-go", "gpt-6-luna");
    let model = catalog.resolve(&selected).unwrap();
    assert_eq!(model.limit, Some(49000));
    assert_eq!(model.profile.base_url(), BASE);
    assert_eq!(model.profile.adapter(), "openai.responses");
    assert_eq!(
        catalog.providers_for(&selected)[0]["models"][0]["id"],
        "gpt-6-luna"
    );
    let prepared = model
        .profile
        .prepare(
            &[json!({"role":"user","content":"hello"})],
            &ChatOptions::default(),
        )
        .unwrap();
    assert_eq!(prepared.url, format!("{BASE}/responses"));
    assert_eq!(
        prepared.headers["authorization"],
        "Bearer variant1-loopback-fixture"
    );
    assert!(!prepared.payload.to_string().contains(PRIVATE));
    for name in [
        "blocked",
        "gemini-4-argon",
        "claude-3",
        "without-id",
        "name-only",
    ] {
        assert!(catalog.resolve(&route("opencode-go", name)).is_none());
    }
    config["mode"] = json!("local");
    assert!(live(&config, vec![json!({"id":"another"})])
        .default
        .is_null());
}

#[test]
fn explicit_lists_include_only_declared_names_and_seed_limits_survive_refresh() {
    let mut config = fixture("openai", "live-only");
    config["cloud"]["provider_options"]["openai"]["models"] = json!([
        {"id":"configured","context_length":40000},"mapped","gpt-4o","gpt-4.1","fresh"
    ]);
    config["cloud"]["context_windows"] = json!({"openai/mapped":30000});
    let original = ModelCatalog::from_settings(&config).unwrap();
    let rows = vec![
        json!({"id":"configured","context_length":999999}),
        json!({"id":"mapped","context_length":888888}),
        json!({"id":"gpt-4o","context_length":2000000}),
        json!({"id":"gpt-4.1","context_length":64000}),
        json!({"id":"fresh","inputTokenLimit":7777}),
        json!({"id":"live-only","context_length":10000}),
    ];
    let refreshed = live(&config, rows.clone());
    assert_eq!(refreshed.len(), 5);
    assert!(refreshed.default.is_null());
    assert!(refreshed.resolve(&route("openai", "live-only")).is_none());
    for (name, expected) in [
        ("configured", 40000),
        ("mapped", 30000),
        ("gpt-4o", 128000),
        ("gpt-4.1", 64000),
        ("fresh", 7777),
    ] {
        assert_eq!(
            refreshed.resolve(&route("openai", name)).unwrap().limit,
            Some(expected)
        );
    }
    assert_eq!(
        original.resolve(&route("openai", "fresh")).unwrap().limit,
        None
    );
    assert_eq!(
        original.resolve(&route("openai", "gpt-4.1")).unwrap().limit,
        Some(1_047_576)
    );
    assert_eq!(original.providers[0]["discovery"], "seed");
    config["cloud"]["provider_options"]["openai"]["models"] = json!([]);
    assert!(live(&config, rows).is_empty());
}

#[test]
fn disabled_missing_revoked_and_malformed_providers_cannot_be_added() {
    let mut config = fixture("openai", "seed");
    let rows = vec![json!({"id":"shadow","base_url":BASE,"synthetic_auth":true})];
    let options = json!({"base_url":BASE,"synthetic_auth":true});
    for flag in [json!(false), json!("true"), Value::Null] {
        config["cloud"]["provider_options"]["openai"]["discover_models"] = flag;
        let catalog = live(&config, rows.clone());
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog.providers[0]["discovery"], "seed");
        assert_eq!(catalog.default, route("openai", "seed"));
        assert!(ModelAccess::builtin_discovery(&config, None, "openai").is_err());
    }
    for item in [
        json!({"base_url":BASE}),
        json!({"base_url":BASE,"synthetic_auth":true,"enabled":false}),
        json!({"base_url":BASE,"synthetic_auth":true,"models":false}),
        json!({"base_url":BASE,"synthetic_auth":true,"profile":{"wire":"other"}}),
        json!({"synthetic_auth":true}),
    ] {
        config["cloud"]["provider_options"]["openai"] = item;
        assert!(live(&config, rows.clone()).is_empty());
    }
    config["cloud"]["provider_options"]["openai"] = options;
    config["action_surface"]["support_matrix"] = json!([]);
    assert!(live(&config, rows.clone()).is_empty());
    assert!(live(&fixture("unsupported", "seed"), rows).is_empty());
}

#[test]
fn custom_discovery_needs_explicit_consent_and_does_not_add_or_retarget_models() {
    let id = "custom-isolated";
    let mut config = fixture(id, "first");
    config["cloud"]["provider_options"] = json!({});
    config["cloud"]["custom_endpoints"] = json!([{
        "id":id,"model":"first","models":["second"],"base_url":BASE,
        "api_style":"openai","discover_models":true
    }]);
    let rows = vec![
        json!({"id":"first","context_length":9000,"base_url":PRIVATE,"api_style":"gemini"}),
        json!({"id":"second","context_length":10000}),
        json!({"id":"not-allowed"}),
    ];
    let catalog = live(&config, rows.clone());
    assert_eq!(catalog.len(), 2);
    assert_eq!(catalog.providers[0]["discovery"], "live");
    assert_eq!(catalog.default, route(id, "first"));
    let model = catalog.resolve(&catalog.default).unwrap();
    assert_eq!(model.limit, Some(9000));
    assert_eq!(model.profile.base_url(), BASE);
    assert_eq!(
        catalog.resolve(&route(id, "second")).unwrap().limit,
        Some(10000)
    );
    assert!(catalog.profile_for(&route(id, "not-allowed")).is_none());
    for flag in [json!(false), Value::Null, json!("true")] {
        config["cloud"]["custom_endpoints"][0]["discover_models"] = flag;
        assert_eq!(
            live(&config, rows.clone())
                .resolve(&catalog.default)
                .unwrap()
                .limit,
            None
        );
    }
    config["cloud"]["custom_endpoints"][0]["discover_models"] = json!(true);
    config["cloud"]["provider_options"][id] = json!({"discover_models":false});
    assert_eq!(
        live(&config, rows.clone())
            .resolve(&catalog.default)
            .unwrap()
            .limit,
        None
    );
    config["cloud"]["retired_custom_endpoint_ids"] =
        json!({(ModelCatalog::endpoint_fingerprint(id)):true});
    assert!(live(&config, rows).is_empty());
}

#[test]
fn qualified_router_controls_are_bounded_and_do_not_override_explicit_rows() {
    let mut config = fixture("openrouter", "cold");
    let rows = vec![
        json!({"id":"cold","reasoning":{"mandatory":true,"default_effort":"high",
            "supported_efforts":["max","none","high","other"],"url":PRIVATE}}),
        json!({"id":"switch","reasoning":{"mandatory":false,"default_enabled":false}}),
        json!({"id":"unknown","reasoning_efforts":["high"]}),
        json!({"id":"flag","supported_parameters":["reasoning","secret"]}),
    ];
    let catalog = live(&config, rows.clone());
    let values = &catalog.providers[0]["models"];
    assert_eq!(values[0]["reasoning_efforts"], json!(["high", "max"]));
    assert_eq!(values[0]["reasoning_mandatory"], true);
    assert_eq!(catalog.default["reasoning_effort"], "high");
    assert_eq!(values[1]["reasoning_toggle"], true);
    assert_eq!(values[2]["reasoning_supported"], false);
    assert_eq!(values[3]["reasoning_supported"], true);
    assert!(!values.to_string().contains(PRIVATE));
    let mut unknown = route("openrouter", "unknown");
    unknown["reasoning_effort"] = json!("high");
    assert!(catalog.profile_for(&unknown).is_none());
    let mut selected = route("openrouter", "cold");
    selected["reasoning_effort"] = json!("none");
    assert!(catalog.normalized_route(&selected).is_none());
    selected["reasoning_effort"] = json!("max");
    assert!(catalog.profile_for(&selected).is_some());
    config["cloud"]["provider_options"]["openrouter"]["models"] = json!([
        {"id":"cold","reasoning":{"mandatory":true,"supported_efforts":["low"],"default_effort":"low"}}
    ]);
    let explicit = live(&config, rows);
    assert_eq!(
        explicit.providers[0]["models"][0]["reasoning_efforts"],
        json!(["low"])
    );
    assert_eq!(explicit.default["reasoning_effort"], "low");
    assert!(explicit.profile_for(&selected).is_none());
}

#[test]
fn saved_loopback_grants_are_required_and_retirement_invalidates_checked_routes() {
    let temp = tempfile::tempdir().unwrap();
    let key = temp.path().join("synthetic.key");
    #[cfg(unix)]
    {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&key)
            .unwrap();
        writeln!(file, "{}", fernet::Fernet::generate_key()).unwrap();
    }
    #[cfg(windows)]
    std::fs::write(&key, b"synthetic fixture").unwrap();
    let key = key.canonicalize().unwrap();
    let sealed = CredentialStore::open(&key).unwrap().seal(PRIVATE).unwrap();
    let mut config = fixture("openai", "seed");
    config["cloud"]["provider_options"]["openai"] = json!({"base_url":BASE});
    config["cloud"]["credential_pools"]["openai"] =
        json!([{"id":"one","base_url":BASE,"secret":sealed.encoded()}]);
    let rows = BTreeMap::from([(
        "openai".to_owned(),
        vec![json!({"id":"live","base_url":PRIVATE,"synthetic_auth":true})],
    )]);
    let access = ModelAccess::open(&config, &key).unwrap();
    assert!(ModelCatalog::with_discovered(&config, None, &rows)
        .unwrap()
        .is_empty());
    let selected = route("openai", "live");
    let catalog = ModelCatalog::with_discovered(&config, Some(&access), &rows).unwrap();
    let profile = catalog.profile_for(&selected).unwrap();
    assert_eq!(profile.base_url(), BASE);
    assert!(profile.needs_credential());
    let bound = access
        .authenticate(&config, &selected, profile.clone(), "test-chat")
        .unwrap();
    assert!(bound.is_loopback());
    assert!(!bound.needs_credential());
    assert!(!catalog.providers.to_string().contains(PRIVATE));
    let mut changed = config.clone();
    changed["cloud"]["provider_options"]["openai"]["base_url"] = json!("http://127.0.0.1:17082/v1");
    assert!(
        ModelCatalog::with_discovered(&changed, Some(&access), &rows)
            .unwrap()
            .is_empty()
    );
    assert!(access
        .authenticate(&changed, &selected, profile.clone(), "test-chat")
        .is_err());
    access.retire();
    assert!(access
        .authenticate(&config, &selected, profile, "test-chat")
        .is_err());
    assert!(ModelCatalog::with_discovered(&config, Some(&access), &rows)
        .unwrap()
        .is_empty());
}

#[test]
fn checked_order_is_bounded_without_displacing_an_existing_configured_seed() {
    let rows = (0..601)
        .map(|n| json!({"id":format!("model-{n}")}))
        .collect();
    let catalog = live(&fixture("openai", "seed"), rows);
    assert_eq!(catalog.len(), 500);
    assert_eq!(catalog.providers[0]["models"][0]["id"], "seed");
    assert_eq!(catalog.providers[0]["models"][499]["id"], "model-498");
    assert!(catalog.resolve(&route("openai", "model-499")).is_none());
}
