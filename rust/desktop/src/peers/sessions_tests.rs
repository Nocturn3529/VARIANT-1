use super::*;

fn bridge() -> Value {
    json!({"adapter":"grok-peer-bridge","bridge_only":true,"published":true,
        "profile_id":"a".repeat(32),"guarded_setup":true,"guarded_sessions":true,"items":[]})
}

#[test]
fn session_list_requires_a_published_native_source_capability() {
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
        assert!(panel.act(&deck, Action::ReviewSessions, now).is_none());
        let cmd = panel.act(&deck, Action::Show(Query::Bridge), now).unwrap();
        assert!(panel.receive(&deck, &reply(&cmd, bridge()), now).is_none());
        let eligible = runtime == Runtime::Native && !trial && !cfg!(feature = "bundled");
        assert_eq!(panel.sessions_profile().is_some(), eligible);
        assert!(panel.act(&deck, Action::ListSessions, now).is_none());
        assert_eq!(
            panel.act(&deck, Action::ReviewSessions, now).is_some(),
            eligible
        );
    }
    for (key, value) in [
        ("guarded_sessions", Value::Null),
        ("guarded_sessions", json!(1)),
        ("guarded_sessions", json!("true")),
        ("published", json!(false)),
        ("profile_id", json!("A".repeat(32))),
        ("bridge_only", json!(false)),
    ] {
        let mut row = bridge();
        row[key] = value;
        let (deck, mut panel) = status(now, row);
        assert!(panel.act(&deck, Action::ReviewSessions, now).is_none());
    }
}

#[cfg(not(feature = "bundled"))]
pub(crate) mod source {
    use super::*;

    pub(crate) fn offer(now: Instant) -> (Deck, Box<Panel>) {
        status(now, bridge())
    }

    pub(crate) fn preview(read: &Value, token: &str) -> Value {
        let root = if cfg!(windows) { "C:/Demo" } else { "/Demo" };
        reply(
            read,
            json!({"review":{"schema":"variant1.grok-sessions.v1",
            "profile_id":"a".repeat(32),"review_id":token.repeat(48),"expires_in_ms":60000,
            "executable":format!("{root}/Grok 東京"),"executable_sha256":"f".repeat(64),
            "home":format!("{root}/Grok Home"),"cwd":format!("{root}/Workspace")}}),
        )
    }

    pub(crate) fn page(list: &Value) -> Value {
        reply(
            list,
            json!({"viewer_chat_id":"a","profile_id":"a".repeat(32),
            "items":[{"session_id":"a_1-2:3.4","title":"Changes · 東京","cwd":"/Demo/Tree","updated_at":"2026-12-11"},
                {"session_id":"no-title","title":"","cwd":"","updated_at":""}],"cursor":"c".repeat(48)}),
        )
    }

    fn reading(now: Instant) -> (Deck, Box<Panel>, Value) {
        let (deck, mut panel) = offer(now);
        let read = panel.act(&deck, Action::ReviewSessions, now).unwrap();
        assert_eq!(
            read,
            json!({"type":"peers:grok:sessions","chat_id":"a","request_id":read["request_id"],"review":true})
        );
        assert!(panel.act(&deck, Action::ListSessions, now).is_none());
        (deck, panel, read)
    }

    fn approve(deck: &Deck, panel: &mut Panel, read: &Value, token: &str, now: Instant) -> Value {
        assert!(panel.receive(deck, &preview(read, token), now).is_none());
        assert!(panel.act(deck, Action::ConfirmSetup, now).is_none());
        assert!(panel.act(deck, Action::ReviewSessions, now).is_none());
        let cmd = panel.act(deck, Action::ListSessions, now).unwrap();
        assert_ne!(read["request_id"], cmd["request_id"]);
        assert_eq!(
            cmd,
            json!({"type":"peers:grok:sessions","chat_id":"a","request_id":cmd["request_id"],
            "confirmed":true,"review_id":token.repeat(48),"expected_profile_id":"a".repeat(32)})
        );
        assert!(panel.act(deck, Action::ListSessions, now).is_none());
        assert!(panel.receive(deck, &preview(read, token), now).is_none() && panel.waiting());
        cmd
    }

    fn next(now: Instant) -> (Deck, Box<Panel>, Value) {
        let (deck, mut panel, read) = reading(now);
        let cmd = approve(&deck, &mut panel, &read, "d", now);
        assert!(panel.receive(&deck, &page(&cmd), now).is_none());
        let sessions = panel.sessions.as_ref().unwrap();
        assert!(sessions.more() && sessions.review.is_none() && sessions.page == 1);
        assert_eq!(sessions.rows[1].title, "no-title");
        assert!(panel.act(&deck, Action::ListSessions, now).is_none());
        let next = panel.act(&deck, Action::ReviewSessions, now).unwrap();
        assert_eq!(
            next,
            json!({"type":"peers:grok:sessions","chat_id":"a","request_id":next["request_id"],
            "review":true,"cursor":"c".repeat(48)})
        );
        assert_ne!(next["request_id"], cmd["request_id"]);
        assert!(panel.sessions.as_ref().unwrap().rows.is_empty());
        (deck, panel, next)
    }

    #[test]
    fn each_page_needs_a_new_review_and_no_cursor_is_sent_on_approval() {
        let now = Instant::now();
        let (deck, mut panel, read) = next(now);
        let cmd = approve(&deck, &mut panel, &read, "e", now);
        let mut last = page(&cmd);
        last["result"]["items"] = json!([]);
        last["result"]["cursor"] = Value::Null;
        assert!(panel.receive(&deck, &last, now).is_none());
        let state = panel.sessions.as_ref().unwrap();
        assert!(!state.more() && state.page == 2 && state.rows.is_empty());
        assert!(panel.act(&deck, Action::ReviewSessions, now).is_none());
        assert!(panel.act(&deck, Action::ListSessions, now).is_none());
        let back = panel.act(&deck, Action::CloseSessions, now).unwrap();
        assert_eq!(back["type"], "peers:grok:status");
        assert!(panel.sessions.is_none());
    }

    #[test]
    fn stale_or_partial_reviews_cannot_authorize_the_helper() {
        let now = Instant::now();
        for (key, value) in [
            ("schema", json!("variant1.grok-setup.v1")),
            ("review_id", json!("A".repeat(48))),
            ("profile_id", json!("b".repeat(32))),
            ("expires_in_ms", json!(60001)),
            ("executable", json!("relative")),
            ("executable_sha256", json!("0".repeat(63))),
            ("cwd", json!("/tmp/../here")),
            ("home", json!("/foo/\u{202e}")),
            ("home", json!(format!("/{}", "é".repeat(2048)))),
            ("extra", json!(true)),
        ] {
            let (deck, mut panel, read) = reading(now);
            let mut raw = preview(&read, "d");
            raw["result"]["review"][key] = value;
            assert!(panel.receive(&deck, &raw, now).is_none());
            assert!(
                panel.sessions.is_none() && panel.act(&deck, Action::ListSessions, now).is_none()
            );
        }
        let (deck, mut panel, read) = next(now);
        assert!(panel.receive(&deck, &preview(&read, "d"), now).is_none());
        assert_eq!(panel.notice, sessions::INVALID);
    }

    #[test]
    fn approval_expires_on_cancel_refresh_timeout_and_owner_change() {
        let now = Instant::now();
        for reason in 0..5 {
            let (mut deck, mut panel, read) = reading(now);
            let raw = preview(&read, "d");
            panel.receive(&deck, &raw, now + Duration::from_secs(5));
            assert!(panel.sessions.as_ref().unwrap().review.is_some());
            match reason {
                0 => assert!(panel.act(&deck, Action::Cancel, now).is_none()),
                1 => assert_eq!(
                    panel.act(&deck, Action::Refresh, now).unwrap()["type"],
                    "peers:grok:status"
                ),
                2 => panel.tick(&deck, now + Duration::from_secs(60)),
                3 => deck.active = "b".into(),
                _ => {
                    deck.online(7);
                }
            }
            assert!(panel.receive(&deck, &raw, now).is_none());
            assert!(panel.act(&deck, Action::ListSessions, now).is_none());
            assert!(panel.sessions.is_none());
        }
    }

    #[test]
    fn list_never_shows_partial_misbound_or_unsafe_pages() {
        let now = Instant::now();
        for (key, value) in [
            ("/operation", json!("grok:setup")),
            ("/chat_id", json!("b")),
            ("/result/viewer_chat_id", json!("b")),
            ("/result/profile_id", json!("c".repeat(32))),
            ("/result/cursor", json!("")),
            ("/result/cursor", json!("cursor\nvalue")),
            ("/result/cursor", json!("a".repeat(49))),
            ("/result/cursor", json!("C".repeat(48))),
            ("/result/cursor", json!("private-upstream-token")),
            ("/result/items/1/session_id", json!("a_1-2:3.4")),
            ("/result/items/1/session_id", json!("a/b")),
            ("/result/items/1/session_id", json!("a".repeat(129))),
            ("/result/items/1/title", json!(" a")),
            ("/result/items/1/title", json!("a\u{202e}b")),
            ("/result/items/1/title", json!("文".repeat(513))),
            ("/result/items/1/cwd", json!("文".repeat(1400))),
            ("/result/items/1/updated_at", json!("a".repeat(129))),
            ("/result/items/1/updated_at", Value::Null),
        ] {
            let (deck, mut panel, read) = reading(now);
            let cmd = approve(&deck, &mut panel, &read, "d", now);
            let mut ack = page(&cmd);
            *ack.pointer_mut(key).unwrap() = value;
            assert!(panel.receive(&deck, &ack, now).is_none());
            assert!(
                panel.sessions.is_none() && panel.notice == sessions::UNCONFIRMED,
                "{key}"
            );
        }
    }

    #[test]
    fn result_limit_and_cross_page_cycles_are_enforced() {
        let now = Instant::now();
        for len in [100, 101] {
            let (deck, mut panel, read) = reading(now);
            let cmd = approve(&deck, &mut panel, &read, "d", now);
            let mut ack = page(&cmd);
            let mut item = ack["result"]["items"][1].clone();
            ack["result"]["items"] = (0..len)
                .map(|i| {
                    item["session_id"] = i.to_string().into();
                    item.clone()
                })
                .collect::<Vec<_>>()
                .into();
            assert!(panel.receive(&deck, &ack, now).is_none());
            assert_eq!(panel.sessions.is_some(), len == 100);
        }
        for cycle in [true, false] {
            let (deck, mut panel, read) = next(now);
            let cmd = approve(&deck, &mut panel, &read, "e", now);
            let mut raw = page(&cmd);
            if cycle {
                raw["result"]["items"] = json!([]);
            } else {
                raw["result"]["cursor"] = Value::Null;
            }
            assert!(panel.receive(&deck, &raw, now).is_none());
            assert!(panel.sessions.is_none());
        }
    }

    #[test]
    fn lost_or_rejected_helper_replies_do_not_relaunch_or_show_private_errors() {
        let now = Instant::now();
        for which in 0..4 {
            let (deck, mut panel, read) = reading(now);
            let cmd = approve(&deck, &mut panel, &read, "d", now);
            match which {
                0 => assert!(panel.failed(&cmd)),
                1 | 2 => {
                    let mut refusal = page(&cmd);
                    refusal["ok"] = false.into();
                    refusal["error"] = json!({"message":"private details"});
                    if which == 2 {
                        refusal["error"]["commit_state"] = "not_committed".into();
                    }
                    assert!(panel.receive(&deck, &refusal, now).is_none());
                }
                _ => {
                    panel.tick(&deck, now + Duration::from_secs(39));
                    assert!(panel.waiting());
                    panel.tick(&deck, now + Duration::from_secs(40));
                }
            }
            assert_eq!(panel.notice == sessions::UNCONFIRMED, which != 2);
            assert!(!panel.notice.contains("private details"));
            assert!(panel.sessions.is_none());
            assert!(panel.receive(&deck, &page(&cmd), now).is_none());
            assert!(panel.act(&deck, Action::ListSessions, now).is_none());
            assert!(panel.act(&deck, Action::ReviewSessions, now).is_none());
        }
    }
}
