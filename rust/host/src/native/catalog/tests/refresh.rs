use super::*;
use variant1_host::models::RequestKind;

fn local(provider: &str, model: &str, base: &str) -> Value {
    json!({"mode":"local","cloud":{
        "provider":provider,format!("{provider}_model"):model,
        "provider_options":{(provider):{"base_url":base}},
        "credential_pools":{}
    }})
}

fn grant(fixture: &Protected, base: &str, token: &str) -> Value {
    json!([{"id":"demo","secret":fixture.store.seal(token).unwrap().encoded(),"base_url":base}])
}

#[test]
fn authenticated_native_keys_obey_profile_patterns_and_explicit_denials() -> Result<()> {
    let fixture = Protected::new();
    let base = "http://127.0.0.1:5754";
    for (provider, model, adapter) in [
        ("anthropic", "claude-sonnet-4-6", "anthropic.messages"),
        (
            "gemini",
            "gemini-3-flash-preview",
            "gemini.generate_content",
        ),
    ] {
        let mut settings = local(provider, model, base);
        let catalog = fixture.open(&settings);
        assert!(catalog.new_chat_route().is_null());
        catalog.update_cloud(|settings| {
            settings["cloud"]["credential_pools"][provider] = grant(&fixture, base, FIRST);
            Ok(())
        })?;
        let (choice, source) = catalog.snapshot().new_chat();
        assert_eq!(source, "fallback");
        assert_eq!(choice["provider"], provider);
        assert_eq!(choice["model"], model);
        assert!(catalog.default_route().is_null());
        assert!(catalog.profile_for(&choice).unwrap().needs_credential());
        assert_eq!(catalog.profile_for(&choice).unwrap().adapter(), adapter);
        assert_eq!(catalog.inspect_cloud(|s| Ok(s["mode"].clone()))?, "local");
        settings = fixture.profile.get();
        assert_eq!(fixture.open(&settings).new_chat_route(), choice);
        let mut wrong = settings.clone();
        wrong["cloud"][format!("{provider}_model")] = json!("unrelated-model");
        assert!(fixture.open(&wrong).new_chat_route().is_null());
        let mut stale = settings.clone();
        stale["cloud"]["credential_pools"][provider][0]["expires_at"] = json!(12);
        assert!(fixture.open(&stale).new_chat_route().is_null());
        let mut mismatched = settings.clone();
        mismatched["cloud"]["provider_options"][provider]["base_url"] =
            json!("http://127.0.0.1:6654");
        assert!(fixture.open(&mismatched).new_chat_route().is_null());
        settings["action_surface"]["support_matrix"] = json!([
            {"profile":"trusted-local.v1","status":"developer"},
            {"profile":"trusted-local.v1","provider":provider,"adapter":adapter,"model":model,"status":"revoked"}
        ]);
        assert!(fixture.open(&settings).new_chat_route().is_null());
    }
    let mut openai = local("openai", "gpt-5", base);
    openai["cloud"]["credential_pools"]["openai"] = grant(&fixture, base, FIRST);
    assert!(fixture.open(&openai).new_chat_route().is_null());
    Ok(())
}

#[tokio::test]
async fn atomic_refresh_retires_unused_authorizations_and_keeps_the_chat_pinned() -> Result<()> {
    let fixture = Protected::new();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let provider = "anthropic";
    let model = "claude-sonnet-4-6";
    let mut settings = local(provider, model, &base);
    settings["cloud"]["credential_pools"][provider] = grant(&fixture, &base, FIRST);
    let catalog = fixture.open(&settings);
    let store = fixture.profile.sessions();
    let legacy = store.create("", "preexisting")?;
    assert!(store.model_route(&legacy.session_id)?.is_none());
    let route = catalog.new_chat_route();
    let session = store.create_with_default("", "pinned", &route)?;
    let old = catalog.snapshot();
    let sender = catalog.client()?;
    let original = old.request_profile(&route, "chat-a").await?;
    let prepared = prepare(&original)?;
    assert_eq!(prepared.headers["x-api-key"], FIRST);
    catalog.update_cloud(|doc| {
        doc["cloud"]["credential_pools"][provider] = grant(&fixture, &base, SECOND);
        Ok(())
    })?;
    assert!(old.request_profile(&route, "chat-a").await.is_err());
    assert_eq!(
        call(&sender, prepared).await.unwrap_err(),
        ResponseError::Configuration
    );
    let current = catalog.request_profile(&route, "chat-a").await?;
    let pending = prepare(&current)?;
    assert_eq!(pending.headers["x-api-key"], SECOND);
    let snapshot = catalog.snapshot();
    let next_sender = catalog.client()?;
    catalog.update_cloud(|doc| {
        doc["cloud"]["credential_pools"][provider][0]["enabled"] = json!(false);
        Ok(())
    })?;
    assert!(catalog.new_chat_route().is_null());
    assert!(catalog.request_profile(&route, "chat-b").await.is_err());
    assert!(snapshot.request_profile(&route, "chat-a").await.is_err());
    assert!(prepare(&current).is_err());
    assert_eq!(
        call(&next_sender, pending).await.unwrap_err(),
        ResponseError::Configuration
    );
    assert!(timeout(Duration::from_millis(50), listener.accept())
        .await
        .is_err());
    assert!(store.model_route(&legacy.session_id)?.is_none());
    assert_eq!(store.model_route(&session.session_id)?, Some(route));
    assert_eq!(
        store.create_with_default("", "pinned", &catalog.new_chat_route())?,
        session
    );
    assert!(fixture
        .open(&fixture.profile.get())
        .new_chat_route()
        .is_null());
    Ok(())
}

#[test]
fn external_credential_or_destination_drift_refuses_edits_while_service_updates_survive(
) -> Result<()> {
    let fixture = Protected::new();
    let settings = fixture.bound("http://127.0.0.1:5654");
    let catalog = fixture.open(&settings);
    let previous = catalog.default_route();
    let mut service = settings.clone();
    service["cloud"]["credential_pools"]["service-stt-openai"] =
        grant(&fixture, "http://127.0.0.1:5811", SECOND);
    service["cloud"]["credential_revisions"]["service-stt-openai"] = json!(12);
    service["voice"]["speed"] = json!(1.25);
    fixture.profile.put(&service);
    catalog.update_cloud(|doc| {
        doc["cloud"]["credential_revisions"][PROVIDER] = json!(2);
        Ok(())
    })?;
    let applied = fixture.profile.get();
    assert_eq!(applied["voice"]["speed"], 1.25);
    assert_eq!(
        applied["cloud"]["credential_revisions"]["service-stt-openai"],
        12
    );
    assert_eq!(catalog.default_route(), previous);
    assert!(catalog
        .update_cloud(|doc| {
            doc["cloud"]["credential_pools"][PROVIDER] = json!("broken");
            Ok(())
        })
        .is_err());
    assert_eq!(applied, fixture.profile.get());
    assert_eq!(catalog.default_route(), previous);
    for section in [
        "credential_revisions",
        "credential_pools",
        "keys",
        "provider_options",
        "oauth",
    ] {
        let mut drift = applied.clone();
        drift["cloud"][section][PROVIDER] = json!({"external":true});
        fixture.profile.put(&drift);
        assert!(catalog
            .update_cloud::<()>(|_| panic!("must reject stale provider bindings"))
            .is_err());
        assert!(catalog
            .inspect_cloud::<()>(|_| panic!("must reject stale provider bindings"))
            .is_err());
        assert_eq!(fixture.profile.get(), drift);
        assert_eq!(catalog.default_route(), previous);
    }
    for key in ["provider", "model", "opencode-go_model", "fallback_chain"] {
        let mut drift = applied.clone();
        drift["cloud"][key] = json!("external");
        fixture.profile.put(&drift);
        assert!(catalog
            .update_cloud::<()>(|_| panic!("must reject an externally changed model"))
            .is_err());
        assert_eq!(fixture.profile.get(), drift);
    }
    fixture.profile.put(&applied);
    catalog.save_default(&choose(PROVIDER, MODEL)).unwrap();
    catalog.update_cloud(|doc| {
        doc["cloud"]["credential_revisions"][PROVIDER] = json!(3);
        Ok(())
    })?;
    assert_eq!(catalog.default_route(), previous);
    Ok(())
}

#[test]
fn new_chat_priority_uses_exact_qualified_choices_without_changing_the_configured_mode(
) -> Result<()> {
    let fixture = Protected::new();
    let base = "http://127.0.0.1:5754";
    let mut settings = local("gemini", "gemini-3-flash-preview", base);
    let cloud = &mut settings["cloud"];
    cloud["anthropic_model"] = json!("claude-sonnet-4-6");
    cloud["provider_options"]["anthropic"] = json!({"base_url":base});
    for provider in ["gemini", "anthropic"] {
        cloud["credential_pools"][provider] = grant(&fixture, base, FIRST);
    }
    cloud["fallback_chain"] = json!(["anthropic", "gemini"]);
    assert_eq!(
        fixture.open(&settings).new_chat_route()["provider"],
        "gemini"
    );
    for selected in [
        "xai",
        "google-antigravity-native",
        "google-antigravity",
        "chatgpt",
        " OpenAI-Codex ",
        "minimax-oauth",
        "minimax-oauth-cn",
        "opencode-go-workspace",
    ] {
        let mut denied = settings.clone();
        denied["cloud"]["provider"] = selected.into();
        denied["cloud"]["xai_credential_policy"] = "try_both".into();
        assert!(fixture.open(&denied).new_chat_route().is_null());
    }
    settings["cloud"]["provider"] = json!("missing");
    assert_eq!(
        fixture.open(&settings).new_chat_route()["provider"],
        "anthropic"
    );
    settings["cloud"]["fallback_chain"] = json!(["missing", "gemini", "anthropic"]);
    let catalog = fixture.open(&settings);
    assert_eq!(catalog.new_chat_route()["provider"], "gemini");
    assert_eq!(settings, fixture.profile.get());
    let route = catalog.new_chat_route();
    let history = [json!({"role":"user","content":"hello"})];
    let budget = catalog
        .snapshot()
        .preflight(RequestKind::Chat, &route, &history, None)?;
    assert_eq!(budget.output_reserve, 16_000);
    assert_eq!(budget.context_limit, 1_048_576);
    assert!(!budget.fallback_context);
    settings["mode"] = json!("cloud");
    assert!(fixture.open(&settings).new_chat_route().is_null());
    Ok(())
}

#[tokio::test]
async fn a_cleared_custom_key_cannot_become_an_unauthenticated_loopback_route() -> Result<()> {
    let fixture = Protected::new();
    let mut settings = json!({
        "mode":"cloud","cloud":{"provider":"custom-a","model":"fixture","custom_endpoints":[
            {"id":"custom-a","model":"fixture","base_url":"http://127.0.0.1:5783/v1"}
        ]},
        "action_surface":{"support_matrix":[{"profile":"trusted-local.v1","status":"developer"}]}
    });
    let catalog = fixture.open(&settings);
    let old = catalog.snapshot();
    let route = old.default_route();
    assert_eq!(route["model"], "fixture");
    assert!(old.request_profile(&route, "demo").await.is_ok());
    catalog.update_cloud(|settings| {
        settings["cloud"]["credential_pools"]["custom-a"] =
            grant(&fixture, "http://127.0.0.1:5783/v1", FIRST);
        Ok(())
    })?;
    assert!(old.request_profile(&route, "demo").await.is_err());
    let current = catalog.request_profile(&route, "demo").await?;
    assert_eq!(
        prepare(&current)?.headers["authorization"],
        format!("Bearer {FIRST}")
    );
    settings["mode"] = json!("local");
    assert!(fixture.open(&settings).new_chat_route().is_null());
    settings["mode"] = json!("cloud");
    settings["cloud"]["credential_pools"]["custom-a"] = json!([]);
    assert!(fixture.open(&settings).default_route().is_null());
    assert!(fixture.profile.open().default_route().is_null());
    Ok(())
}

#[test]
fn go_listing_hint_is_bound_to_a_ready_pool_and_the_live_catalog() -> Result<()> {
    let fixture = Protected::new();
    let base = "https://opencode.ai/inference/go";
    let mut settings = json!({"mode":"local","cloud":{"credential_pools":{}}});
    assert!(!fixture.open(&settings).snapshot().go_listing_needed());
    settings["cloud"]["credential_pools"][PROVIDER] = grant(&fixture, base, FIRST);
    let catalog = fixture.open(&settings);
    assert!(catalog.snapshot().go_listing_needed());
    let probe = catalog.begin_probe(PROVIDER)?;
    catalog.finish_probe(
        probe,
        vec![json!({"id":MODEL})],
        &json!({"state":"ready"}),
        || true,
        None,
    )?;
    let active = catalog.snapshot();
    assert!(active.provider_profile(PROVIDER).is_some());
    assert!(!active.go_listing_needed());
    // Listing is local to a process. A fresh host can offer to list again,
    // but this hint neither selects a model nor authorizes another check.
    let next = fixture.open(&settings);
    assert!(next.snapshot().go_listing_needed());
    assert!(next.new_chat_route().is_null());
    for override_row in [
        json!({"base_url":"https://opencode.ai/zen/go/v1"}),
        json!({"enabled":false}),
        json!({"status":"invalid"}),
    ] {
        let mut invalid = settings.clone();
        invalid["cloud"]["credential_pools"][PROVIDER][0]
            .as_object_mut()
            .unwrap()
            .extend(override_row.as_object().unwrap().clone());
        assert!(!fixture.open(&invalid).snapshot().go_listing_needed());
    }
    Ok(())
}
