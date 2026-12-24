use serde_json::{json, Value};
use variant1_host::models::{ChatProfile, RequestKind, RequestPolicy};

fn sample() -> Value {
    json!({"role":"user","content":"Hi!"})
}

#[test]
fn interactive_reserve_and_input_limits_follow_python_for_each_context() {
    let policy = RequestPolicy::from_settings(&json!({"sampling":{"max_tokens":8}}));
    for (window, output, input) in [
        (32_768, 16_000, 16_512),
        (8_192, 4_096, 3_840),
        (2_048, 1_024, 768),
        (4_095, 2_047, 1_792),
        (65_536, 16_000, 49_280),
    ] {
        for local in [true, false] {
            let send = |exact| {
                policy.preflight(
                    RequestKind::Chat,
                    local,
                    Some(window),
                    &[sample()],
                    Some(exact),
                )
            };
            let admitted = send(input).unwrap();
            assert_eq!(admitted.context_limit, window);
            assert_eq!(admitted.prompt_limit, input);
            assert_eq!(admitted.output_reserve, output);
            assert_eq!(admitted.options.max_tokens, output);
            assert!(admitted.exact && admitted.options.ipython && !admitted.fallback_context);
            let rejected = send(input + 1).unwrap_err();
            assert_eq!(rejected.prompt_tokens, input + 1);
            assert_eq!(rejected.prompt_limit, input);
            assert!(rejected.exact && !rejected.fallback_context);
            assert!(!rejected.to_string().contains("Hi!"));
            assert!(!rejected.to_string().contains("approximately"));
        }
    }
}

#[test]
fn internal_fallback_windows_are_distinct_from_configured_limits() {
    let policy = RequestPolicy::from_settings(&Value::Null);
    for (local, context, reserve) in [(false, 32_768, 16_000), (true, 8_192, 4_096)] {
        for unknown in [None, Some(0)] {
            let request = policy
                .preflight(RequestKind::Chat, local, unknown, &[sample()], None)
                .unwrap();
            assert!(request.fallback_context && !request.exact);
            assert_eq!(request.context_limit, context);
            assert_eq!(request.options.max_tokens, reserve);
            let denied = policy
                .preflight(
                    RequestKind::Chat,
                    local,
                    unknown,
                    &[sample()],
                    Some(u64::MAX),
                )
                .unwrap_err();
            assert!(denied.fallback_context && denied.exact);
            assert!(denied.to_string().contains("internal request budget"));
        }
    }
    let tiny = policy
        .preflight(RequestKind::Chat, false, Some(1), &[sample()], None)
        .unwrap_err();
    assert_eq!(tiny.prompt_limit, 0);
    assert!(!tiny.fallback_context);
}

#[test]
fn estimate_counts_unicode_tool_schema_arguments_images_and_retained_results_each_round() {
    let policy = RequestPolicy::from_settings(&Value::Null);
    let mut history = vec![
        json!({"role":"system","content":"You are Blue."}),
        json!({"role":"user","content":[{"type":"text","text":"こんにちは 🌊"},
              {"type":"image_url","image_url":{"url":"synthetic"}}]}),
        json!({"role":"assistant","content":"","tool_calls":[{"id":"tool","function":{
            "name":"ipython","arguments":r#"{"category":"build","code":"print('π🔎')"}"#}}]}),
        json!({"role":"tool","tool_call_id":"tool","content":"Observed ✓","attachments":[
            {"type":"text","text":"report β"},{"type":"image","data":"synthetic"}]}),
    ];
    let run =
        |rows: &[Value], exact| policy.preflight(RequestKind::Chat, true, Some(8192), rows, exact);
    let over = run(&history, None).unwrap_err();
    // Python approx_tokens and _approx_provider_prompt on the assembled tool result.
    assert_eq!(over.prompt_tokens, 29 + 457 + 4 * 8 + 64 + 2 * 2_048);
    assert_eq!(over.prompt_limit, 3_840);
    assert!(!over.exact && over.to_string().contains("approximately"));
    assert!(!format!("{over:?}").contains("report"));
    assert!(run(&history, Some(3_840)).unwrap().exact);
    history[1]["content"][1]["image_url"]["url"] = "A".repeat(150_000).into();
    assert_eq!(run(&history, None).unwrap_err(), over);
    history[3]["attachments"].as_array_mut().unwrap().pop();
    assert_eq!(
        run(&history, None).unwrap().prompt_tokens,
        over.prompt_tokens - 2_048
    );
    history[3]["content"] = "x".repeat(10_000).into();
    assert!(run(&history, None).is_err());
}

#[test]
fn worker_gateway_and_plain_requests_have_distinct_budgets_and_tool_permissions() {
    let config = json!({"sampling":{"max_tokens":"375", "temperature":0.33,
        "top_p":"0.81","reasoning_max_tokens":"777"}});
    let policy = RequestPolicy::from_settings(&config);
    for (kind, output, tools) in [
        (RequestKind::Chat, 16_000, true),
        (RequestKind::PlainChat, 1_536, true),
        (RequestKind::Worker, 1_024, true),
        (RequestKind::Gateway, 375, false),
    ] {
        let request = policy
            .preflight(kind, false, Some(65_536), &[sample()], None)
            .unwrap();
        assert_eq!(request.prompt_tokens, 73 + if tools { 457 } else { 0 });
        let options = request.options;
        assert_eq!(options.max_tokens, output);
        assert_eq!(options.ipython, tools);
        assert_eq!(options.temperature, 0.33);
        assert_eq!(options.top_p, 0.81);
        assert_eq!(options.reasoning_budget, Some(777));
        let nvidia = ChatProfile::builtin_loopback("nvidia", "demo", "http://127.0.0.1:5432/v1")
            .unwrap()
            .with_api_key("fixture")
            .unwrap();
        let payload = nvidia.prepare(&[sample()], &options).unwrap().payload;
        assert_eq!(payload["max_tokens"], output);
        assert_eq!(payload["reasoning_budget"], 777);
        assert_eq!(payload.get("tools").is_some(), tools);
        assert_eq!(payload["temperature"], 0.33);
        assert_eq!(payload["top_p"], 0.81);
    }
    let local = policy
        .preflight(RequestKind::Chat, true, Some(32_768), &[sample()], None)
        .unwrap();
    assert_eq!(local.options.reasoning_budget, None);
    let profile = ChatProfile::local("http://127.0.0.1:5483", "", Some(350)).unwrap();
    let payload = profile
        .prepare(&[sample()], &local.options)
        .unwrap()
        .payload;
    assert_eq!(payload["reasoning_budget"], 350);
    assert_eq!(payload["max_tokens"], 16_000);
}

#[test]
fn provider_adapters_use_the_admitted_cap_and_their_own_sampling_rules() {
    let settings = json!({"sampling":{"max_tokens":0,"temperature":"NaN","top_p":true,
        "reasoning_max_tokens":-1}});
    let policy = RequestPolicy::from_settings(&settings);
    let request = policy
        .preflight(RequestKind::Chat, false, Some(8_192), &[sample()], None)
        .unwrap();
    for (provider, model, key) in [
        ("openai", "gpt-5", "/max_completion_tokens"),
        ("opencode-go", "gpt-5", "/max_output_tokens"),
        ("anthropic", "claude-sonnet-4-6", "/max_tokens"),
        (
            "gemini",
            "gemini-3-flash-preview",
            "/generationConfig/maxOutputTokens",
        ),
    ] {
        let profile = ChatProfile::builtin_loopback(provider, model, "http://127.0.0.1:5555")
            .unwrap()
            .with_api_key("fixture")
            .unwrap();
        let payload = profile
            .prepare(&[sample()], &request.options)
            .unwrap()
            .payload;
        assert_eq!(payload.pointer(key).unwrap(), 4_096);
        if model == "gpt-5" {
            assert!(payload.get("temperature").is_none());
            assert!(payload.get("top_p").is_none());
        }
    }
    let gateway = policy
        .preflight(RequestKind::Gateway, false, None, &[sample()], None)
        .unwrap();
    assert_eq!(gateway.options.max_tokens, 512);
    assert_eq!(gateway.options.temperature, 0.7);
    assert_eq!(gateway.options.top_p, 0.95);
    assert_eq!(gateway.options.reasoning_budget, Some(1));
}

#[test]
fn worker_and_summary_reserves_bound_each_wire_adapter() {
    for (kind, default) in [(RequestKind::Worker, 1024), (RequestKind::Compaction, 1900)] {
        for (window, limit) in [(65536, default), (2048, 1024), (1536, 768)] {
            let plan = RequestPolicy::from_settings(&Value::Null)
                .preflight(kind, false, Some(window), &[sample()], Some(32))
                .unwrap();
            assert_eq!(plan.options.ipython, kind == RequestKind::Worker);
            assert_eq!(plan.output_reserve, limit);
            for (provider, model, key) in [
                ("openai", "gpt-5", "/max_completion_tokens"),
                ("opencode-go", "gpt-5", "/max_output_tokens"),
                ("anthropic", "claude-sonnet-4-6", "/max_tokens"),
                (
                    "gemini",
                    "gemini-3-flash-preview",
                    "/generationConfig/maxOutputTokens",
                ),
                ("nvidia", "demo", "/max_tokens"),
            ] {
                let profile =
                    ChatProfile::builtin_loopback(provider, model, "http://127.0.0.1:5555")
                        .unwrap()
                        .with_api_key("fixture")
                        .unwrap();
                let payload = profile.prepare(&[sample()], &plan.options).unwrap().payload;
                assert_eq!(payload.pointer(key).unwrap(), limit);
                assert_eq!(payload.get("tools").is_some(), kind == RequestKind::Worker);
            }
        }
    }
}

#[test]
fn explicit_zero_reaches_off_or_minimum_without_changing_negative_or_default_budgets() {
    for (raw, expected) in [
        (json!(0), 0),
        (json!("0"), 0),
        (json!(-7), 1),
        (json!(250), 250),
        (Value::Null, 1024),
    ] {
        let settings = if raw.is_null() {
            json!({})
        } else {
            json!({"sampling":{"reasoning_max_tokens":raw}})
        };
        let admitted = RequestPolicy::from_settings(&settings)
            .preflight(RequestKind::Worker, false, None, &[sample()], None)
            .unwrap();
        let wire = |provider, model| {
            ChatProfile::builtin_loopback(provider, model, "http://127.0.0.1:5555")
                .unwrap()
                .with_api_key("fixture")
                .unwrap()
                .prepare(&[sample()], &admitted.options)
                .unwrap()
                .payload
        };
        let nvidia = wire("nvidia", "demo");
        assert_eq!(nvidia["reasoning_budget"], expected);
        assert_eq!(
            nvidia["chat_template_kwargs"]["enable_thinking"],
            expected != 0
        );
        if expected == 0 {
            assert_eq!(
                wire("anthropic", "claude-sonnet-4-6")["thinking"]["type"],
                "disabled"
            );
            assert_eq!(
                wire("gemini", "gemini-2.5-pro")["generationConfig"]["thinkingConfig"]
                    ["thinkingBudget"],
                128
            );
            assert_eq!(
                wire("gemini", "gemini-2.5-flash")["generationConfig"]["thinkingConfig"]
                    ["thinkingBudget"],
                0
            );
        }
    }
}

#[test]
fn anthropic_caches_only_the_stable_schema_on_native_tool_requests() {
    let profile =
        ChatProfile::builtin_loopback("anthropic", "claude-sonnet-4-6", "http://127.0.0.1:5555")
            .unwrap()
            .with_api_key("fixture")
            .unwrap();
    let generic = ChatProfile::anthropic("http://127.0.0.1:5555", "other").unwrap();
    let prepare = |target: &ChatProfile, kind, content: &str| {
        let messages = [
            json!({"role":"system","content":"private context"}),
            json!({"role":"user","content":content}),
        ];
        let plan = RequestPolicy::from_settings(&Value::Null)
            .preflight(kind, false, None, &messages, None)
            .unwrap();
        target.prepare(&messages, &plan.options).unwrap().payload
    };
    let first = prepare(&profile, RequestKind::Chat, "alpha");
    let next = prepare(&profile, RequestKind::Worker, "beta");
    assert_eq!(first["tools"], next["tools"]);
    assert_eq!(
        first["tools"][0]["cache_control"],
        json!({"type":"ephemeral"})
    );
    assert_eq!(first.to_string().matches("cache_control").count(), 1);
    assert!(!first["tools"].to_string().contains("private context"));
    assert!(!prepare(&profile, RequestKind::Compaction, "alpha")
        .to_string()
        .contains("cache_control"));
    assert!(!prepare(&generic, RequestKind::Chat, "alpha")
        .to_string()
        .contains("cache_control"));
}
