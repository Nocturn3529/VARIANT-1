use super::*;
use crate::credentials::subscription::{WORKSPACE, WORKSPACE_BASE};

const MODELS: [(&str, &str); 4] = [
    ("kimi-k3.1-pro", "openai/v1/chat/completions"),
    ("gpt-5.6-luna", "openai/v1/responses"),
    ("claude-haiku-5-5", "anthropic/v1/messages"),
    (
        "gemini-pro",
        "google/v1beta/models/gemini-pro:streamGenerateContent?alt=sse",
    ),
];

fn setup() -> Fixture {
    let mut f = Fixture::new(WORKSPACE);
    let rows: Vec<_> = MODELS
        .iter()
        .map(|(id, _)| json!({"id":id,"context_length":32000}))
        .collect();
    let cloud = &mut f.config["cloud"];
    cloud["provider_options"][WORKSPACE]["models"] = json!([
        MODELS[0].0,
        MODELS[1].0,
        MODELS[2].0,
        MODELS[3].0,
        "not-on-account"
    ]);
    let account = &mut cloud["oauth"][WORKSPACE];
    account["client_id"] = "opencode-console-cli".into();
    account["auth_flow"] = "device_code".into();
    account["subject"] = "a1".repeat(32).into();
    account["org_id"] = "org-test".into();
    account["workspace_models"] = rows.into();
    account["workspace_models"][0]["reasoning"] =
        json!({"supported":true,"effort":["low","high"],"default":{"type":"effort","value":"low"}});
    account["workspace_models"][1]["reasoning"] = json!({"supported":false});
    f.config["action_surface"]["support_matrix"] =
        json!([{"profile":"trusted-local.v1","provider":"opencode-go","status":"developer"}]);
    f
}

#[test]
fn workspace_grant_routes_each_checked_family_with_one_session_and_no_shared_key() {
    let f = setup();
    let access = f.access();
    let catalog = access.catalog(&f.config).unwrap();
    assert_eq!(catalog.len(), 4);
    assert!(catalog.default.is_null());
    assert!(!ModelAccess::permits_shared_key(
        &f.config["cloud"],
        WORKSPACE
    ));
    assert!(ChatProfile::builtin(WORKSPACE, MODELS[0].0).is_err());
    assert!(ChatProfile::subscription_default(WORKSPACE).is_none());
    assert!(ModelAccess::builtin_discovery(&f.config, Some(&f.selector), WORKSPACE).is_err());
    let mut session = None;
    let history = [json!({"role":"user","content":"fixture"})];
    for (model, method) in MODELS {
        let route = route(WORKSPACE, model);
        let pending = catalog.profile_for(&route).unwrap();
        if model == MODELS[0].0 {
            assert_eq!(pending.reasoning_efforts(), ["low", "high"]);
            assert_eq!(pending.default_reasoning_effort(), Some("low"));
        }
        if model == MODELS[1].0 {
            assert!(!pending.reasoning_supported());
            assert!(pending.reasoning_efforts().is_empty());
        }
        assert!(pending.clone().with_api_key("override").is_err());
        assert!(pending.prepare(&history, &ChatOptions::default()).is_err());
        let mut wrong = pending.clone();
        wrong.url = "https://opencode.ai/zen/go/v1/chat/completions".into();
        assert!(access
            .authenticate(&f.config, &route, wrong, "first")
            .is_err());
        let authorized = access
            .authenticate(&f.config, &route, pending, "first")
            .unwrap();
        let request = authorized
            .prepare(&history, &ChatOptions::default())
            .unwrap();
        assert_eq!(request.url, format!("{WORKSPACE_BASE}/{method}"));
        assert_eq!(
            request.headers["authorization"],
            format!("Bearer {ACCESS}").as_str()
        );
        assert!(request.headers["authorization"].is_sensitive());
        for name in [
            "x-api-key",
            "x-goog-api-key",
            "chatgpt-account-id",
            "x-org-id",
        ] {
            assert!(!request.headers.contains_key(name));
        }
        let cache = request.headers["x-opencode-session"].clone();
        assert_eq!(session.get_or_insert_with(|| cache.clone()), &cache);
        let other = access
            .authenticate(
                &f.config,
                &route,
                catalog.profile_for(&route).unwrap(),
                "second",
            )
            .unwrap();
        assert_ne!(other.headers["x-opencode-session"], cache);
        assert_eq!(request.headers["user-agent"], "VARIANT-1");
    }
}

#[test]
fn denied_missing_and_mixed_models_do_not_return_after_a_workspace_change() {
    let mut f = setup();
    let route = route(WORKSPACE, MODELS[0].0);
    let access = f.access();
    let cached = access
        .catalog(&f.config)
        .unwrap()
        .profile_for(&route)
        .unwrap();
    for (field, value) in [
        ("subject", json!("1b".repeat(32))),
        ("org_id", json!("foreign")),
        ("workspace_models", json!([])),
        ("console_profile", json!("legacy")),
    ] {
        let mut changed = f.config.clone();
        changed["cloud"]["oauth"][WORKSPACE][field] = value;
        assert!(access
            .authenticate(&changed, &route, cached.clone(), "first")
            .is_err());
    }
    f.config["action_surface"]["support_matrix"].as_array_mut().unwrap().push(json!({"profile":"trusted-local.v1","provider":WORKSPACE,"model":MODELS[0].0,"status":"revoked"}));
    assert!(f
        .access()
        .catalog(&f.config)
        .unwrap()
        .profile_for(&route)
        .is_none());
    for group in ["keys", "credential_pools"] {
        let mut g = setup();
        let dormant = g.config["cloud"]["oauth"][WORKSPACE]["access_token"].clone();
        g.config["cloud"][group][WORKSPACE] = if group == "keys" {
            dormant
        } else {
            json!([{"id":"dormant","secret":dormant,"enabled":false}])
        };
        assert!(g.access().catalog(&g.config).unwrap().is_empty());
    }
}
