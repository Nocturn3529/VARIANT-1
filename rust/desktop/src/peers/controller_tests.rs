use super::*;

fn bridge(attached: bool) -> Value {
    let mut data = connection();
    data["guarded_connect"] = true.into();
    let row = &mut data["items"][0];
    row["preferred_delivery_mode"] = "inbox".into();
    row["controller_connected"] = attached.into();
    if attached {
        row["controller_id"] = "e".repeat(48).into();
    }
    data
}

#[test]
fn live_session_controls_require_native_source_status_and_complete_unique_identity() {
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
                .receive(&deck, &reply(&cmd, bridge(false)), now)
                .is_none()
        );
        let eligible =
            runtime == Runtime::Native && !trial && cfg!(all(unix, not(feature = "bundled")));
        assert_eq!(panel.controller_connected(0).is_some(), eligible);
        assert!(panel.act(&deck, Action::Connect, now).is_none());
        assert_eq!(
            panel.act(&deck, Action::ReviewController(0), now).is_some(),
            eligible
        );
    }
    for (key, value) in [
        ("/guarded_connect", Value::Null),
        ("/guarded_connect", json!("true")),
        ("/published", json!(false)),
        ("/items/0/binding_id", json!("session_other")),
        ("/items/0/viewer_chat_id", json!("b")),
        ("/items/0/connection_epoch", json!(0)),
        ("/items/0/controller_connected", Value::Null),
        ("/items/0/controller_connected", json!(true)),
        ("/items/0/review_id", json!("0".repeat(63))),
    ] {
        let mut data = bridge(false);
        *data.pointer_mut(key).unwrap() = value;
        let (deck, mut panel) = status(now, data);
        assert!(panel.controller_connected(0).is_none());
        assert!(panel.act(&deck, Action::ReviewController(0), now).is_none());
        assert!(panel.controller.is_none());
    }
    for id in ["-option", "has a space", "session/other"] {
        let mut data = bridge(false);
        let row = &mut data["items"][0];
        row["session_id"] = id.into();
        row["binding_id"] = format!("session_{id}").into();
        row["peer_id"] = format!("grok:{id}").into();
        let (_, panel) = status(now, data);
        assert!(panel.controller_connected(0).is_none());
    }
    for id in [Value::Null, json!("f".repeat(47)), json!("E".repeat(48))] {
        let mut data = bridge(true);
        data["items"][0]["controller_id"] = id;
        let (_, panel) = status(now, data);
        assert!(panel.controller_connected(0).is_none());
    }
}

#[cfg(all(unix, not(feature = "bundled")))]
pub(crate) mod source {
    use super::*;

    pub(crate) fn offer(now: Instant, attached: bool) -> (Deck, Box<Panel>) {
        status(now, bridge(attached))
    }

    pub(crate) fn review(cmd: &Value) -> Value {
        let mut value = sessions_tests::source::preview(cmd, "b");
        let row = &mut value["result"]["review"];
        row["schema"] = "variant1.grok-connect.v1".into();
        row["binding_id"] = "session_demo".into();
        row["session_id"] = "demo".into();
        row["connection_epoch"] = 9.into();
        row["leader_pid"] = 8411.into();
        value
    }

    pub(crate) fn receipt(cmd: &Value, connected: bool) -> Value {
        reply(
            cmd,
            json!({"viewer_chat_id":"a","profile_id":"a".repeat(32),
            "session_id":"demo","binding_id":"session_demo","connection_epoch":9,
            "connected":connected}),
        )
    }

    fn reviewing(now: Instant) -> (Deck, Box<Panel>, Value) {
        let (deck, mut panel) = offer(now, false);
        assert_eq!(panel.controller_connected(0), Some(false));
        let read = panel.act(&deck, Action::ReviewController(0), now).unwrap();
        assert_eq!(
            read,
            json!({"type":"peers:grok:connect","request_id":read["request_id"],
            "chat_id":"a","review":true,"binding_id":"session_demo","expected_connection_epoch":9,
            "expected_profile_id":"a".repeat(32),"expected_review_id":"d".repeat(64)})
        );
        assert!(panel.act(&deck, Action::Connect, now).is_none());
        (deck, panel, read)
    }

    fn confirmed(now: Instant, attach: bool) -> (Deck, Box<Panel>, Value) {
        let (deck, mut panel, cmd) = if attach {
            let (deck, mut panel, read) = reviewing(now);
            assert!(panel.receive(&deck, &review(&read), now).is_none());
            assert!(panel.act(&deck, Action::Disconnect, now).is_none());
            assert!(panel.act(&deck, Action::ConfirmLaunch, now).is_none());
            let cmd = panel.act(&deck, Action::Connect, now).unwrap();
            assert_ne!(read["request_id"], cmd["request_id"]);
            assert_eq!(
                cmd,
                json!({"type":"peers:grok:connect","chat_id":"a","request_id":cmd["request_id"],
                "confirmed":true,"review_id":"b".repeat(48),"expected_profile_id":"a".repeat(32)})
            );
            (deck, panel, cmd)
        } else {
            let (deck, mut panel) = offer(now, true);
            assert_eq!(panel.controller_connected(0), Some(true));
            assert!(panel.act(&deck, Action::ReviewController(0), now).is_none());
            assert!(panel.act(&deck, Action::Connect, now).is_none());
            let cmd = panel.act(&deck, Action::Disconnect, now).unwrap();
            assert_eq!(
                cmd,
                json!({"type":"peers:grok:connect","chat_id":"a","request_id":cmd["request_id"],
                "disconnect":true,"expected_controller_id":"e".repeat(48),"expected_profile_id":"a".repeat(32),
                "binding_id":"session_demo","expected_connection_epoch":9})
            );
            (deck, panel, cmd)
        };
        assert!(panel.saving() && panel.controller.is_none());
        assert!(panel.act(&deck, Action::Connect, now).is_none());
        assert!(panel.act(&deck, Action::Disconnect, now).is_none());
        (deck, panel, cmd)
    }

    #[test]
    fn connections_and_disconnects_require_manual_status_refresh() {
        let now = Instant::now();
        for connected in [true, false] {
            let (deck, mut panel, cmd) = confirmed(now, connected);
            let ack = receipt(&cmd, connected);
            let mut stale = ack.clone();
            stale["request_id"] = "wrong".into();
            assert!(panel.receive(&deck, &stale, now).is_none() && panel.waiting());
            assert!(panel.receive(&deck, &ack, now).is_none() && !panel.waiting());
            assert!(panel.notice.contains(if connected {
                "is connected"
            } else {
                "is disconnected"
            }));
            assert!(panel.receive(&deck, &ack, now).is_none());
            assert!(panel.act(&deck, Action::ReviewController(0), now).is_none());
            let refresh = panel.act(&deck, Action::Refresh, now).unwrap();
            assert_eq!(refresh["type"], "peers:grok:status");
            panel.receive(&deck, &reply(&refresh, bridge(connected)), now);
            assert_eq!(panel.controller_connected(0), Some(connected));
        }
    }

    #[test]
    fn a_second_connection_and_duplicate_controller_claims_are_unavailable() {
        for duplicate in [false, true] {
            let mut data = bridge(true);
            let mut other = bridge(duplicate)["items"][0].clone();
            other["session_id"] = "second".into();
            other["peer_id"] = "grok:second".into();
            other["binding_id"] = "session_second".into();
            data["items"].as_array_mut().unwrap().push(other);
            let (_, panel) = status(Instant::now(), data);
            assert_eq!(panel.controller_connected(0), (!duplicate).then_some(true));
            assert!(panel.controller_connected(1).is_none());
        }
        let mut data = bridge(true);
        let mut other = bridge(false)["items"][0].clone();
        other["session_id"] = "-other".into();
        other["peer_id"] = "grok:-other".into();
        other["binding_id"] = "session_-other".into();
        data["items"].as_array_mut().unwrap().push(other);
        let (_, panel) = status(Instant::now(), data);
        assert_eq!(panel.controller_connected(0), Some(true));
        assert!(panel.controller_connected(1).is_none());
    }

    #[test]
    fn no_access_when_the_returned_review_does_not_match_the_chosen_live_session() {
        let now = Instant::now();
        for (key, value) in [
            ("schema", json!("variant1.grok-launch.v1")),
            ("profile_id", json!("b".repeat(32))),
            ("review_id", json!("a".repeat(47))),
            ("leader_pid", json!(0)),
            ("leader_pid", json!(-1)),
            ("expires_in_ms", json!(60001)),
            ("binding_id", json!("session_other")),
            ("session_id", json!("other")),
            ("connection_epoch", json!(10)),
            ("cwd", json!("../path")),
            ("home", json!("/a\nb")),
            ("auto_approve", json!(true)),
        ] {
            let (deck, mut panel, cmd) = reviewing(now);
            let mut row = review(&cmd);
            row["result"]["review"][key] = value;
            assert!(panel.receive(&deck, &row, now).is_none());
            assert!(
                panel.controller.is_none() && panel.act(&deck, Action::Connect, now).is_none(),
                "{key}"
            );
        }
    }

    #[test]
    fn ownership_changes_cancellation_expiry_and_refresh_discard_either_review() {
        let now = Instant::now();
        for attached in [true, false] {
            for reason in 0..5 {
                let (mut deck, mut panel) = offer(now, attached);
                if let Some(read) = panel.act(&deck, Action::ReviewController(0), now) {
                    panel.receive(&deck, &review(&read), now + Duration::from_secs(5));
                }
                assert!(panel.controller.is_some());
                match reason {
                    0 => assert!(panel.act(&deck, Action::Cancel, now).is_none()),
                    1 => assert_eq!(
                        panel.act(&deck, Action::Refresh, now).unwrap()["type"],
                        "peers:grok:status"
                    ),
                    2 => panel.tick(
                        &deck,
                        now + Duration::from_secs(if attached { 30 } else { 60 }),
                    ),
                    3 => deck.active = "another".into(),
                    _ => {
                        deck.online(6);
                    }
                }
                assert!(panel.act(&deck, Action::Connect, now).is_none());
                assert!(panel.act(&deck, Action::Disconnect, now).is_none());
                assert!(panel.controller.is_none());
            }
        }
    }

    #[test]
    fn uncertain_decisions_never_reconnect_or_claim_success() {
        let now = Instant::now();
        for connected in [true, false] {
            for (key, value) in [
                ("viewer_chat_id", json!("b")),
                ("profile_id", json!("b".repeat(32))),
                ("binding_id", json!("session_other")),
                ("session_id", json!("other")),
                ("connection_epoch", json!(11)),
                ("connected", json!(!connected)),
                ("controller_id", json!("private")),
            ] {
                let (deck, mut panel, cmd) = confirmed(now, connected);
                let mut ack = receipt(&cmd, connected);
                ack["result"][key] = value;
                assert!(panel.receive(&deck, &ack, now).is_none());
                assert_eq!(panel.notice, controller::UNCERTAIN);
                assert!(panel.controller.is_none() && !panel.waiting());
            }
            let (deck, mut panel, cmd) = confirmed(now, connected);
            panel.tick(&deck, now + Duration::from_secs(40));
            assert!(
                panel
                    .receive(&deck, &receipt(&cmd, connected), now)
                    .is_none()
            );
            assert_eq!(panel.notice, controller::UNCERTAIN);
        }
    }
}
