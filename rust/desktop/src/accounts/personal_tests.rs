use super::{
    personal_fixture::{config, pending},
    *,
};

fn ready(now: Instant, edit: impl FnOnce(&mut Value)) -> Accounts {
    let (mut accounts, get) = Accounts::open(now);
    let mut frame = config(get["request_id"].as_str().unwrap(), true);
    edit(&mut frame);
    accounts.receive(parse(frame, now).unwrap(), now);
    assert!(matches!(accounts.stage, Stage::Ready));
    accounts
}

fn start(now: Instant) -> (Accounts, Value) {
    let mut panel = ready(now, |_| {});
    panel.review(Provider::Xai, Action::Connect, now);
    let cmd = panel.confirm(now).unwrap();
    (panel, cmd)
}

#[test]
fn personal_confirmation_is_scoped_to_one_operation_and_policy() {
    let now = Instant::now();
    for (policy, fallback) in [
        ("subscription_first", true),
        ("subscription_only", false),
        ("try_both", true),
    ] {
        for action in [Action::Connect, Action::Disconnect] {
            let mut panel = ready(now, |frame| {
                let view = &mut frame["oauth_by_provider"]["xai"];
                view["policy"] = policy.into();
                view["key_after_disconnect"] = fallback.into();
            });
            assert!(panel.confirm(now).is_none());
            panel.review(Provider::Xai, action, now);
            assert!(panel.cancel(now).is_none());
            assert!(panel.confirm(now).is_none());
            panel.review(Provider::Xai, action, now);
            let cmd = panel.confirm(now).unwrap();
            let mut expected = json!({"provider":"xai","request_id":cmd["request_id"],
                "personal_use_confirmed":true,"expected_revision":37,"expected_policy":policy});
            match action {
                #[cfg(unix)]
                Action::CheckGoogle => unreachable!(),
                Action::Connect => {
                    expected["type"] = "cloud:oauth:start".into();
                    expected["open_browser"] = false.into();
                }
                Action::Disconnect => {
                    expected["type"] = "cloud:oauth:disconnect".into();
                    expected["accept_key_fallback"] = fallback.into();
                }
            }
            assert_eq!(cmd, expected);
            assert!(panel.confirm(now).is_none());
            assert!(panel.failed(&cmd));
            assert!(panel.confirm(now).is_none());
        }
    }
}

#[test]
fn unverified_or_stale_account_choices_have_no_effect() {
    let now = Instant::now();
    for (path, invalid) in [
        ("/providers/0/custom", json!(true)),
        ("/providers/0/origin", json!("imported")),
        ("/providers/0/auth_style", json!("custom")),
        ("/providers/0/auth_methods", json!(["api_key"])),
        ("/providers/0/api_style", json!("openai.responses")),
        ("/oauth_by_provider/xai/provider", json!("codex")),
        ("/oauth_by_provider/xai/personal_pkce", json!(false)),
        ("/oauth_by_provider/xai/managed_external", json!(true)),
        ("/oauth_by_provider/xai/auth_flow", json!("device")),
        (
            "/oauth_by_provider/xai/adapter",
            json!("openai.chat_completions"),
        ),
        ("/oauth_by_provider/xai/transport", json!("stream")),
        ("/oauth_by_provider/xai/policy", json!("api_key_only")),
        ("/oauth_by_provider/xai/policy", json!("subscription_only")),
        ("/oauth_by_provider/xai/key_after_disconnect", Value::Null),
        ("/credential_revision_by_provider/xai", json!("37")),
    ] {
        let mut panel = ready(now, |frame| *frame.pointer_mut(path).unwrap() = invalid);
        assert!(panel.status(Provider::Xai).is_none(), "{path}");
        for action in [Action::Connect, Action::Disconnect] {
            panel.review(Provider::Xai, action, now);
            assert!(panel.confirm(now).is_none());
        }
    }
    for change in ["revision", "policy", "fallback"] {
        let mut panel = ready(now, |_| {});
        panel.review(Provider::Xai, Action::Disconnect, now);
        let row = panel.rows[Provider::Xai as usize].as_mut().unwrap();
        match change {
            "revision" => row.revision += 1,
            "policy" => row.personal.as_mut().unwrap().policy = "try_both",
            _ => row.personal.as_mut().unwrap().key_after_disconnect = false,
        }
        assert_eq!(panel.confirm(now).unwrap()["type"], "config:get");
        assert!(panel.confirm(now).is_none());
    }
}

#[test]
fn only_the_four_personal_addresses_and_complete_pkce_fields_are_accepted() {
    let frame = pending(&nonce());
    let url = frame["verification_url"].as_str().unwrap();
    for domain in ["auth.x.ai", "accounts.x.ai"] {
        for path in ["auth", "authorize"] {
            let address = url.replace(
                "auth.x.ai/oauth2/authorize",
                &format!("{domain}/oauth2/{path}"),
            );
            assert!(personal::valid_address(&address));
        }
    }
    for (from, to) in [
        ("https:", "http:"),
        ("auth.x.ai", "auth.x.ai:443"),
        ("auth.x.ai", "auth.x.ai.local"),
        ("auth.x.ai", "name@auth.x.ai"),
        ("auth.x.ai", "auth.x.ai@other.example"),
        ("/oauth2/", "/other/../oauth2/"),
        ("authorize?", "authorize/#?"),
        ("response_type=code", "response_type=token"),
        ("client_id=b1", "client_id=c1"),
        ("127.0.0.1", "localhost"),
        ("56121", "56123"),
        ("callback", "callback%23"),
        ("+email+", "+"),
        ("S256", "plain"),
        ("generic", "standard"),
        ("variant1-dev", "other"),
        ("state=", "st%61te="),
        ("nonce=N", "nonce="),
        ("challenge=C", "challenge=/"),
        ("state=S", "state=S%00"),
        ("state=S", "state=SS"),
        ("&nonce=", "&&nonce="),
        ("nonce=", "state="),
        ("?response", "?extra=1&response"),
    ] {
        assert!(url.contains(from));
        assert!(!personal::valid_address(&url.replace(from, to)), "{from}");
    }
    for extra in ["&", "&nonce=foo", "#", "\n", "#scope", "&prompt=none"] {
        assert!(!personal::valid_address(&format!("{url}{extra}")));
    }
    for token in ["S", "C"] {
        assert!(!personal::valid_address(
            &url.replace(&"N".repeat(43), &token.repeat(43))
        ));
    }
    for part in url.split_once('?').unwrap().1.split('&') {
        assert!(!personal::valid_address(&url.replace(part, "")));
    }
}

#[test]
fn invalid_or_expired_link_cancels_once_and_drops_transient_state() {
    let now = Instant::now();
    for (key, value) in [
        ("auth_flow", json!("device_code")),
        ("user_code", Value::Null),
        ("user_code", json!("secret")),
        ("expires_in", json!(301)),
        ("expires_in", json!(0)),
        ("expires_in", json!("1")),
        ("verification_url", json!("https://auth.x.ai/oauth2/auth")),
    ] {
        let (mut panel, start) = start(now);
        let id = start["request_id"].as_str().unwrap();
        let mut frame = pending(id);
        frame[key] = value;
        assert_eq!(
            panel.receive(parse(frame, now).unwrap(), now).unwrap(),
            json!({"type":"cloud:oauth:cancel","request_id":id,"provider":"xai"})
        );
        assert!(panel.cancel(now).is_none());
        assert!(matches!(panel.stage, Stage::Canceling { .. }));
    }
    let (mut panel, start) = start(now);
    let id = start["request_id"].as_str().unwrap();
    panel.receive(parse(pending(&nonce()), now).unwrap(), now);
    assert!(matches!(
        panel.stage,
        Stage::Waiting {
            verification: None,
            ..
        }
    ));
    panel.receive(parse(pending(id), now).unwrap(), now);
    assert!(matches!(&panel.stage,Stage::Waiting{verification:Some(v),..} if v.code.is_none()));
    let later = now + Duration::from_secs(250);
    panel.receive(parse(pending(id), later).unwrap(), later);
    assert_eq!(
        panel.tick(now + Duration::from_secs(300)).unwrap(),
        json!({"type":"cloud:oauth:cancel","request_id":id,"provider":"xai"})
    );
    assert!(matches!(panel.stage, Stage::Canceling { .. }));
    assert!(panel.tick(now + Duration::from_secs(301)).is_none());
}
