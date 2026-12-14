use super::*;

fn bridge() -> Value {
    json!({"adapter":"grok-peer-bridge","bridge_only":true,"published":true,
        "profile_id":"a".repeat(32),"guarded_sessions":true,"guarded_launch":true,"items":[]})
}

#[test]
fn session_launch_is_a_distinct_main_source_capability() {
    let now = Instant::now();
    let deck = session();
    for (runtime, trial) in [
        (Runtime::Adapter, false),
        (Runtime::Python, false),
        (Runtime::Native, true),
        (Runtime::Native, false),
    ] {
        let (mut panel, read) = Panel::open(&deck, now, runtime, trial).unwrap();
        assert!(panel.receive(&deck, &reply(&read, inbox()), now).is_none());
        assert!(panel.act(&deck, Action::ReviewLaunch(None), now).is_none());
        let cmd = panel.act(&deck, Action::Show(Query::Bridge), now).unwrap();
        assert!(panel.receive(&deck, &reply(&cmd, bridge()), now).is_none());
        let eligible = runtime == Runtime::Native && !trial && !cfg!(feature = "bundled");
        assert_eq!(panel.launch_profile().is_some(), eligible);
        assert!(panel.act(&deck, Action::ConfirmLaunch, now).is_none());
        assert!(
            panel
                .act(&deck, Action::ReviewLaunch(Some(0)), now)
                .is_none()
        );
        assert_eq!(
            panel.act(&deck, Action::ReviewLaunch(None), now).is_some(),
            eligible
        );
    }
    for (key, value) in [
        ("guarded_launch", Value::Null),
        ("guarded_launch", json!(1)),
        ("guarded_launch", json!("true")),
        ("published", json!(false)),
        ("profile_id", json!("a".repeat(31))),
        ("bridge_only", json!(false)),
    ] {
        let mut row = bridge();
        row[key] = value;
        let (deck, mut panel) = status(now, row);
        assert!(panel.act(&deck, Action::ReviewLaunch(None), now).is_none());
    }
}

#[cfg(not(feature = "bundled"))]
pub(crate) mod source {
    use super::{sessions_tests::source as browse, *};

    fn listed(now: Instant, guarded: bool) -> (Deck, Box<Panel>) {
        let mut config = bridge();
        config["guarded_launch"] = guarded.into();
        let (deck, mut panel) = status(now, config);
        let read = panel.act(&deck, Action::ReviewSessions, now).unwrap();
        let review = browse::preview(&read, "d");
        assert!(panel.receive(&deck, &review, now).is_none());
        let list = panel.act(&deck, Action::ListSessions, now).unwrap();
        let mut rows = browse::page(&list);
        let items = rows["result"]["items"].as_array_mut().unwrap();
        let cwd = &review["result"]["review"]["cwd"];
        items.push(json!({"session_id":"other","title":"Other","cwd":"/another","updated_at":""}));
        items.push(json!({"session_id":"-invalid","title":"View only","cwd":cwd,"updated_at":""}));
        items[0]["cwd"] = cwd.clone();
        assert!(panel.receive(&deck, &rows, now).is_none());
        (deck, panel)
    }

    pub(crate) fn offer(now: Instant, resume: bool) -> (Deck, Box<Panel>) {
        if resume {
            listed(now, true)
        } else {
            status(now, bridge())
        }
    }

    pub(crate) fn preview(read: &Value, resume: bool) -> Value {
        let mut raw = browse::preview(read, "e");
        let row = &mut raw["result"]["review"];
        row["schema"] = "variant1.grok-launch.v1".into();
        row["action"] = (if resume { "resume" } else { "new" }).into();
        row["session_id"] = (if resume { "a_1-2:3.4" } else { "" }).into();
        row["title"] = (if resume { "Changes · 東京" } else { "" }).into();
        raw
    }

    pub(crate) fn receipt(confirm: &Value, resume: bool) -> Value {
        let id = if resume { "a_1-2:3.4" } else { "new-1" };
        reply(
            confirm,
            json!({"profile_id":"a".repeat(32),"viewer_chat_id":"a",
            "binding_id":format!("grok_binding_{}","0".repeat(24)),"session_id":id,
            "peer_id":format!("grok:{id}"),"terminal_id":format!("term_{}","1".repeat(32)),
            "status":"launched"}),
        )
    }

    fn reading(now: Instant, resume: bool) -> (Deck, Box<Panel>, Value) {
        let (deck, mut panel) = offer(now, resume);
        let read = panel
            .act(&deck, Action::ReviewLaunch(resume.then_some(0)), now)
            .unwrap();
        let mut expected = json!({"type":"peers:grok:launch","chat_id":"a","request_id":read["request_id"],"review":true});
        if resume {
            expected["session_id"] = "a_1-2:3.4".into();
        }
        assert_eq!(read, expected);
        assert!(panel.act(&deck, Action::ConfirmLaunch, now).is_none());
        assert!(panel.sessions.is_none());
        (deck, panel, read)
    }

    fn confirmed(now: Instant, resume: bool) -> (Deck, Box<Panel>, Value) {
        let (deck, mut panel, read) = reading(now, resume);
        let row = preview(&read, resume);
        assert!(panel.receive(&deck, &row, now).is_none());
        assert!(panel.act(&deck, Action::ConfirmSetup, now).is_none());
        assert!(panel.act(&deck, Action::ListSessions, now).is_none());
        let cmd = panel.act(&deck, Action::ConfirmLaunch, now).unwrap();
        assert_ne!(read["request_id"], cmd["request_id"]);
        assert_eq!(
            cmd,
            json!({"type":"peers:grok:launch","chat_id":"a","request_id":cmd["request_id"],
            "confirmed":true,"review_id":"e".repeat(48),"expected_profile_id":"a".repeat(32)})
        );
        assert!(panel.launch.is_none() && panel.saving());
        assert!(panel.act(&deck, Action::ConfirmLaunch, now).is_none());
        assert!(panel.receive(&deck, &row, now).is_none() && panel.saving());
        (deck, panel, cmd)
    }

    #[test]
    fn only_current_matching_rows_can_request_resume() {
        let now = Instant::now();
        for enabled in [true, false] {
            let (deck, mut panel) = listed(now, enabled);
            assert!(panel.act(&deck, Action::ReviewLaunch(None), now).is_none());
            for index in 1..=4 {
                assert!(
                    panel
                        .act(&deck, Action::ReviewLaunch(Some(index)), now)
                        .is_none()
                );
            }
            assert_eq!(
                panel
                    .act(&deck, Action::ReviewLaunch(Some(0)), now)
                    .is_some(),
                enabled
            );
        }
        let (deck, mut panel) = listed(now, true);
        let next = panel.act(&deck, Action::ReviewSessions, now).unwrap();
        panel.receive(&deck, &browse::preview(&next, "f"), now);
        assert!(
            panel
                .act(&deck, Action::ReviewLaunch(Some(0)), now)
                .is_none()
        );
    }

    #[test]
    fn verified_launch_receipt_is_display_only_and_cannot_replay() {
        let now = Instant::now();
        for resume in [false, true] {
            let (deck, mut panel, cmd) = confirmed(now, resume);
            let result = receipt(&cmd, resume);
            assert!(panel.receive(&deck, &result, now).is_none());
            assert!(matches!(
                panel.launch.as_deref(),
                Some(Launch::Started { .. })
            ));
            assert!(panel.act(&deck, Action::ConfirmLaunch, now).is_none());
            assert!(panel.receive(&deck, &result, now).is_none());
            let refresh = panel.act(&deck, Action::Refresh, now).unwrap();
            assert_eq!(refresh["type"], "peers:grok:status");
            assert!(panel.launch.is_none());
        }
    }

    #[test]
    fn different_action_source_profile_or_session_requires_new_review() {
        let now = Instant::now();
        for (key, value) in [
            ("schema", json!("variant1.grok-sessions.v1")),
            ("expires_in_ms", json!(60001)),
            ("profile_id", json!("b".repeat(32))),
            ("review_id", json!("X".repeat(48))),
            ("action", json!("new")),
            ("session_id", json!("Other")),
            ("title", json!("Changed")),
            ("home", json!("/Other")),
            ("executable", json!("/Other")),
            ("executable_sha256", json!("0".repeat(64))),
            ("cwd", json!("/Other")),
            ("prompt", json!("unexpected")),
        ] {
            let (deck, mut panel, read) = reading(now, true);
            let mut raw = preview(&read, true);
            raw["result"]["review"][key] = value;
            assert!(panel.receive(&deck, &raw, now).is_none());
            assert!(
                panel.launch.is_none() && panel.act(&deck, Action::ConfirmLaunch, now).is_none(),
                "{key}"
            );
        }
        let (deck, mut panel, read) = reading(now, false);
        panel.receive(&deck, &preview(&read, true), now);
        assert!(panel.act(&deck, Action::ConfirmLaunch, now).is_none());
    }

    #[test]
    fn expiry_ownership_loss_refresh_and_cancellation_drop_the_review() {
        let now = Instant::now();
        for reason in 0..5 {
            let (mut deck, mut panel, read) = reading(now, true);
            let raw = preview(&read, true);
            panel.receive(&deck, &raw, now + Duration::from_secs(3));
            assert!(panel.launch.is_some());
            match reason {
                0 => assert!(panel.act(&deck, Action::Cancel, now).is_none()),
                1 => assert_eq!(
                    panel.act(&deck, Action::Refresh, now).unwrap()["type"],
                    "peers:grok:status"
                ),
                2 => panel.tick(&deck, now + Duration::from_secs(60)),
                3 => deck.active = "other".into(),
                _ => {
                    deck.online(7);
                }
            }
            assert!(panel.receive(&deck, &raw, now).is_none());
            assert!(panel.act(&deck, Action::ConfirmLaunch, now).is_none());
            assert!(panel.launch.is_none());
        }
    }

    #[test]
    fn invalid_receipts_abandon_launch_with_terminal_guidance() {
        let now = Instant::now();
        for (key, value) in [
            ("viewer_chat_id", json!("b")),
            ("profile_id", json!("b".repeat(32))),
            ("binding_id", json!("grok_binding_")),
            ("session_id", json!("other")),
            ("peer_id", json!("grok:x")),
            ("terminal_id", json!("term")),
            ("status", json!("launching")),
            ("extra", json!(true)),
        ] {
            let (deck, mut panel, cmd) = confirmed(now, true);
            let mut ack = receipt(&cmd, true);
            ack["result"][key] = value;
            if key == "session_id" {
                ack["result"]["peer_id"] = "grok:other".into();
            }
            assert!(panel.receive(&deck, &ack, now).is_none());
            assert_eq!(panel.notice, launch::UNCERTAIN);
            assert!(panel.launch.is_none());
        }
        for reason in 0..5 {
            let (deck, mut panel, cmd) = confirmed(now, false);
            let mut raw = receipt(&cmd, false);
            match reason {
                0 => panel.tick(&deck, now + Duration::from_secs(40)),
                1 => assert!(panel.failed(&cmd)),
                2 => {
                    raw["error"] = json!({"code":"contradiction"});
                    panel.receive(&deck, &raw, now);
                }
                _ => {
                    raw["ok"] = false.into();
                    raw["result"] = Value::Null;
                    raw["error"] = json!({"message":"private failure","commit_state":if reason == 3 {"not_committed"}else{"unknown"}});
                    panel.receive(&deck, &raw, now);
                }
            }
            assert_eq!(panel.notice == launch::UNCERTAIN, reason != 3);
            assert!(!panel.notice.contains("private failure"));
            assert!(panel.receive(&deck, &receipt(&cmd, false), now).is_none());
            assert!(
                panel.launch.is_none() && panel.act(&deck, Action::ConfirmLaunch, now).is_none()
            );
        }
    }
}
