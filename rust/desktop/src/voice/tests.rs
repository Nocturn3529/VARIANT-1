use super::*;

fn deck() -> Deck {
    let mut deck = Deck::default();
    deck.online(5);
    deck.active = "main".into();
    deck.chats.entry("main".into()).or_default().loaded = true;
    deck
}

fn provider(id: &str, endpoint: &str) -> Value {
    json!({"id":id,"name":id,"kind":if endpoint=="local" {"local"} else {"cloud"},
    "destination":endpoint,"available":true,"configured":true,"voices":["a","b"],"voice":"a"})
}

fn response(read: &Value) -> Value {
    json!({"type":"speech:settings","request_id":read["request_id"],"session_id":"main","ok":true,
        "revision":"af".repeat(32),"voice":{
            "tts":{"provider":"kokoro","enabled":false,"available":true,"voice":"a","speed":1.0,
                "providers":[provider("kokoro","local"),provider("edge","Microsoft Edge")]},
            "stt":{"provider":"local","available":true,
                "providers":[provider("local","local"),provider("openai","https://api.openai.com/v1")]}
        }
    })
}

fn ready(deck: &Deck, now: Instant) -> Box<Panel> {
    let (mut panel, read) = Panel::open(deck, now);
    assert_eq!(
        read,
        json!({"type":"speech:settings:get","session_id":"main","request_id":read["request_id"]})
    );
    panel.receive(deck, &response(&read), now);
    assert!(panel.state().is_some());
    panel
}

#[test]
fn a_review_can_save_only_one_exact_change_and_must_read_the_result() {
    let d = deck();
    let now = Instant::now();
    for (change, key, value) in [
        (Change::Auto(true), "auto_tts", json!(true)),
        (
            Change::Speaker("edge".into()),
            "tts_provider",
            json!("edge"),
        ),
        (
            Change::Transcriber("openai".into()),
            "stt_provider",
            json!("openai"),
        ),
        (Change::Voice("b".into()), "voice", json!("b")),
        (Change::Speed(1.5), "speed", json!(1.5)),
    ] {
        let mut p = ready(&d, now);
        assert!(p.confirm(&d, now).is_none());
        p.propose(change.clone());
        p.cancel();
        assert!(p.confirm(&d, now).is_none());
        p.propose(change);
        p.propose(Change::Speed(3.));
        let save = p.confirm(&d, now).unwrap();
        assert_eq!(
            save,
            json!({"type":"speech:settings:set","session_id":"main",
            "request_id":save["request_id"],"approved":true,"expected_revision":"af".repeat(32),
            "key":key,"value":value})
        );
        assert!(p.revision.is_empty() && p.state().is_none() && p.refresh(now).is_none());
        assert!(p.confirm(&d, now).is_none());
        let mut receipt = json!({"type":"speech:settings:saved","session_id":"other",
            "request_id":save["request_id"],"ok":true});
        assert!(p.receive(&d, &receipt, now).is_none() && p.busy());
        receipt["session_id"] = "main".into();
        let verify = p.receive(&d, &receipt, now).unwrap();
        assert_eq!(verify["type"], "speech:settings:get");
        assert_ne!(verify["request_id"], save["request_id"]);
        assert!(p.receive(&d, &receipt, now).is_none() && p.busy());
        let mut fresh = response(&verify);
        let voice = &mut fresh["voice"];
        match key {
            "auto_tts" => voice["tts"]["enabled"] = value,
            "tts_provider" => voice["tts"]["provider"] = value,
            "stt_provider" => voice["stt"]["provider"] = value,
            _ => voice["tts"][key] = value,
        }
        assert!(p.receive(&d, &fresh, now).is_none());
        assert!(p.state().is_some() && !p.busy());
        assert_eq!(p.notice, "Voice setting saved.");
    }
}

#[test]
fn empty_stale_or_unmatched_replies_never_confirm_a_write() {
    let d = deck();
    let now = Instant::now();
    for reason in ["error", "timeout", "lost", "other-id", "changed"] {
        let mut p = ready(&d, now);
        p.propose(Change::Speed(1.25));
        let save = p.confirm(&d, now).unwrap();
        let mut receipt = json!({"type":"speech:settings:saved","session_id":"main","ok":true,
            "request_id":save["request_id"]});
        match reason {
            "error" => {
                receipt["ok"] = false.into();
                receipt["error"] = "untrusted".into();
                assert!(p.receive(&d, &receipt, now).is_none());
                assert!(!p.notice.contains("untrusted"));
            }
            "lost" => assert!(p.failed(&save)),
            "changed" => {
                let read = p.receive(&d, &receipt, now).unwrap();
                assert!(p.receive(&d, &response(&read), now).is_none());
            }
            _ => {
                if reason == "other-id" {
                    receipt["request_id"] = "other".into();
                    assert!(p.receive(&d, &receipt, now).is_none() && p.busy());
                }
                p.tick(&d, now + TIMEOUT);
                assert!(p.receive(&d, &receipt, now + TIMEOUT).is_none());
            }
        }
        assert_eq!(p.notice, UNCONFIRMED);
        assert!(p.confirm(&d, now).is_none());
        assert_eq!(p.refresh(now).unwrap()["type"], "speech:settings:get");
    }
}

#[test]
fn a_different_connection_chat_or_expired_review_cannot_write() {
    for reason in ["switch", "offline", "reconnect", "expiry", "refresh"] {
        let mut d = deck();
        let mut now = Instant::now();
        let mut panel = ready(&d, now);
        panel.propose(Change::Auto(true));
        match reason {
            "switch" => d.active = "second".into(),
            "offline" => d.offline(),
            "reconnect" => {
                d.online(9);
            }
            "refresh" => {
                panel.refresh(now).unwrap();
            }
            _ => now += REVIEW_WINDOW,
        }
        assert!(panel.confirm(&d, now).is_none());
        assert!(panel.revision.is_empty() && panel.review().is_none());
    }
}

#[test]
fn unusable_choices_cannot_be_enabled_but_can_always_be_silenced() {
    let mut data = response(&Value::Null);
    data["voice"]["tts"]["providers"][0]["available"] = false.into();
    data["voice"]["tts"]["available"] = false.into();
    let state = Settings::parse(&data["voice"]).unwrap();
    for change in [
        Change::Auto(true),
        Change::Voice("a".into()),
        Change::Voice("b".into()),
        Change::Speed(f64::NAN),
        Change::Speed(4.1),
        Change::Speed(0.24),
        Change::Speed(1.),
        Change::Speaker("unknown".into()),
        Change::Transcriber("edge".into()),
    ] {
        assert!(!change.allowed(&state));
    }
    data["voice"]["tts"]["enabled"] = true.into();
    let state = Settings::parse(&data["voice"]).unwrap();
    assert!(Change::Auto(false).allowed(&state));
    assert!(Change::Speed(0.25).allowed(&state) && Change::Speed(4.).allowed(&state));
}

#[test]
fn untrusted_metadata_cannot_be_shown_or_saved() {
    let d = deck();
    let now = Instant::now();
    for (pointer, value) in [
        ("/revision", json!("FA".repeat(32))),
        ("/voice/tts/providers/0/voice", json!("hidden\u{202e}")),
        ("/voice/tts/providers/1/name", json!("a\nb")),
        ("/voice/tts/providers/1", provider("kokoro", "local")),
        (
            "/voice/stt/providers/1/destination",
            json!("https://api.openai.com.example/v1"),
        ),
        (
            "/voice/stt/providers/1/destination",
            json!("http://127.0.0.1/../v1"),
        ),
        (
            "/voice/stt/providers/1/destination",
            json!("http://127.0.0.1/v1?key=hidden"),
        ),
        (
            "/voice/stt/providers/1/destination",
            json!("http://a@127.0.0.1/v1"),
        ),
        ("/voice/stt/providers/1/destination", json!("local")),
        ("/voice/tts/available", json!(false)),
    ] {
        let (mut panel, query) = Panel::open(&d, now);
        let mut data = response(&query);
        *data.pointer_mut(pointer).unwrap() = value;
        panel.receive(&d, &data, now);
        assert!(panel.state().is_none() && panel.revision.is_empty());
    }
    assert!(local_endpoint("http://[::1]:8877/v1"));
    assert!(local_endpoint("http://127.0.0.1:6655"));
}
