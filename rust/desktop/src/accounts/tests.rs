use super::*;

fn config(get: &Value) -> Value {
    let mut view = json!({"type":"config","request_id":get["request_id"],"providers":[],
        "credentials_by_provider":{"minimax-oauth":["sensitive"]},"other":"sensitive"});
    for provider in Provider::ALL {
        let id = provider.id();
        view["providers"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":id,"custom":false,
            "auth_methods":["oauth"],"base_url":"sensitive","display_name":"sensitive"}));
        view["credential_revision_by_provider"][id] =
            json!(if provider == Provider::MiniMaxGlobal {
                0
            } else {
                91
            });
        let on = provider == Provider::MiniMaxChina;
        view["oauth_by_provider"][id] = json!({"provider":id,"stored":on,"connected":on,"usable":on,"needs_refresh":false,"access_token":"sensitive"});
        if provider == Provider::Codex {
            view["providers"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap()["api_style"] = json!("openai_codex.responses");
            view["oauth_by_provider"][id]["adapter"] = json!("openai_codex.responses");
            view["oauth_by_provider"][id]["transport"] = json!("responses");
            view["oauth_by_provider"][id]["managed_external"] = json!(false);
            view["oauth_by_provider"][id]["auth_flow"] = json!("");
        }
    }
    view
}

fn ready(now: Instant) -> Accounts {
    let (mut panel, get) = Accounts::open(now);
    assert!(
        panel
            .receive(parse(config(&get), now).unwrap(), now)
            .is_none()
    );
    assert!(matches!(panel.stage, Stage::Ready));
    panel
}

fn event(cmd: &Value, kind: &str) -> Value {
    json!({"type":format!("cloud:oauth:{kind}"),"request_id":cmd["request_id"],"provider":cmd["provider"],
        "verification_url":"https://api.minimax.io/verify?user_code=ABCD-1234","user_code":"ABCD-1234","expires_in":45,"token":"sensitive"})
}

fn begin(now: Instant) -> (Accounts, Value) {
    let mut panel = ready(now);
    panel.review(Provider::MiniMaxGlobal, Action::Connect, now);
    let command = panel.confirm(now).unwrap();
    (panel, command)
}

#[test]
fn requires_explicit_review_and_revision_for_each_request() {
    let now = Instant::now();
    let mut panel = ready(now);
    assert!(panel.confirm(now).is_none());
    panel.review(Provider::MiniMaxGlobal, Action::Disconnect, now);
    assert!(panel.confirm(now).is_none());
    panel.review(Provider::MiniMaxChina, Action::Disconnect, now);
    panel.review(Provider::MiniMaxGlobal, Action::Connect, now);
    let command = panel.confirm(now).unwrap();
    assert_eq!(
        command,
        json!({"type":"cloud:oauth:disconnect","provider":"minimax-oauth-cn",
        "request_id":command["request_id"],"expected_revision":91})
    );
    assert!(panel.confirm(now).is_none());
    assert!(panel.cancel(now).is_none());
    let done = parse(event(&command, "disconnected"), now).unwrap();
    let read = panel.receive(done, now).unwrap();
    assert_eq!(read["type"], "config:get");
    assert_ne!(read["request_id"], command["request_id"]);
    assert!(panel.confirm(now).is_none());
    let (panel, command) = begin(now);
    assert_eq!(
        command,
        json!({"type":"cloud:oauth:start","request_id":command["request_id"],
        "provider":"minimax-oauth","expected_revision":0,"open_browser":false})
    );
    assert!(matches!(
        panel.stage,
        Stage::Waiting {
            verification: None,
            ..
        }
    ));
}

#[test]
fn no_stale_grants_or_unavailable_controls() {
    let now = Instant::now();
    for key in [
        "missing",
        "duplicate",
        "custom",
        "disabled",
        "revision",
        "invalid",
        "wrong provider",
    ] {
        let (mut panel, get) = Accounts::open(now);
        let mut frame = config(&get);
        let row = frame["providers"][0].clone();
        match key {
            "missing" => frame["oauth_by_provider"] = Value::Null,
            "duplicate" => frame["providers"].as_array_mut().unwrap().push(row),
            "custom" => frame["providers"][0]["custom"] = true.into(),
            "disabled" => frame["providers"][0]["auth_methods"] = json!([]),
            "revision" => frame["credential_revision_by_provider"]["minimax-oauth"] = json!("0"),
            "invalid" => frame["oauth_by_provider"]["minimax-oauth"]["stored"] = json!("no"),
            _ => {
                frame["oauth_by_provider"]["minimax-oauth"]["provider"] = json!("minimax-oauth-cn")
            }
        }
        panel.receive(parse(frame, now).unwrap(), now);
        panel.review(Provider::MiniMaxGlobal, Action::Connect, now);
        assert!(panel.confirm(now).is_none(), "{key}");
    }
    let mut panel = ready(now);
    panel.review(Provider::MiniMaxChina, Action::Disconnect, now);
    assert_eq!(
        panel.confirm(now + Duration::from_secs(120)).unwrap()["type"],
        "config:get"
    );
}

#[test]
fn exact_address_and_code_only() {
    let now = Instant::now();
    let (_, cmd) = begin(now);
    let check = |frame: Value| matches!(parse(frame, now).unwrap().body, wire::Body::Challenge(_));
    let pending = event(&cmd, "pending");
    assert!(check(pending.clone()));
    for address in [
        "https://api.minimax.io/",
        "https://api.minimax.io/oauth/v2/device-verify_1.2",
        "https://api.minimax.io/verify?user_code=ABCD-1234",
    ] {
        let mut test = pending.clone();
        test["verification_url"] = json!(address);
        assert!(check(test));
    }
    let mut china = pending.clone();
    china["provider"] = json!("minimax-oauth-cn");
    assert!(!check(china.clone()));
    china["verification_url"] = json!("https://api.minimaxi.com/verify");
    assert!(check(china));
    for address in [
        "http://api.minimax.io/",
        "https://api.minimax.io:443/verify",
        "https://x@api.minimax.io/verify",
        "https://api.minimax.io@example.org/",
        "https://api.minimax.io.other/",
        "https://api.minimax.io",
        "https://api.minimax.io//verify",
        "https://api.minimax.io/v//verify",
        "https://api.minimax.io/v/../verify",
        "https://api.minimax.io/v/./verify",
        "https://api.minimax.io/v/%2e/verify",
        "https://api.minimax.io/v\\verify",
        "https://api.minimax.io/verify#ok",
        "https://api.minimax.io/?user_code=other",
        "https://api.minimax.io/?user_code=ABCD-1234&test",
        "https://api.minimax.io/verify?",
        "https://api.minimax.io/\u{200b}",
        "https://api.minimax.io/verify\n",
    ] {
        let mut test = pending.clone();
        test["verification_url"] = json!(address);
        assert!(!check(test), "{address}");
    }
    for code in ["", "AB.C", "東京", "a/b", "a b", "a\n", &"a".repeat(65)] {
        let mut test = pending.clone();
        test["verification_url"] = json!("https://api.minimax.io/");
        test["user_code"] = json!(code);
        assert!(!check(test));
    }
    for time in [json!(0), json!(-1), json!(86401), json!("90"), Value::Null] {
        let mut test = pending.clone();
        test["expires_in"] = time;
        assert!(!check(test));
    }
}

#[test]
fn cancellation_clears_pending_code_and_has_exact_identity() {
    let now = Instant::now();
    let (mut panel, cmd) = begin(now);
    let frame = event(&cmd, "pending");
    let mut wrong = frame.clone();
    wrong["provider"] = json!("minimax-oauth-cn");
    assert!(panel.receive(parse(wrong, now).unwrap(), now).is_none());
    let mut stale = frame.clone();
    stale["request_id"] = json!(nonce());
    assert!(panel.receive(parse(stale, now).unwrap(), now).is_none());
    assert!(matches!(
        panel.stage,
        Stage::Waiting {
            verification: None,
            ..
        }
    ));
    panel.receive(parse(frame.clone(), now).unwrap(), now);
    assert!(
        matches!(&panel.stage,Stage::Waiting{verification:Some(d),..} if d.code.as_ref().is_some_and(|code| code.as_str()=="ABCD-1234"))
    );
    let cancel = panel.cancel(now).unwrap();
    assert_eq!(
        cancel,
        json!({"type":"cloud:oauth:cancel","provider":cmd["provider"],"request_id":cmd["request_id"]})
    );
    assert!(panel.cancel(now).is_none());
    assert!(panel.receive(parse(frame, now).unwrap(), now).is_none());
    assert!(matches!(panel.stage, Stage::Canceling { .. }));
    let mut cancelled = event(&cmd, "cancelled");
    cancelled["cancelled"] = true.into();
    let read = panel.receive(parse(cancelled, now).unwrap(), now).unwrap();
    assert_eq!(read["type"], "config:get");
    assert!(
        panel
            .receive(parse(event(&cmd, "complete"), now).unwrap(), now)
            .is_none()
    );
    assert!(panel.notice.unwrap().contains("canceled"));
}

#[test]
fn expired_invalid_and_unknown_effects_never_retry() {
    let now = Instant::now();
    let (mut panel, cmd) = begin(now);
    panel.receive(parse(event(&cmd, "pending"), now).unwrap(), now);
    let later = now + Duration::from_secs(42);
    panel.receive(parse(event(&cmd, "pending"), later).unwrap(), later);
    let cancel = panel.tick(now + Duration::from_secs(45)).unwrap();
    assert_eq!(cancel["type"], "cloud:oauth:cancel");
    assert!(panel.tick(now + Duration::from_secs(60)).is_none());
    assert!(matches!(panel.stage, Stage::Uncertain));
    assert!(panel.confirm(now).is_none());
    let (mut panel, cmd) = begin(now);
    let mut frame = event(&cmd, "pending");
    frame["verification_url"] = Value::Null;
    assert_eq!(
        panel.receive(parse(frame, now).unwrap(), now).unwrap()["type"],
        "cloud:oauth:cancel"
    );
    let (mut panel, cmd) = begin(now);
    assert!(panel.failed(&cmd));
    assert!(matches!(panel.stage, Stage::Uncertain));
    assert!(
        panel
            .receive(parse(event(&cmd, "pending"), now).unwrap(), now)
            .is_none()
    );
    assert!(panel.tick(later).is_none());
    assert_eq!(panel.reload(later).unwrap()["type"], "config:get");
}

#[test]
fn no_raw_error_or_retry_after_completion() {
    let now = Instant::now();
    for kind in ["error", "busy", "complete"] {
        let (mut panel, cmd) = begin(now);
        let mut msg = event(&cmd, kind);
        msg["error"] = json!("sensitive");
        let refresh = panel
            .receive(parse(msg.clone(), now).unwrap(), now)
            .unwrap();
        assert_eq!(refresh["type"], "config:get");
        assert!(!panel.notice.unwrap().contains("sensitive"));
        assert!(panel.receive(parse(msg, now).unwrap(), now).is_none());
        assert!(panel.confirm(now).is_none());
    }
}

#[test]
fn codex_prompt_pins_device_url_even_if_the_query_or_domain_looks_valid() {
    let now = Instant::now();
    let mut panel = ready(now);
    panel.review(Provider::Codex, Action::Connect, now);
    let start = panel.confirm(now).unwrap();
    assert_eq!(
        start,
        json!({"type":"cloud:oauth:start","provider":"openai-codex",
        "request_id":start["request_id"],"expected_revision":91,"open_browser":false})
    );
    let mut frame = event(&start, "pending");
    for spoof in [
        "https://auth.openai.com/codex/device?user_code=ABCD-1234",
        "https://auth.openai.com/codex/device#ABCD-1234",
        "https://auth.openai.com:443/codex/device",
        "https://auth.openai.com/codex/device/",
        "https://auth.openai.com/codex/../codex/device",
        "https://api.minimax.io/verify",
        "https://auth.openai.com.example/codex/device",
        "http://auth.openai.com/codex/device",
    ] {
        frame["verification_url"] = json!(spoof);
        assert!(matches!(
            parse(frame.clone(), now).unwrap().body,
            wire::Body::Invalid
        ));
    }
    frame["verification_url"] = json!("https://auth.openai.com/codex/device");
    let mut invalid = frame.clone();
    invalid["user_code"] = json!("invalid code");
    assert!(matches!(
        parse(invalid, now).unwrap().body,
        wire::Body::Invalid
    ));
    panel.receive(parse(frame, now).unwrap(), now);
    assert!(matches!(
        panel.stage,
        Stage::Waiting {
            verification: Some(_),
            ..
        }
    ));
    let refresh = panel
        .receive(parse(event(&start, "complete"), now).unwrap(), now)
        .unwrap();
    let mut changed = config(&refresh);
    changed["credential_revision_by_provider"]["openai-codex"] = json!(92);
    let view = &mut changed["oauth_by_provider"]["openai-codex"];
    view["stored"] = true.into();
    view["auth_flow"] = "device_code".into();
    panel.receive(parse(changed, now).unwrap(), now);
    panel.review(Provider::Codex, Action::Disconnect, now);
    let remove = panel.confirm(now).unwrap();
    assert_eq!(
        remove,
        json!({"type":"cloud:oauth:disconnect","provider":"openai-codex",
        "request_id":remove["request_id"],"expected_revision":92})
    );
    assert_ne!(start["request_id"], remove["request_id"]);
}

#[test]
fn codex_rejects_an_external_or_unverified_login() {
    for (key, value) in [
        ("managed_external", json!(true)),
        ("managed_external", Value::Null),
        ("transport", json!("other")),
        ("adapter", json!("anthropic.messages")),
        ("auth_flow", json!("external")),
    ] {
        let now = Instant::now();
        let (mut panel, get) = Accounts::open(now);
        let mut frame = config(&get);
        let view = &mut frame["oauth_by_provider"]["openai-codex"];
        view["stored"] = true.into();
        view["auth_flow"] = "device_code".into();
        view[key] = value;
        panel.receive(parse(frame, now).unwrap(), now);
        for action in [Action::Connect, Action::Disconnect] {
            panel.review(Provider::Codex, action, now);
            assert!(panel.confirm(now).is_none());
        }
        panel.review(Provider::MiniMaxGlobal, Action::Connect, now);
        assert!(panel.confirm(now).is_some());
    }
}

#[cfg(feature = "bundled")]
#[test]
fn packaged_accounts_ignore_personal_xai_even_with_a_forged_capability() {
    let now = Instant::now();
    let (mut panel, get) = Accounts::open(now);
    let mut frame = config(&get);
    frame["providers"].as_array_mut().unwrap().push(json!({
        "name":"xai","auth_methods":["oauth"],"custom":false,"origin":"builtin",
        "auth_style":"oauth","api_style":"xai.responses"
    }));
    frame["oauth_by_provider"]["xai"] = json!({
        "provider":"xai","stored":false,"usable":false,"connected":false,"needs_refresh":false,
        "personal_pkce":true,"managed_external":false,"policy":"subscription_first",
        "key_after_disconnect":false,"adapter":"xai.responses","transport":"responses","auth_flow":"pkce"
    });
    frame["credential_revision_by_provider"]["xai"] = json!(1);
    panel.receive(parse(frame, now).unwrap(), now);
    assert!(matches!(panel.stage, Stage::Ready));
    assert!(!Provider::ALL.iter().any(|p| p.id() == "xai"));
    assert!(
        parse(
            json!({"type":"cloud:oauth:pending","provider":"xai","request_id":nonce(),
        "verification_url":"https://auth.x.ai/","expires_in":30,"auth_flow":"pkce"}),
            now
        )
        .is_none()
    );
}

#[cfg(any(not(unix), feature = "bundled"))]
#[test]
fn google_controls_and_unsolicited_link_are_absent_outside_unix_source_builds() {
    let id = "google-antigravity-native";
    assert!(!Provider::ALL.iter().any(|provider| provider.id() == id));
    let now = Instant::now();
    assert!(parse(json!({"type":"cloud:oauth:pending","provider":id,"request_id":nonce(),
        "verification_url":"https://accounts.google.com/o/oauth2/v2/auth","auth_flow":"authorization_code_pkce","expires_in":600}),now).is_none());
}
