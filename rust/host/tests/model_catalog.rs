use serde_json::{json, Value};
use std::fs;
use variant1_host::models::{ChatOptions, ChatProfile, Endpoint, ModelCatalog};

const BASE: &str = "http://127.0.0.1:39843";
const SENTINEL: &str = "synthetic-config-marker";

fn route(provider: &str, model: &str) -> Value {
    json!({"mode":"cloud","provider":provider,"model":model})
}

fn settings(provider: &str, model: &str, models: Value) -> Value {
    json!({"mode":"cloud","cloud":{
        "provider":provider,"model":model,
        "keys":{(provider):SENTINEL},
        "oauth":{(provider):{"access_token":SENTINEL}},
        "provider_options":{(provider):{
            "enabled":true,"base_url":BASE,"synthetic_auth":true,"models":models,
            "api_key":SENTINEL,"headers":{"authorization":SENTINEL}}}
        },
        "action_surface":{"support_matrix":[{"profile":"trusted-local.v1","status":"developer"}]}
    })
}

fn prepare(catalog: &ModelCatalog, selected: &Value) -> Value {
    catalog
        .profile_for(selected)
        .unwrap()
        .prepare(
            &[json!({"role":"user","content":"test"})],
            &ChatOptions::default(),
        )
        .unwrap()
        .payload
}

#[test]
fn only_known_builtins_and_explicit_synthetic_auth_on_literal_loopback_are_dialable() {
    let mut settings = settings("openai", "gpt-5.4", json!(["gpt-5.4"]));
    settings["cloud"]["provider_options"]["openai-codex"] =
        json!({"base_url":BASE,"synthetic_auth":true,"models":["gpt-5.4"]});
    settings["cloud"]["provider_options"]["unknown"] =
        settings["cloud"]["provider_options"]["openai"].clone();
    let options = &settings["cloud"]["provider_options"]["openai"];
    for (key, value) in [
        ("synthetic_auth", json!(false)),
        ("synthetic_auth", json!("true")),
        ("synthetic_auth", json!(null)),
        ("base_url", json!("https://api.example.invalid")),
        ("base_url", json!("http://localhost:8000")),
        ("base_url", json!("http://127.0.0.1@not-loopback.invalid")),
        ("base_url", json!("http://user:pass@127.0.0.1")),
        ("base_url", json!("http://127.0.0.1/?key=fixture")),
        ("base_url", json!("http://127.0.0.1/#fragment")),
        ("base_url", json!("file:///tmp/test")),
        ("enabled", json!(false)),
        ("enabled", json!("yes")),
        ("profile", json!({"api_style":"anthropic"})),
        ("models", json!([])),
        ("models", json!(null)),
        ("models", json!(["", " \t", " test", "invalid\nname"])),
    ] {
        let mut config = settings.clone();
        config["cloud"]["provider_options"]["openai"][key] = value;
        let catalog = ModelCatalog::from_settings(&config).unwrap();
        assert!(catalog.is_empty());
        assert_eq!(catalog.default, Value::Null);
    }
    for key in ["base_url", "synthetic_auth"] {
        let mut config = settings.clone();
        config["cloud"]["provider_options"]["openai"]
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert!(ModelCatalog::from_settings(&config).unwrap().is_empty());
    }
    assert_eq!(options["base_url"], BASE);
    assert_eq!(ModelCatalog::from_settings(&settings).unwrap().len(), 1);
}

#[test]
fn all_builtins_reuse_the_existing_wire_rules_without_echoing_or_consulting_user_keys() {
    let mut cfg = settings("anthropic", "demo", json!(["demo"]));
    for id in ChatProfile::builtin_providers() {
        cfg["cloud"]["provider_options"][id] =
            cfg["cloud"]["provider_options"]["anthropic"].clone();
        cfg["cloud"]["keys"][id] = json!(SENTINEL);
    }
    let with_xai_key = ModelCatalog::from_settings(&cfg).unwrap();
    assert!(with_xai_key.profile_for(&route("xai", "demo")).is_none());
    assert_eq!(
        with_xai_key.len() + 1,
        ChatProfile::builtin_providers().count()
    );
    cfg["cloud"]["keys"].as_object_mut().unwrap().remove("xai");
    for key in ["credential_pools", "oauth"] {
        let mut with_account = cfg.clone();
        with_account["cloud"][key]["xai"] = json!({"id":SENTINEL});
        assert!(ModelCatalog::from_settings(&with_account)
            .unwrap()
            .profile_for(&route("xai", "demo"))
            .is_none());
    }
    let catalog = ModelCatalog::from_settings(&cfg).unwrap();
    assert_eq!(catalog.len(), ChatProfile::builtin_providers().count());
    for id in ChatProfile::builtin_providers() {
        let selected = route(id, "demo");
        let profile = catalog.profile_for(&selected).unwrap();
        assert!(profile.is_loopback());
        assert_eq!(
            profile.adapter(),
            ChatProfile::builtin(id, "demo").unwrap().adapter()
        );
        let sent = profile
            .prepare(
                &[json!({"role":"user","content":"fixture"})],
                &ChatOptions::default(),
            )
            .unwrap();
        let key = match profile.endpoint() {
            Endpoint::Anthropic => "x-api-key",
            Endpoint::Gemini => "x-goog-api-key",
            _ => "authorization",
        };
        let header = sent.headers.get(key).unwrap();
        assert!(header.is_sensitive());
        assert_eq!(
            header.to_str().unwrap(),
            if key == "authorization" {
                "Bearer variant1-loopback-fixture"
            } else {
                "variant1-loopback-fixture"
            }
        );
        assert!(sent
            .headers
            .values()
            .all(|v| !v.to_str().unwrap().contains(SENTINEL)));
        assert!(!sent.payload.to_string().contains(SENTINEL));
        let options = catalog.providers_for(&selected);
        assert_eq!(options[0]["id"], id);
        let raw = options.to_string();
        for marker in [SENTINEL, BASE, "variant1-loopback-fixture"] {
            assert!(!raw.contains(marker));
        }
    }
}

#[test]
fn profile_loading_requires_a_valid_file_and_never_guesses_a_replacement_default() {
    let root = tempfile::tempdir().unwrap();
    assert!(ModelCatalog::load(root.path()).unwrap().is_empty());
    let dir = root.path().join("config");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("llm_config.json");
    fs::write(&path, "{not json").unwrap();
    assert!(ModelCatalog::load(root.path()).is_err());
    let mut config = settings("zai", "glm-5", json!(["glm-5", "glm-5.4", "glm-5"]));
    for (explicit, expected) in [
        ("", route("zai", "glm-5")),
        (
            "glm-5.4",
            json!({"mode":"cloud","provider":"zai","model":"glm-5.4","reasoning_effort":"max"}),
        ),
        ("stale", Value::Null),
    ] {
        config["cloud"]["zai_model"] = json!(explicit);
        fs::write(&path, config.to_string()).unwrap();
        let catalog = ModelCatalog::load(root.path()).unwrap();
        assert_eq!(catalog.len(), 2);
        assert_eq!(catalog.default, expected);
    }
    config["mode"] = json!("local");
    config["cloud"]["zai_model"] = json!("");
    assert_eq!(
        ModelCatalog::from_settings(&config).unwrap().default,
        Value::Null
    );
    config["mode"] = json!("cloud");
    config["cloud"]["provider_options"]["zai"]
        .as_object_mut()
        .unwrap()
        .remove("models");
    let explicit = ModelCatalog::from_settings(&config).unwrap();
    assert_eq!(explicit.len(), 1);
    assert_eq!(explicit.default, route("zai", "glm-5"));
    config["cloud"]["model"] = json!("");
    assert!(ModelCatalog::from_settings(&config).unwrap().is_empty());
}

#[test]
fn current_first_and_matrix_denial_use_the_actual_wire_adapter() {
    let mut cfg = settings(
        "opencode-go",
        "glm-5.4",
        json!([
            "glm-5.4",
            "gpt-6-luna",
            "qwen4-max",
            "qwen4-max",
            "gemini-4-argon",
            "glm-5.3"
        ]),
    );
    cfg["cloud"]["provider_options"]["anthropic"] =
        json!({"synthetic_auth":true,"base_url":BASE,"models":["claude-sonnet-4-6"]});
    cfg["action_surface"]["support_matrix"] = json!([
        {"profile":"trusted-local.v1","provider":"opencode-go","adapter":"openai.*","status":"qualified"},
        {"profile":"trusted-local.v1","provider":"opencode-go","adapter":"anthropic.messages","status":"canary"},
        {"profile":"trusted-local.v1","provider":"anthropic","adapter":"anthropic.*","status":"developer"},
        {"profile":"trusted-local.v1","provider":"OPENCODE-GO","model":"GLM-5.3","status":"revoked"}
    ]);
    let catalog = ModelCatalog::from_settings(&cfg).unwrap();
    assert_eq!(catalog.len(), 4);
    let current = route("opencode-go", "gpt-6-luna");
    let options = catalog.providers_for(&current);
    assert_eq!(options[0]["name"], "OpenCode Go");
    assert_eq!(options[0]["models"][0]["id"], "gpt-6-luna");
    assert_eq!(catalog.providers[0]["name"], "Anthropic");
    assert_eq!(catalog.default["model"], "glm-5.4");
    assert_eq!(
        catalog.profile_for(&current).unwrap().adapter(),
        "openai.responses"
    );
    assert!(catalog
        .profile_for(&route("opencode-go", "glm-5.3"))
        .is_none());
    assert!(catalog
        .profile_for(&route("opencode-go", "gemini-4-argon"))
        .is_none());
    cfg["action_surface"]["support_matrix"][0]["provider"] = json!([123]);
    assert!(ModelCatalog::from_settings(&cfg).is_err());
}

#[test]
fn custom_routes_keep_their_qualification_and_explicit_defaults() {
    let mut cfg = json!({"mode":"cloud","cloud":{"provider":"custom-example","model":"test","custom-example_model":"",
        "custom_endpoints":[{"id":"custom-example","base_url":"http://[::1]:4519","model":"test","models":["test","extra"],"context_length":20000},
        {"id":"custom-mixed","base_url":BASE,"api_style":"gemini","wire_transport":"responses","model":"conflict"}]
    },"action_surface":{"support_matrix":[{"profile":"trusted-local.v1","status":"developer"}]}});
    let catalog = ModelCatalog::from_settings(&cfg).unwrap();
    assert_eq!(catalog.len(), 2);
    assert_eq!(catalog.default, route("custom-example", "test"));
    assert_eq!(
        catalog.resolve(&catalog.default).unwrap().limit,
        Some(20000)
    );
    cfg["cloud"]["custom-example_model"] = json!("unknown");
    assert_eq!(
        ModelCatalog::from_settings(&cfg).unwrap().default,
        Value::Null
    );
    cfg["cloud"]["custom_endpoints"][1]["id"] = json!("custom-example");
    assert!(ModelCatalog::from_settings(&cfg).is_err());
}

#[test]
fn effort_switch_and_provider_managed_models_are_distinct_and_validated_per_model() {
    let cfg = settings(
        "opencode-go",
        "kimi-k3.1-pro",
        json!([
            "kimi-k3.1-pro",
            "longcat-2.5",
            "minimax-m2.7",
            "qwen4-max",
            "gpt-6-luna",
            "gemini-4-argon",
            "unknown"
        ]),
    );
    let catalog = ModelCatalog::from_settings(&cfg).unwrap();
    let models = &catalog.providers[0]["models"];
    assert_eq!(
        models[0]["reasoning_efforts"],
        json!(["low", "high", "max"])
    );
    assert_eq!(models[0]["default_reasoning_effort"], "max");
    assert_eq!(models[1]["reasoning_toggle"], true);
    assert_eq!(models[2]["reasoning_supported"], true);
    assert!(models[2].get("reasoning_toggle").is_none());
    assert_eq!(models[2]["reasoning_efforts"], json!([]));
    assert!(models[6].get("reasoning_supported").is_none());
    for (model, effort, key, expected) in [
        ("kimi-k3.1-pro", "", "/reasoning_effort", "max"),
        ("kimi-k3.1-pro", " HIGH ", "/reasoning_effort", "high"),
        ("qwen4-max", "off", "/thinking/type", "disabled"),
        ("gpt-6-luna", "xhigh", "/reasoning/effort", "xhigh"),
        (
            "gemini-4-argon",
            "medium",
            "/generationConfig/thinkingConfig/thinkingLevel",
            "medium",
        ),
    ] {
        let mut raw = route("opencode-go", model);
        raw["reasoning_effort"] = json!(effort);
        raw["bogus"] = json!(SENTINEL);
        let result = catalog.normalized_route(&raw).unwrap();
        assert!(result.get("bogus").is_none());
        assert_eq!(prepare(&catalog, &result).pointer(key).unwrap(), expected);
    }
    for value in [false, true] {
        let mut raw = route("opencode-go", "longcat-2.5");
        raw["reasoning_enabled"] = json!(value);
        let route = catalog.normalized_route(&raw).unwrap();
        assert_eq!(route["reasoning_enabled"], value);
        assert_eq!(
            prepare(&catalog, &route)["thinking"]["type"],
            if value { "enabled" } else { "disabled" }
        );
    }
    for (model, key, value) in [
        ("longcat-2.5", "reasoning_effort", json!("max")),
        ("longcat-2.5", "reasoning_enabled", json!("true")),
        ("longcat-2.5", "reasoning_enabled", Value::Null),
        ("longcat-2.5", "reasoning_enabled", json!(0)),
        ("minimax-m2.7", "reasoning_enabled", json!(true)),
        ("kimi-k3.1-pro", "reasoning_enabled", json!(true)),
        ("kimi-k3.1-pro", "reasoning_effort", json!("medium")),
        ("kimi-k3.1-pro", "reasoning_effort", json!(false)),
        ("unknown", "reasoning_effort", json!("high")),
    ] {
        let mut raw = route("opencode-go", model);
        raw[key] = value;
        assert!(catalog.normalized_route(&raw).is_none(), "{raw}");
    }
}

#[test]
fn advertised_openrouter_levels_distinguish_null_omitted_and_mandatory() {
    let cfg = settings(
        "openrouter",
        "cold",
        json!([
            "cold",
            {"id":"optional","reasoning":{"supported_efforts":null,"mandatory":false,"default_effort":"high"}},
            {"id":"fixed","reasoning":{"supported_efforts":["max","none","low","nonsense","low"],"mandatory":true}},
            {"id":"switch","reasoning":{"mandatory":false,"default_enabled":true}},
            {"id":"off","reasoning":{"mandatory":false,"default_enabled":false,"supported_efforts":["high","low"]}},
            {"id":"plain","supported_parameters":["temperature"]}
        ]),
    );
    let catalog = ModelCatalog::from_settings(&cfg).unwrap();
    let models = &catalog.providers[0]["models"];
    assert_eq!(models[0]["reasoning_efforts"], json!([]));
    assert!(models[0].get("reasoning_toggle").is_none());
    let mut raw = route("openrouter", "cold");
    raw["reasoning_effort"] = json!("low");
    assert!(catalog.normalized_route(&raw).is_none());
    assert_eq!(
        prepare(&catalog, &raw)["reasoning"],
        json!({"effort":"low"})
    );
    assert_eq!(
        models[1]["reasoning_efforts"],
        json!(["none", "minimal", "low", "medium", "high", "xhigh", "max"])
    );
    assert_eq!(
        prepare(&catalog, &route("openrouter", "optional"))["reasoning"],
        json!({"effort":"high"})
    );
    assert_eq!(models[2]["reasoning_efforts"], json!(["low", "max"]));
    assert_eq!(models[2]["reasoning_mandatory"], true);
    assert_eq!(models[3]["reasoning_toggle"], true);
    assert_eq!(models[3]["reasoning_default_enabled"], true);
    assert_eq!(
        models[4]["reasoning_efforts"],
        json!(["off", "low", "high"])
    );
    assert_eq!(
        prepare(&catalog, &route("openrouter", "off"))["reasoning"],
        json!({"enabled":false})
    );
    assert_eq!(models[5]["reasoning_supported"], false);
    for model in ["fixed", "optional", "plain"] {
        let mut invalid = route("openrouter", model);
        invalid["reasoning_enabled"] = json!(false);
        assert!(catalog.normalized_route(&invalid).is_none());
        assert!(catalog.profile_for(&invalid).is_none());
    }
    let mut invalid = route("openrouter", "fixed");
    invalid["reasoning_effort"] = json!("none");
    assert!(catalog.normalized_route(&invalid).is_none());
}

#[test]
fn context_overrides_precede_advertised_limits_and_unknown_models_remain_unknown() {
    let mut cfg = settings(
        "zai",
        "glm-5.4",
        json!([{"id":"glm-5.4","inputTokenLimit":45000},{"id":"other","context_length":0},"glm-5.2"]),
    );
    let selected = route("zai", "glm-5.4");
    let base = ModelCatalog::from_settings(&cfg).unwrap();
    assert_eq!(base.resolve(&selected).unwrap().limit, Some(45000));
    assert_eq!(base.resolve(&route("zai", "other")).unwrap().limit, None);
    assert_eq!(
        base.resolve(&route("zai", "glm-5.2")).unwrap().limit,
        Some(131072)
    );
    cfg["cloud"]["context_windows"] = json!({"zai/glm-5.4":"67123"});
    assert_eq!(
        ModelCatalog::from_settings(&cfg)
            .unwrap()
            .resolve(&selected)
            .unwrap()
            .limit,
        Some(67123)
    );
    cfg["cloud"]["provider_options"]["zai"]["context_windows"] = json!({"glm-5.4":77777});
    assert_eq!(
        ModelCatalog::from_settings(&cfg)
            .unwrap()
            .resolve(&selected)
            .unwrap()
            .limit,
        Some(77777)
    );
}
