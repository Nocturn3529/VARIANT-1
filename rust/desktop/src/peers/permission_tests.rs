use super::*;

pub(crate) const TOOL: &str = r#"{"title":"Inspect","path":"example.txt"}"#;

fn with_permission() -> Value {
    let mut result = connection();
    result["guarded_connect"] = true.into();
    result["guarded_permission"] = true.into();
    result["items"][0]["preferred_delivery_mode"] = "inbox".into();
    result["items"][0]["controller_connected"] = true.into();
    result["items"][0]["controller_id"] = "f".repeat(48).into();
    result["pending_permissions"] = json!([{
        "session_id":"demo","binding_id":"session_demo","controller_id":"f".repeat(48),
        "connection_epoch":9,"permission_id":"c".repeat(48),"expires_in_ms":60_000,
        "tool_call":TOOL,"options":[
            {"optionId":"allow.1","kind":"allow_once","name":"Permit"},
            {"optionId":"reject:2","kind":"reject_once","name":"Deny"}]
    }]);
    result
}

#[test]
fn permission_requires_a_source_main_and_both_capabilities() {
    let now = Instant::now();
    let deck = session();
    for (runtime, trial) in [
        (Runtime::Adapter, false),
        (Runtime::Python, false),
        (Runtime::Native, true),
        (Runtime::Native, false),
    ] {
        let (mut panel, read) = Panel::open(&deck, now, runtime, trial).unwrap();
        panel.receive(&deck, &reply(&read, inbox()), now);
        let cmd = panel.act(&deck, Action::Show(Query::Bridge), now).unwrap();
        assert!(
            panel
                .receive(&deck, &reply(&cmd, with_permission()), now)
                .is_none()
        );
        let offered =
            runtime == Runtime::Native && !trial && cfg!(all(unix, not(feature = "bundled")));
        assert_eq!(panel.permission_offered(0), offered);
        assert!(panel.act(&deck, Action::ConfirmPermission, now).is_none());
        assert!(panel.act(&deck, Action::ReviewPermission(0), now).is_none());
        assert_eq!(panel.permission_review().is_some(), offered);
    }
}

#[test]
fn private_review_fields_are_removed_from_received_frames() {
    let mut message = json!({"result":with_permission()});
    message["result"]["review"] = json!({"review_id":"1".repeat(48)});
    message["result"]["cursor"] = "2".repeat(48).into();
    message["result"]["controller_id"] = "3".repeat(48).into();
    message["result"]["permission_id"] = "4".repeat(48).into();
    clear_private_fields(&mut message);
    for path in [
        "/items/0/review_id",
        "/items/0/controller_id",
        "/pending_permissions/0/tool_call",
        "/pending_permissions/0/permission_id",
        "/pending_permissions/0/controller_id",
        "/review/review_id",
        "/cursor",
        "/controller_id",
        "/permission_id",
    ] {
        assert_eq!(message["result"].pointer(path).unwrap(), "", "{path}");
    }
}

#[cfg(all(unix, not(feature = "bundled")))]
pub(crate) mod source {
    use super::*;

    pub(crate) fn offer(now: Instant) -> (Deck, Box<Panel>) {
        status(now, with_permission())
    }

    pub(crate) fn receipt(cmd: &Value) -> Value {
        reply(
            cmd,
            json!({"viewer_chat_id":"a","profile_id":"a".repeat(32),"binding_id":"session_demo",
            "session_id":"demo","connection_epoch":9,"controller_id":"f".repeat(48),"permission_id":"c".repeat(48),
            "option_id":cmd["option_id"],"accepted":true}),
        )
    }

    fn selected(now: Instant, option: usize) -> (Deck, Box<Panel>) {
        let (deck, mut p) = offer(now);
        assert!(p.permission_offered(0));
        assert!(p.act(&deck, Action::ReviewPermission(1), now).is_none());
        assert!(p.permission_review().is_none());
        assert!(
            p.act(&deck, Action::ChoosePermission(option), now)
                .is_none()
        );
        assert!(p.act(&deck, Action::ReviewPermission(0), now).is_none());
        let view = p.permission_review().unwrap();
        assert!(view.selection().is_none());
        assert_eq!(view.tool.as_str(), TOOL);
        assert!(p.act(&deck, Action::ConfirmPermission, now).is_none());
        assert!(p.act(&deck, Action::ChoosePermission(2), now).is_none());
        assert!(
            p.act(&deck, Action::ChoosePermission(option), now)
                .is_none()
        );
        assert!(
            p.act(&deck, Action::ChoosePermission(1 - option), now)
                .is_none()
        );
        assert!(p.act(&deck, Action::Connect, now).is_none());
        assert_eq!(
            p.permission_review().unwrap().selection().unwrap().allow,
            option == 1
        );
        (deck, p)
    }

    fn sent(now: Instant, option: usize) -> (Deck, Box<Panel>, Value) {
        let (deck, mut p) = selected(now, option);
        let cmd = p.act(&deck, Action::ConfirmPermission, now).unwrap();
        assert_eq!(
            cmd,
            json!({"type":"peers:grok:permission","chat_id":"a","binding_id":"session_demo",
            "confirmed":true,"request_id":cmd["request_id"],"expected_controller_id":"f".repeat(48),
            "permission_id":"c".repeat(48),"expected_profile_id":"a".repeat(32),"expected_connection_epoch":9,
            "option_id":(["reject:2","allow.1"][option])})
        );
        assert!(Uuid::parse_str(cmd["request_id"].as_str().unwrap()).is_ok());
        assert!(p.permission_review().is_none() && p.saving());
        assert!(p.act(&deck, Action::ConfirmPermission, now).is_none());
        (deck, p, cmd)
    }

    #[test]
    fn only_explicit_once_only_choices_can_send_and_a_receipt_never_implies_tool_success() {
        let now = Instant::now();
        for option in [0, 1] {
            let (deck, mut p, cmd) = sent(now, option);
            let mut stale = receipt(&cmd);
            stale["request_id"] = "unrelated".into();
            assert!(p.receive(&deck, &stale, now).is_none());
            assert!(p.waiting());
            assert!(p.receive(&deck, &receipt(&cmd), now).is_none());
            assert!(
                !p.waiting()
                    && p.data.is_none()
                    && p.notice.contains("sent to the Grok controller")
            );
            assert!(p.act(&deck, Action::ConfirmPermission, now).is_none());
            assert!(p.receive(&deck, &receipt(&cmd), now).is_none());
            let refresh = p.act(&deck, Action::Refresh, now).unwrap();
            assert_eq!(refresh["type"], "peers:grok:status");
            assert_ne!(refresh["request_id"], cmd["request_id"]);
        }
    }

    #[test]
    fn active_connection_identity_and_lease_must_be_unique_and_exact() {
        let now = Instant::now();
        for (path, bad) in [
            ("/guarded_permission", json!(1)),
            ("/guarded_connect", json!(false)),
            ("/published", json!(false)),
            ("/items/0/controller_connected", json!(false)),
            ("/items/0/controller_id", json!("3".repeat(48))),
            ("/items/0/review_id", Value::Null),
            ("/items/0/viewer_chat_id", json!("b")),
            ("/pending_permissions", json!([])),
            ("/pending_permissions/0/binding_id", json!("session_other")),
            ("/pending_permissions/0/session_id", json!("other")),
            (
                "/pending_permissions/0/controller_id",
                json!("F".repeat(48)),
            ),
            ("/pending_permissions/0/connection_epoch", json!(8)),
            (
                "/pending_permissions/0/permission_id",
                json!("1".repeat(47)),
            ),
            ("/pending_permissions/0/expires_in_ms", json!(0)),
            ("/pending_permissions/0/expires_in_ms", json!(60001)),
            ("/pending_permissions/0/expires_in_ms", json!("10")),
        ] {
            let mut data = with_permission();
            *data.pointer_mut(path).unwrap() = bad;
            let (_, p) = status(now, data);
            assert!(!p.permission_offered(0), "{path}");
        }
        let mut data = with_permission();
        let duplicate = data["pending_permissions"][0].clone();
        data["pending_permissions"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        assert!(!status(now, data).1.permission_offered(0));
        let mut data = with_permission();
        let mut second = data["items"][0].clone();
        second["session_id"] = "other".into();
        second["binding_id"] = "session_other".into();
        second["peer_id"] = "grok:other".into();
        data["items"].as_array_mut().unwrap().push(second);
        assert!(!status(now, data).1.permission_offered(0));
    }

    #[test]
    fn invalid_tool_or_ambiguous_choices_do_not_offer_a_decision() {
        let now = Instant::now();
        for (path, bad) in [
            ("/options", json!([])),
            ("/options", json!([{}, {}, {}])),
            ("/options/1/kind", json!("allow_once")),
            ("/options/1/kind", json!("reject_always")),
            ("/options/0/kind", json!("allow_always")),
            ("/options/0/optionId", json!("reject:2")),
            ("/options/0/optionId", json!("not valid")),
            ("/options/0/optionId", json!("-x")),
            ("/options/0/name", json!("")),
            ("/options/0/name", json!("x\n")),
            ("/options/0/name", json!("x\u{202e}y")),
            ("/options/0/name", json!("x".repeat(129))),
            ("/options/0/name", json!("é".repeat(65))),
            ("/tool_call", json!("[]")),
            ("/tool_call", json!("{}")),
            ("/tool_call", json!(r#"{"title":"x\u202ey"}"#)),
            ("/tool_call", json!("{\"title\":\"ok\",\"x\":\"\u{34f}\"}")),
            ("/tool_call", json!("{} garbage")),
            ("/tool_call", json!("{broken}")),
            ("/tool_call", json!("{\"a\":\"\u{200d}\"}")),
            (
                "/tool_call",
                json!(format!(r#"{{"title":"x","a":"{}"}}"#, "é".repeat(2039))),
            ),
        ] {
            let mut data = with_permission();
            *data["pending_permissions"][0].pointer_mut(path).unwrap() = bad;
            assert!(!status(now, data).1.permission_offered(0), "{path}");
        }
        let mut data = with_permission();
        let item = &mut data["pending_permissions"][0];
        item["options"].as_array_mut().unwrap().pop();
        item["tool_call"] = format!(r#"{{"title":"x","a":"{}"}}"#, "é".repeat(2038)).into();
        assert_eq!(item["tool_call"].as_str().unwrap().len(), 4096);
        let (deck, mut p) = status(now, data);
        assert!(p.act(&deck, Action::ReviewPermission(0), now).is_none());
        assert_eq!(p.permission_review().unwrap().choices.len(), 1);
        assert!(p.act(&deck, Action::ConfirmPermission, now).is_none());
    }

    #[test]
    fn cancellation_refresh_expiry_and_connection_changes_never_send_a_decision() {
        let now = Instant::now();
        for case in 0..5 {
            let (mut deck, mut panel) = selected(now, 1);
            let mut at = now;
            match case {
                0 => assert!(panel.act(&deck, Action::Cancel, now).is_none()),
                1 => assert_eq!(
                    panel.act(&deck, Action::Refresh, now).unwrap()["type"],
                    "peers:grok:status"
                ),
                2 => at += Duration::from_secs(60),
                3 => deck.active = "other".into(),
                _ => {
                    deck.online(6);
                }
            }
            assert!(panel.act(&deck, Action::ConfirmPermission, at).is_none());
            assert!(panel.permission_review().is_none() && !panel.permission_offered(0));
        }
        let (deck, mut p) = first_page(now);
        let cmd = p.act(&deck, Action::Show(Query::Bridge), now).unwrap();
        let mut result = with_permission();
        result["pending_permissions"][0]["expires_in_ms"] = 100.into();
        p.receive(
            &deck,
            &reply(&cmd, result),
            now + Duration::from_millis(100),
        );
        assert!(!p.permission_offered(0));
    }

    #[test]
    fn only_exact_delivery_is_acknowledged_and_an_unknown_outcome_never_retries() {
        let now = Instant::now();
        for key in [
            "profile_id",
            "viewer_chat_id",
            "session_id",
            "binding_id",
            "controller_id",
            "connection_epoch",
            "permission_id",
            "option_id",
            "accepted",
            "extra",
        ] {
            let (deck, mut p, cmd) = sent(now, 1);
            let mut ack = receipt(&cmd);
            ack["result"][key] = Value::Null;
            assert!(p.receive(&deck, &ack, now).is_none());
            assert_eq!(p.notice, permission::UNCERTAIN);
            assert!(p.act(&deck, Action::ConfirmPermission, now).is_none());
        }
        for case in 0..3 {
            let (deck, mut p, cmd) = sent(now, 0);
            match case {
                0 => p.tick(&deck, now + Duration::from_secs(15)),
                1 => assert!(p.failed(&cmd)),
                _ => {
                    let mut ack = receipt(&cmd);
                    ack["ok"] = false.into();
                    ack["result"] = Value::Null;
                    ack["error"] = json!({"commit_state":"not_committed"});
                    assert!(p.receive(&deck, &ack, now).is_none());
                }
            }
            assert!(p.receive(&deck, &receipt(&cmd), now).is_none());
            assert!(!p.notice.contains("sent to the Grok controller"));
            assert!(!p.waiting() && p.permission_review().is_none());
        }
    }
}
