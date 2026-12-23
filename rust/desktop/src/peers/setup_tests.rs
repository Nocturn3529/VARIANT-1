use super::*;

fn bridge() -> Value {
    json!({"adapter":"grok-peer-bridge","bridge_only":true,"published":true,
        "profile_id":"a".repeat(32),"guarded_setup":true,"items":[]})
}

#[test]
fn setup_requires_native_source_main_profile_and_explicit_capability() {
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
        let cmd = panel.act(&deck, Action::Show(Query::Bridge), now).unwrap();
        assert!(panel.receive(&deck, &reply(&cmd, bridge()), now).is_none());
        let allowed = runtime == Runtime::Native && !trial && !cfg!(feature = "bundled");
        assert_eq!(panel.setup_profile().is_some(), allowed);
        assert!(panel.act(&deck, Action::ConfirmSetup, now).is_none());
        assert_eq!(
            panel.act(&deck, Action::ReviewSetup, now).is_some(),
            allowed
        );
    }
    for (key, value) in [
        ("guarded_setup", Value::Null),
        ("guarded_setup", json!("true")),
        ("published", json!(false)),
        ("bridge_only", json!(false)),
        ("profile_id", json!("a".repeat(31))),
        ("adapter", json!("other")),
    ] {
        let mut row = bridge();
        row[key] = value;
        let (deck, mut panel) = status(now, row);
        assert!(panel.act(&deck, Action::ReviewSetup, now).is_none());
    }
}

#[cfg(not(feature = "bundled"))]
pub(crate) mod source {
    use super::*;

    pub(crate) fn offer(now: Instant) -> (Deck, Box<Panel>) {
        status(now, bridge())
    }

    pub(crate) fn preview(read: &Value, action: &str, previous: &str) -> Value {
        let root = if cfg!(windows) { "C:/Demo" } else { "/Demo" };
        reply(
            read,
            json!({"review":{"schema":"variant1.grok-setup.v1",
            "profile_id":"a".repeat(32),"previous_profile_id":previous,"action":action,
            "review_id":"d".repeat(48),"expires_in_ms":60000,
            "executable":format!("{root}/Grok 東京"),"executable_sha256":"f".repeat(64),
            "adapter_path":format!("{root}/adapter"),"bridge_executable":format!("{root}/bridge"),
            "discovery_dir":format!("{root}/peer registry")}}),
        )
    }

    fn reading(now: Instant) -> (Deck, Box<Panel>, Value) {
        let (deck, mut panel) = offer(now);
        let read = panel.act(&deck, Action::ReviewSetup, now).unwrap();
        assert_eq!(
            read,
            json!({"type":"peers:grok:setup","request_id":read["request_id"],"chat_id":"a","review":true})
        );
        assert!(!panel.saving());
        assert!(panel.act(&deck, Action::ConfirmSetup, now).is_none());
        (deck, panel, read)
    }

    fn confirm(now: Instant, action: &str, previous: &str) -> (Deck, Box<Panel>, Value) {
        let (deck, mut panel, read) = reading(now);
        let reply = preview(&read, action, previous);
        assert!(panel.receive(&deck, &reply, now).is_none());
        assert!(panel.act(&deck, Action::Confirm, now).is_none());
        let cmd = panel.act(&deck, Action::ConfirmSetup, now).unwrap();
        assert_ne!(read["request_id"], cmd["request_id"]);
        assert_eq!(
            cmd,
            json!({"type":"peers:grok:setup","request_id":cmd["request_id"],
            "chat_id":"a","confirmed":true,"review_id":"d".repeat(48),
            "expected_profile_id":"a".repeat(32),"replace_profile_id":previous})
        );
        assert!(panel.saving() && panel.setup_review().is_none());
        assert!(panel.act(&deck, Action::ConfirmSetup, now).is_none());
        (deck, panel, cmd)
    }

    fn success(cmd: &Value) -> Value {
        reply(
            cmd,
            json!({"adapter":"grok-peer-bridge","installed":true,
            "profile_id":"a".repeat(32),"viewer_chat_id":"a"}),
        )
    }

    #[test]
    fn approved_install_repair_or_switch_only_rereads_status_on_matching_receipt() {
        let now = Instant::now();
        for (action, previous) in [
            ("install", String::new()),
            ("repair", "a".repeat(32)),
            ("switch", "b".repeat(32)),
        ] {
            let (deck, mut panel, cmd) = confirm(now, action, &previous);
            let ack = success(&cmd);
            let mut stale = ack.clone();
            stale["request_id"] = "stale".into();
            assert!(panel.receive(&deck, &stale, now).is_none() && panel.saving());
            let refresh = panel.receive(&deck, &ack, now).unwrap();
            assert_eq!(refresh["type"], "peers:grok:status");
            assert_ne!(refresh["request_id"], cmd["request_id"]);
            assert!(panel.receive(&deck, &ack, now).is_none());
            assert!(
                panel
                    .receive(&deck, &reply(&refresh, bridge()), now)
                    .is_none()
            );
            assert!(panel.setup_profile().is_some() && panel.notice.contains("configured"));
        }
    }

    #[test]
    fn setup_discards_unverified_receipts_and_never_retries_ambiguous_changes() {
        let now = Instant::now();
        for (key, value) in [
            ("profile_id", json!("c".repeat(32))),
            ("viewer_chat_id", json!("b")),
            ("adapter", json!("other")),
            ("installed", json!(1)),
        ] {
            let (deck, mut panel, cmd) = confirm(now, "install", "");
            let mut ack = success(&cmd);
            ack["result"][key] = value;
            assert!(panel.receive(&deck, &ack, now).is_none());
            assert_eq!(panel.notice, setup::UNCERTAIN);
            assert!(panel.act(&deck, Action::ConfirmSetup, now).is_none());
        }
        let (deck, mut panel, cmd) = confirm(now, "install", "");
        panel.tick(&deck, now + Duration::from_secs(30));
        assert!(panel.saving());
        panel.tick(&deck, now + Duration::from_secs(40));
        assert!(panel.receive(&deck, &success(&cmd), now).is_none());
        assert_eq!(panel.notice, setup::UNCERTAIN);
    }

    #[test]
    fn only_an_explicit_refusal_can_report_that_setup_did_not_change() {
        let now = Instant::now();
        for (state, uncertain) in [("not_committed", false), ("unknown", true)] {
            let (deck, mut panel, cmd) = confirm(now, "repair", &"a".repeat(32));
            let mut refusal = reply(&cmd, Value::Null);
            refusal["ok"] = false.into();
            refusal["error"] = json!({"commit_state":state,"message":"unsafe diagnostic"});
            assert!(panel.receive(&deck, &refusal, now).is_none());
            assert_eq!(panel.notice == setup::UNCERTAIN, uncertain);
            assert!(!panel.notice.contains("unsafe diagnostic"));
            assert!(panel.act(&deck, Action::ConfirmSetup, now).is_none());
            assert!(panel.receive(&deck, &success(&cmd), now).is_none());
        }
    }

    #[test]
    fn malformed_or_partial_plans_cannot_be_confirmed() {
        let now = Instant::now();
        for (key, value) in [
            ("schema", json!("v2")),
            ("profile_id", json!("b".repeat(32))),
            ("previous_profile_id", json!("b".repeat(32))),
            ("action", json!("repair")),
            ("action", json!("switch")),
            ("action", json!("enable")),
            ("review_id", json!("D".repeat(48))),
            ("expires_in_ms", json!(60_001)),
            ("executable_sha256", json!("0".repeat(63))),
            ("additional_change", json!(true)),
            ("executable", json!("relative")),
            ("adapter_path", json!("/p/../foo")),
            ("bridge_executable", json!("/fake\ncli")),
            ("discovery_dir", json!("/demo\u{202e}txt")),
            ("discovery_dir", json!(format!("/{}", "é".repeat(2048)))),
        ] {
            let (deck, mut panel, cmd) = reading(now);
            let mut raw = preview(&cmd, "install", "");
            raw["result"]["review"][key] = value;
            assert!(panel.receive(&deck, &raw, now).is_none());
            assert!(
                panel.setup_review().is_none()
                    && panel.act(&deck, Action::ConfirmSetup, now).is_none(),
                "{key}"
            );
        }
    }

    #[test]
    fn no_reuse_after_dismissal_expiry_refresh_or_owner_change() {
        let now = Instant::now();
        for index in 0..5 {
            let (mut deck, mut panel, cmd) = reading(now);
            let reply = preview(&cmd, "install", "");
            panel.receive(&deck, &reply, now + Duration::from_secs(3));
            assert!(panel.setup_review().is_some());
            match index {
                0 => {
                    panel.act(&deck, Action::Cancel, now);
                }
                1 => {
                    panel.act(&deck, Action::Refresh, now);
                }
                2 => panel.tick(&deck, now + Duration::from_secs(60)),
                3 => deck.active = "other".into(),
                _ => {
                    deck.online(6);
                }
            }
            assert!(panel.receive(&deck, &reply, now).is_none());
            assert!(panel.act(&deck, Action::ConfirmSetup, now).is_none());
            assert!(panel.setup_review().is_none());
        }
    }
}
