use super::*;

fn deck() -> Deck {
    let mut deck = Deck::default();
    deck.online(3);
    deck.active = "a".into();
    deck.ingest(json!({"type":"chat:session","session":{"id":"a","messages":[]}}));
    deck
}

fn review() -> Value {
    json!({"schema":"variant1.local-attachment.v1","review_id":"b".repeat(48),"runtime_id":"openai_compatible",
        "endpoint":"http://127.0.0.1:6747/v1","model":"lab/example:8b","context_size":8192,"expires_in_ms":30000})
}

fn route() -> Value {
    json!({"mode":"local","provider":"local","model":"lab/example:8b"})
}

fn snapshot(query: &Value, attached: bool) -> Value {
    json!({"type":"inference:attachment","operation":"get","chat_id":"a","request_id":query["request_id"],
      "ok":true,"available":true,"attached":attached,"review":review(),"route":if attached{route()}else{Value::Null}})
}

pub(crate) fn offer(now: Instant, attached: bool) -> (Deck, Box<Panel>) {
    let deck = deck();
    let (mut p, read) = Panel::open(&deck, now).unwrap();
    assert_eq!(
        read,
        json!({"type":"inference:attachment:get","request_id":read["request_id"],"chat_id":"a"})
    );
    assert!(!p.receive(&deck, &snapshot(&read, attached), now));
    assert!(matches!(
        p.stage,
        Stage::Offer {
            confirming: false,
            ..
        }
    ));
    (deck, p)
}

fn pending(now: Instant, attached: bool) -> (Deck, Box<Panel>, Value) {
    let (deck, mut panel) = offer(now, attached);
    assert!(panel.act(&deck, Action::Confirm, now).is_none());
    assert!(panel.act(&deck, Action::Review, now).is_none() && panel.reviewing());
    let action = panel.act(&deck, Action::Confirm, now).unwrap();
    let operation = if attached { "disconnect" } else { "connect" };
    assert_eq!(
        action,
        json!({"type":format!("inference:attachment:{operation}"),"chat_id":"a","request_id":action["request_id"],
        "confirmed":true,"review":review()})
    );
    assert!(
        panel.saving()
            && panel.act(&deck, Action::Confirm, now).is_none()
            && panel.act(&deck, Action::Refresh, now).is_none()
    );
    let ack = json!({"type":"inference:attachment","operation":operation,"chat_id":"a","request_id":action["request_id"],
        "ok":true,"available":true,"attached":!attached,"route":route()});
    (deck, panel, ack)
}

#[test]
fn local_connection_changes_once_and_preserves_the_route_after_disconnect() {
    let now = Instant::now();
    for attached in [true, false] {
        let (deck, mut p, ack) = pending(now, attached);
        let mut unrelated = ack.clone();
        unrelated["request_id"] = "other".into();
        assert!(!p.receive(&deck, &unrelated, now) && p.saving());
        assert!(p.receive(&deck, &ack, now));
        assert!(matches!(p.stage,Stage::Saved{attached:current} if current!=attached));
        assert!(!p.receive(&deck, &ack, now));
        assert!(p.act(&deck, Action::Review, now).is_none() && !p.reviewing());
        let next = p.act(&deck, Action::Refresh, now).unwrap();
        assert_eq!(next["type"], "inference:attachment:get");
        assert_ne!(next["request_id"], ack["request_id"]);
        assert!(!p.receive(&deck, &ack, now));
        assert!(!p.receive(&deck, &snapshot(&next, !attached), now));
        assert!(matches!(p.stage,Stage::Offer{attached:current,..} if current!=attached));
    }
}

#[test]
fn only_exact_loopback_settings_and_a_complete_review_can_be_confirmed() {
    let now = Instant::now();
    let deck = deck();
    for (path, value) in [
        ("/review/runtime_id", json!("llamacpp")),
        ("/review/endpoint", json!("http://localhost:6747/v1")),
        (
            "/review/endpoint",
            json!("http://127.0.0.1:6747@wrong.example/v1"),
        ),
        ("/review/endpoint", json!("http://127.0.0.1:6747/v1/")),
        ("/review/endpoint", json!("http://127.0.0.1:06747/v1")),
        ("/review/endpoint", json!("http://127.0.0.1:0/v1")),
        ("/review/endpoint", json!("http://127.0.0.1:65536/v1")),
        ("/review/endpoint", json!("http://127.0.0.1:1234/v1?q=x")),
        ("/review/context_size", json!(2047)),
        ("/review/context_size", json!(1048577)),
        ("/review/review_id", json!("A".repeat(48))),
        ("/review/expires_in_ms", json!(30100)),
        ("/review/model", json!("bad//path")),
        ("/review/model", json!("a:../b")),
        ("/review/model", json!("bad key")),
        ("/review/model", json!("a".repeat(257))),
        ("/review/model", json!("a:")),
        ("/chat_id", json!("b")),
        ("/available", json!(false)),
        ("/attached", json!(true)),
        ("/operation", json!("connect")),
    ] {
        let (mut p, cmd) = Panel::open(&deck, now).unwrap();
        let mut msg = snapshot(&cmd, false);
        *msg.pointer_mut(path).unwrap() = value;
        assert!(!p.receive(&deck, &msg, now));
        assert!(matches!(p.stage, Stage::Notice(READ_ERROR)), "{path}");
        assert!(p.act(&deck, Action::Confirm, now).is_none());
    }
    let (mut p, read) = Panel::open(&deck, now).unwrap();
    let mut body = snapshot(&read, false);
    body["review"]["key"] = "forbidden".into();
    p.receive(&deck, &body, now);
    assert!(matches!(p.stage, Stage::Notice(READ_ERROR)));
}

#[test]
fn unconfigured_profiles_only_show_an_unavailable_state() {
    let deck = deck();
    let now = Instant::now();
    let (mut p, read) = Panel::open(&deck, now).unwrap();
    let body = json!({"type":"inference:attachment","operation":"get","chat_id":"a","request_id":read["request_id"],
      "ok":true,"available":false,"attached":false,"route":null});
    assert!(!p.receive(&deck, &body, now));
    assert!(matches!(p.stage, Stage::Unavailable(UNAVAILABLE)));
    assert!(p.act(&deck, Action::Review, now).is_none() && !p.reviewing());
}

#[test]
fn only_correlated_unavailable_reads_show_a_known_server_hint() {
    let deck = deck();
    let now = Instant::now();
    for (code, fragment) in [
        (json!("local_mode_required"), "local mode"),
        (json!("runtime_not_selected"), "server runtime"),
        (json!("model_required"), "exact model ID"),
        (json!("context_size_invalid"), "2,048 to 1,048,576"),
        (json!("endpoint_invalid"), "http://127.0.0.1:PORT"),
        (json!("anonymous_only"), "without an API key"),
        (json!("unsupported_settings"), "supports this model"),
        (json!("private.invalid"), UNAVAILABLE),
        (json!({"reason":"anonymous_only"}), UNAVAILABLE),
        (Value::Null, UNAVAILABLE),
    ] {
        let (mut panel, read) = Panel::open(&deck, now).unwrap();
        let mut msg = json!({"type":"inference:attachment","operation":"get","chat_id":"a","request_id":"other",
            "ok":true,"available":false,"attached":false,"route":null,"unavailable_reason":code});
        assert!(!panel.receive(&deck, &msg, now));
        assert!(matches!(panel.stage, Stage::Reading));
        msg["request_id"] = read["request_id"].clone();
        assert!(!panel.receive(&deck, &msg, now));
        assert!(matches!(panel.stage, Stage::Unavailable(hint) if hint.contains(fragment)));
        assert!(!panel.watching() && !panel.reviewing());
        assert!(panel.act(&deck, Action::Confirm, now).is_none());
        let refresh = panel.act(&deck, Action::Refresh, now).unwrap();
        assert_ne!(refresh["request_id"], msg["request_id"]);
        assert!(matches!(panel.stage, Stage::Reading));
        assert!(!panel.receive(&deck, &msg, now));
        assert!(matches!(panel.stage, Stage::Reading));
        msg["request_id"] = refresh["request_id"].clone();
        msg["ok"] = false.into();
        msg["retryable"] = false.into();
        assert!(!panel.receive(&deck, &msg, now));
        assert!(matches!(panel.stage, Stage::Notice(READ_ERROR)));
    }
}

#[test]
fn navigation_cancellation_or_changed_model_cannot_reuse_consent() {
    let now = Instant::now();
    for i in 0..5 {
        let (mut deck, mut p) = offer(now, false);
        p.act(&deck, Action::Review, now);
        assert!(p.reviewing());
        match i {
            0 => {
                p.act(&deck, Action::Cancel, now);
            }
            1 => {
                deck.online(9);
            }
            2 => deck.active = "b".into(),
            3 => p.tick(&deck, now + Duration::from_secs(30)),
            _ => deck.chats.get_mut("a").unwrap().route = route(),
        }
        assert!(p.act(&deck, Action::Confirm, now).is_none() && !p.reviewing());
    }
}

#[test]
fn late_rejected_or_ambiguous_outcomes_require_a_fresh_review() {
    let now = Instant::now();
    for (path, value) in [
        ("/operation", json!("disconnect")),
        ("/attached", json!(false)),
        ("/route/provider", json!("other")),
        ("/route/model", json!("wrong-model")),
        ("/chat_id", json!("b")),
        ("/route", Value::Null),
        ("/available", json!(false)),
    ] {
        let (deck, mut p, mut ack) = pending(now, false);
        *ack.pointer_mut(path).unwrap() = value;
        assert!(!p.receive(&deck, &ack, now));
        assert!(matches!(p.stage, Stage::Notice(UNKNOWN)));
        assert_eq!(p.take_uncertainty(), Some(UNKNOWN));
        assert_eq!(p.take_uncertainty(), None);
        assert!(p.act(&deck, Action::Confirm, now).is_none());
    }
    let (deck, mut p, ack) = pending(now, true);
    assert!(!p.receive(&deck, &ack, now + Duration::from_secs(16)));
    assert!(matches!(p.stage, Stage::Notice(UNKNOWN)));
    let (deck, mut p, mut ack) = pending(now, false);
    ack["ok"] = false.into();
    ack["retryable"] = false.into();
    ack["error"] = "untrusted".into();
    assert!(!p.receive(&deck, &ack, now));
    assert!(matches!(p.stage,Stage::Notice(note) if !note.contains("untrusted")));
    assert!(p.act(&deck, Action::Confirm, now).is_none());
}
