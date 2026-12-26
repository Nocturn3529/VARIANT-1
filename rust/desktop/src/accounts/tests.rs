use super::*;
use Provider::ChatGpt;
use fixture::{REGISTRATION, config, legacy, pending};

fn read(now: Instant, edit: impl FnOnce(&mut Value), saved: bool, stored: bool) -> Accounts {
    let (mut panel, get) = Accounts::open(now);
    let mut frame = config(get["request_id"].as_str().unwrap(), saved, stored);
    edit(&mut frame);
    assert!(panel.receive(parse(frame, now).unwrap(), now).is_none());
    assert!(matches!(panel.stage, Stage::Ready));
    panel
}

fn ready(now: Instant, saved: bool, stored: bool) -> Accounts {
    read(now, |_| {}, saved, stored)
}

fn event(cmd: &Value, kind: &str) -> Value {
    json!({"type":format!("cloud:oauth:{kind}"),"request_id":cmd["request_id"],"provider":cmd["provider"]})
}

fn begin(now: Instant, saved: bool) -> (Accounts, Value) {
    let mut panel = ready(now, saved, false);
    panel.review(ChatGpt, Action::Connect, now);
    let start = panel.confirm(now).unwrap();
    (panel, start)
}

fn deliver(panel: &mut Accounts, frame: Value, now: Instant) -> Option<Value> {
    panel.receive(parse(frame, now).unwrap(), now)
}

fn waiting(now: Instant, saved: bool) -> (Accounts, Value) {
    let (mut panel, start) = begin(now, saved);
    assert!(
        deliver(
            &mut panel,
            pending(start["request_id"].as_str().unwrap(), saved),
            now
        )
        .is_none()
    );
    assert!(matches!(
        panel.stage,
        Stage::Waiting {
            verification: Some(_),
            ..
        }
    ));
    (panel, start)
}

#[test]
fn requires_explicit_review_and_revision_for_each_request() {
    let now = Instant::now();
    for saved in [true, false] {
        let mut panel = ready(now, saved, false);
        for action in [Action::Check, Action::Disconnect] {
            panel.review(ChatGpt, action, now);
            assert!(panel.confirm(now).is_none());
        }
        panel.review(ChatGpt, Action::Connect, now);
        panel.review(ChatGpt, Action::Disconnect, now);
        let command = panel.confirm(now).unwrap();
        assert_eq!(
            command,
            json!({"type":"cloud:oauth:start","request_id":command["request_id"],"provider":"chatgpt",
            "expected_revision":18,"open_browser":false,"registration_id":if saved {REGISTRATION} else {""}})
        );
        assert!(panel.confirm(now).is_none());
    }
    let mut panel = ready(now, true, true);
    panel.review(ChatGpt, Action::Connect, now);
    assert!(panel.confirm(now).is_none());
    panel.review(ChatGpt, Action::Disconnect, now);
    let cmd = panel.confirm(now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"cloud:oauth:disconnect","provider":"chatgpt","request_id":cmd["request_id"],"expected_revision":19})
    );
}

#[test]
fn account_check_uses_reviewed_sign_in_revision_and_refuses_stale_consent() {
    let now = Instant::now();
    let mut a = ready(now, true, true);
    a.review(ChatGpt, Action::Check, now);
    let cmd = a.confirm(now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"cloud:provider:check","request_id":cmd["request_id"],"provider":"chatgpt","expected_revision":19})
    );
    assert!(a.confirm(now).is_none());
    let frame = json!({"type":"cloud:provider:checked","request_id":cmd["request_id"],"provider":"chatgpt","connection":{"state":"ready","checked_at":1.0}});
    assert_eq!(deliver(&mut a, frame, now).unwrap()["type"], "config:get");
    assert!(a.take_model_refresh());
    assert!(a.notice.unwrap().contains("model list"));
    let mut a = ready(now, true, true);
    a.review(ChatGpt, Action::Check, now);
    assert_eq!(
        a.confirm(now + Duration::from_secs(121)).unwrap()["type"],
        "config:get"
    );
}

#[test]
fn wrong_adapter_client_origin_or_permissions_disable_the_sign_in() {
    let now = Instant::now();
    for (path, value) in [
        ("/providers/0/auth_style", json!("api_key")),
        ("/providers/0/auth_methods", json!(["api_key", "oauth"])),
        ("/providers/0/api_style", json!("openai_codex.responses")),
        ("/providers/0/base_url", json!("https://example.invalid/v1")),
        ("/providers/0/base_url_editable", json!(true)),
        ("/providers/0/api_key_configured", json!(true)),
        ("/providers/0/credential_count", json!(1)),
        ("/providers/0/origin", json!("custom")),
        ("/providers/0/custom", json!(true)),
        ("/credential_revision_by_provider/chatgpt", Value::Null),
        ("/oauth_by_provider/chatgpt/provider", json!("openai-codex")),
        ("/oauth_by_provider/chatgpt/managed_external", json!(true)),
        (
            "/oauth_by_provider/chatgpt/account_id_present",
            json!(false),
        ),
        ("/oauth_by_provider/chatgpt/client_id_set", json!(false)),
        (
            "/oauth_by_provider/chatgpt/adapter",
            json!("openai_codex.responses"),
        ),
        ("/oauth_by_provider/chatgpt/transport", json!("chat")),
        ("/oauth_by_provider/chatgpt/auth_flow", json!("device_code")),
        ("/oauth_by_provider/chatgpt/scope", json!("resource.invoke")),
        ("/oauth_by_provider/chatgpt/token_type", json!("Key")),
        (
            "/oauth_by_provider/chatgpt/registrations/0/id",
            json!("anonymous"),
        ),
        (
            "/oauth_by_provider/chatgpt/registrations/0/active",
            json!(false),
        ),
    ] {
        let a = read(now, |f| *f.pointer_mut(path).unwrap() = value, true, true);
        assert!(a.status(ChatGpt).is_none(), "{path}");
    }
    let dup = read(
        now,
        |f| {
            let r = f["providers"][0].clone();
            f["providers"].as_array_mut().unwrap().push(r);
        },
        true,
        true,
    );
    assert!(dup.status(ChatGpt).is_none());
    let mut disabled = read(
        now,
        |f| f["providers"][0]["auth_methods"] = json!([]),
        false,
        false,
    );
    assert!(!disabled.status(ChatGpt).unwrap().available);
    disabled.review(ChatGpt, Action::Connect, now);
    assert!(disabled.confirm(now).is_none());
}

#[test]
fn registration_choice_stays_opaque_bounded_and_bound_to_the_offer() {
    let now = Instant::now();
    for list in [
        json!([{"id":REGISTRATION,"active":false},{"id":REGISTRATION,"active":false}]),
        json!([{"id":REGISTRATION,"active":true}]),
        json!([{"id":REGISTRATION,"active":false,"email":"private"}]),
        json!([{"id":"00001234ABCDEF01","active":false}]),
        json!(
            (0..33)
                .map(|n| json!({"id":format!("{n:016x}"),"active":false}))
                .collect::<Vec<_>>()
        ),
    ] {
        let panel = read(
            now,
            |f| f["oauth_by_provider"]["chatgpt"]["registrations"] = list,
            false,
            false,
        );
        assert!(panel.status(ChatGpt).is_none());
    }
    for (value, expected) in [
        ("0123456789abcdef", "config:get"),
        ("", "cloud:oauth:start"),
        (REGISTRATION, "cloud:oauth:start"),
    ] {
        let mut a = ready(now, true, false);
        a.review(ChatGpt, Action::Connect, now);
        let Stage::Review(choice) = &mut a.stage else {
            panic!()
        };
        choice.registration_id = value.into();
        let cmd = a.confirm(now).unwrap();
        assert_eq!(cmd["type"], expected);
        if expected != "config:get" {
            assert_eq!(cmd["registration_id"], value);
        }
    }
    let mut a = ready(now, true, false);
    a.review(ChatGpt, Action::Connect, now);
    a.rows[ChatGpt as usize].as_mut().unwrap().revision += 1;
    assert_eq!(a.confirm(now).unwrap()["type"], "config:get");
}

#[test]
fn only_the_direct_authorization_url_with_complete_pkce_fields_is_accepted() {
    let raw = pending("id", false)["verification_url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(chatgpt::new_registration(&raw), Some(true));
    let saved = pending("id", true)["verification_url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(chatgpt::new_registration(&saved), Some(false));
    for (before, after) in [
        ("https://", "http://"),
        ("auth.openai.com", "auth.openai.com@invalid.example"),
        ("auth.openai.com", "auth.openai.com:443"),
        ("accounts/authorize", "accounts/./authorize"),
        ("dynamic_agent_client", "unreviewed"),
        ("VARIANT-1", "Other"),
        ("127.0.0.1", "127.0.0.2"),
        ("127.0.0.1", "localhost"),
        ("58111", "058111"),
        ("58111", "80"),
        ("58111", "65536"),
        ("callback", "callback%3Fnext%3Delsewhere"),
        ("0000-4000", "0000-5000"),
        ("4000-a000", "4000-f000"),
        ("urn%3Auuid%3A", ""),
        ("api.openai.com", "api.example.org"),
        ("response_type=code", "response_type=token"),
        (
            "chatgpt.tokens.use.direct",
            "chatgpt.tokens.use.direct+unrelated",
        ),
        ("S256", "plain"),
        ("state=SS", "state=S"),
        ("nonce=NN", "nonce=%25N"),
        ("code_challenge=CC", "code_challenge=C"),
    ] {
        let bad = raw.replace(before, after);
        assert_ne!(bad, raw, "{before}");
        assert_eq!(chatgpt::new_registration(&bad), None, "{before}");
    }
    for tail in [
        "#fragment",
        "&response_type=code",
        "&%73tate=extra",
        "&id_token_hint=private",
        "&user_code=test",
        "&",
        "&agent_name_hint=VARIANT-1",
    ] {
        assert!(chatgpt::new_registration(&format!("{raw}{tail}")).is_none());
    }
    assert!(
        chatgpt::new_registration(
            &saved.replace("synthetic_public_registration", "dynamic_agent_client")
        )
        .is_none()
    );
    assert!(
        chatgpt::new_registration(
            &saved.replace("synthetic_public_registration", "unknown%2Fclient")
        )
        .is_none()
    );
}
#[test]
fn invalid_challenges_cancel_once_and_drop_transient_state() {
    let now = Instant::now();
    for (field, value) in [
        ("auth_flow", json!("device_code")),
        ("expires_in", json!(0)),
        ("expires_in", json!(301)),
        (
            "verification_url",
            json!("https://auth.openai.com/codex/device"),
        ),
        ("user_code", Value::Null),
        ("verification_uri", json!("https://example.invalid")),
        ("access_token", json!("private")),
        ("id_token_hint", json!("private")),
    ] {
        let (mut panel, start) = begin(now, false);
        let mut frame = pending(start["request_id"].as_str().unwrap(), false);
        frame[field] = value;
        let cancel = deliver(&mut panel, frame, now).unwrap();
        assert_eq!(
            cancel,
            json!({"provider":"chatgpt","type":"cloud:oauth:cancel","request_id":start["request_id"]})
        );
        assert!(matches!(panel.stage, Stage::Canceling { .. }));
        assert!(panel.cancel(now).is_none());
        assert!(!panel.notice.unwrap().contains("private"));
    }
}

#[test]
fn a_saved_registration_cannot_be_changed_to_a_new_one_by_the_challenge_or_vice_versa() {
    let now = Instant::now();
    for saved in [true, false] {
        let (mut panel, start) = begin(now, saved);
        let frame = pending(start["request_id"].as_str().unwrap(), !saved);
        assert_eq!(
            deliver(&mut panel, frame, now).unwrap()["type"],
            "cloud:oauth:cancel"
        );
    }
}

#[test]
fn cancellation_clears_link_is_scoped_and_surfaces_late_completion() {
    let now = Instant::now();
    let (mut panel, start) = waiting(now, true);
    let mut foreign = event(&start, "complete");
    foreign["provider"] = json!("openai-codex");
    assert!(deliver(&mut panel, foreign, now).is_none());
    assert!(deliver(&mut panel, pending(&nonce(), false), now).is_none());
    assert!(matches!(
        panel.stage,
        Stage::Waiting {
            verification: Some(_),
            ..
        }
    ));
    let cancel = panel.cancel(now).unwrap();
    assert_eq!(
        cancel,
        json!({"provider":"chatgpt","type":"cloud:oauth:cancel","request_id":start["request_id"]})
    );
    assert!(matches!(panel.stage, Stage::Canceling { .. }));
    assert_eq!(
        deliver(&mut panel, event(&start, "complete"), now).unwrap()["type"],
        "config:get"
    );
    assert!(!panel.welcome);
    assert!(panel.notice.unwrap().contains("wasn’t confirmed"));
    assert!(panel.cancel(now).is_none());
}

#[test]
fn expired_invalid_and_unknown_effects_never_retry() {
    let now = Instant::now();
    for active in [false, true] {
        let (mut a, start) = if active {
            waiting(now, false)
        } else {
            begin(now, false)
        };
        let end = now + Duration::from_secs(if active { 300 } else { 30 });
        let cmd = a.tick(end).unwrap();
        assert_eq!(cmd["request_id"], start["request_id"]);
        assert_eq!(cmd["type"], "cloud:oauth:cancel");
        assert!(a.tick(end + CHECK).is_none());
        assert!(matches!(a.stage, Stage::Uncertain));
        assert!(a.tick(end + CHECK + CHECK).is_none());
        assert!(a.confirm(end + CHECK).is_none());
    }
    let (mut a, start) = waiting(now, false);
    assert!(a.failed(&start));
    assert!(matches!(a.stage, Stage::Uncertain));
    assert!(a.status(ChatGpt).is_none());
}

#[test]
fn repeated_link_or_unsolicited_success_is_never_accepted() {
    let now = Instant::now();
    let (mut a, start) = begin(now, false);
    assert_eq!(
        deliver(&mut a, event(&start, "complete"), now).unwrap()["type"],
        "cloud:oauth:cancel"
    );
    let (mut a, start) = waiting(now, false);
    assert_eq!(
        deliver(
            &mut a,
            pending(start["request_id"].as_str().unwrap(), false),
            now
        )
        .unwrap()["type"],
        "cloud:oauth:cancel"
    );
}

#[test]
fn first_use_notice_requires_a_verified_fresh_registration_and_confirmed_plan_access() {
    let now = Instant::now();
    for saved in [false, true] {
        for stored in [false, true] {
            let (mut a, start) = waiting(now, saved);
            let get = deliver(&mut a, event(&start, "complete"), now).unwrap();
            assert_eq!(get["type"], "config:get");
            assert!(a.take_model_refresh());
            assert!(!a.take_model_refresh());
            let snapshot = config(get["request_id"].as_str().unwrap(), true, stored);
            assert!(deliver(&mut a, snapshot, now).is_none());
            assert_eq!(a.welcome, !saved && stored);
            assert!(deliver(&mut a, event(&start, "complete"), now).is_none());
        }
    }
}

#[test]
fn no_raw_error_text_or_automatic_retry_after_account_failure() {
    let now = Instant::now();
    for kind in ["error", "busy", "cancelled", "plan_required"] {
        let (mut a, start) = waiting(now, false);
        let mut frame = event(
            &start,
            if kind == "plan_required" {
                "error"
            } else {
                kind
            },
        );
        frame["error"] = json!("private");
        frame["code"] = json!(kind);
        if kind == "cancelled" {
            frame["cancelled"] = json!(true);
        }
        let cmd = deliver(&mut a, frame, now).unwrap();
        assert_eq!(cmd["type"], "config:get");
        assert!(!a.notice.unwrap().contains("private"));
        assert_eq!(a.notice == Some(PLAN_REQUIRED), kind == "plan_required");
        assert!(a.confirm(now).is_none());
    }
}

#[test]
fn prior_clients_are_disconnect_only_even_when_the_offer_is_enabled() {
    let now = Instant::now();
    for p in Provider::ALL.into_iter().filter(|p| *p != ChatGpt) {
        let mut a = read(now, |f| legacy(f, p), false, false);
        assert!(
            a.status(p)
                .is_some_and(|s| s.stored && s.available && !s.connected)
        );
        for action in [Action::Connect, Action::Check] {
            a.review(p, action, now);
            assert!(a.confirm(now).is_none());
        }
        a.review(p, Action::Disconnect, now);
        let command = a.confirm(now).unwrap();
        assert_eq!(
            command,
            json!({"type":"cloud:oauth:disconnect","request_id":command["request_id"],"provider":p.id(),"expected_revision":37})
        );
        assert!(a.confirm(now).is_none());
    }
}

#[test]
fn legacy_cleanup_refuses_foreign_unverified_or_live_rows_and_stale_revisions() {
    let now = Instant::now();
    for p in Provider::ALL.into_iter().filter(|p| *p != ChatGpt) {
        for field in [
            "stored",
            "connected",
            "usable",
            "needs_refresh",
            "managed_external",
            "disconnect_only",
        ] {
            let mut a = read(
                now,
                |f| {
                    legacy(f, p);
                    let v = &mut f["oauth_by_provider"][p.id()][field];
                    *v = json!(v != true);
                },
                false,
                false,
            );
            assert!(a.status(p).is_none(), "{field}");
            a.review(p, Action::Disconnect, now);
            assert!(a.confirm(now).is_none());
        }
        let mut a = read(now, |f| legacy(f, p), false, false);
        a.review(p, Action::Disconnect, now);
        a.rows[p as usize].as_mut().unwrap().revision += 1;
        assert_eq!(a.confirm(now).unwrap()["type"], "config:get");
    }
}

#[test]
fn previous_device_codes_and_browser_challenges_cannot_cross_into_a_chatgpt_login() {
    let now = Instant::now();
    for p in Provider::ALL.into_iter().filter(|p| *p != ChatGpt) {
        let (mut a, start) = begin(now, false);
        let mut frame = pending(start["request_id"].as_str().unwrap(), false);
        frame["provider"] = json!(p.id());
        for code in [false, true] {
            if code {
                frame["user_code"] = json!("ABCD-1234");
            }
            assert!(matches!(
                parse(frame.clone(), now).unwrap().body,
                wire::Body::Invalid
            ));
            assert!(deliver(&mut a, frame.clone(), now).is_none());
            assert!(matches!(
                a.stage,
                Stage::Waiting {
                    verification: None,
                    ..
                }
            ));
        }
    }
}

#[test]
fn disconnect_distinguishes_remote_revocation_from_local_removal() {
    let now = Instant::now();
    for provider in [ChatGpt, Provider::Workspace] {
        for revoked in [Value::Null, json!(true), json!(false)] {
            let mut a = read(
                now,
                |f| {
                    if provider != ChatGpt {
                        legacy(f, provider)
                    }
                },
                true,
                true,
            );
            a.review(provider, Action::Disconnect, now);
            let cmd = a.confirm(now).unwrap();
            let mut reply = event(&cmd, "disconnected");
            if !revoked.is_null() {
                reply["revoked"] = revoked.clone();
            }
            assert_eq!(deliver(&mut a, reply, now).unwrap()["type"], "config:get");
            assert_eq!(a.notice.unwrap().contains("unconfirmed"), revoked != true);
            assert!(a.take_model_refresh());
        }
    }
}
