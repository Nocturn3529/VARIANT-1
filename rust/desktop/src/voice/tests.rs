use super::*;

pub(super) fn deck() -> Deck {
    let mut deck = Deck::default();
    deck.online(5);
    deck.active = "main".into();
    deck.chats.entry("main".into()).or_default().loaded = true;
    deck
}

pub(super) fn provider(id: &str, endpoint: &str) -> Value {
    json!({"id":id,"name":id,"kind":if endpoint=="local" {"local"} else {"cloud"},
    "destination":endpoint,"available":true,"configured":true,"voices":["a","b"],"voice":"a"})
}

pub(super) fn response(read: &Value) -> Value {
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

#[cfg(target_os = "macos")]
mod dictation {
    use super::*;
    use crate::voice::dictation::{Dictation, Phase};
    use base64::{Engine, engine::general_purpose::STANDARD};

    fn reviewed(d: &Deck, now: Instant) -> Dictation {
        let (mut p, read) = Dictation::open(d, now);
        p.start(d, now);
        assert!(matches!(p.phase, Phase::Loading));
        p.receive(d, &mut response(&read), now);
        assert!(matches!(p.phase, Phase::Ready));
        assert!(p.transcribe(d, now).is_none());
        p.start(d, now);
        assert!(matches!(p.phase, Phase::Recording(_)));
        assert!(p.transcribe(d, now).is_none());
        p.stop();
        assert!(matches!(p.phase, Phase::Review(_)));
        p
    }

    fn result(request: &Value) -> Value {
        json!({"type":"transcript","session_id":"main","request_id":request["request_id"],"text":" 東京 "})
    }

    #[test]
    fn reviewed_clip_is_one_pcm_wav_and_insertion_is_an_independent_one_time_action() {
        let mut d = deck();
        let now = Instant::now();
        d.chats.get_mut("main").unwrap().draft = "Existing".into();
        let mut p = reviewed(&d, now);
        let mut send = p.transcribe(&d, now).unwrap();
        let wav = STANDARD
            .decode(
                send.as_object_mut()
                    .unwrap()
                    .remove("audio")
                    .unwrap()
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(&wav[..12], b"RIFF\x24\x7d\x00\x00WAVE");
        assert_eq!(&wav[12..24], b"fmt \x10\x00\x00\x00\x01\x00\x01\x00");
        assert_eq!(
            &wav[24..36],
            b"\x80\x3e\x00\x00\x00\x7d\x00\x00\x02\x00\x10\x00"
        );
        assert_eq!(&wav[36..44], b"data\x00\x7d\x00\x00");
        assert_eq!(wav[44..], vec![0; 32_000]);
        assert_eq!(
            send,
            json!({"type":"voice:transcribe","approved":true,"session_id":"main","request_id":send["request_id"],"expected_revision":"af".repeat(32)})
        );
        assert!(p.transcribe(&d, now).is_none());
        assert!(!p.insert(&mut d));
        for key in ["session_id", "request_id", "type"] {
            let mut wrong = result(&send);
            wrong[key] = json!("other");
            p.receive(&d, &mut wrong, now);
            assert!(matches!(p.phase, Phase::Pending { .. }));
        }
        p.receive(&d, &mut result(&send), now);
        assert_eq!(d.current().unwrap().draft, "Existing");
        assert!(p.insert(&mut d));
        p.receive(&d, &mut result(&send), now);
        assert!(!p.insert(&mut d));
        let current = d.current().unwrap();
        assert_eq!(current.draft, "Existing 東京");
        assert!(current.pending.is_none());
    }

    #[test]
    fn changed_chat_cancel_and_timeout_address_only_the_original_request() {
        let now = Instant::now();
        for reason in ["switch", "cancel", "timeout", "disconnect"] {
            let mut d = deck();
            let mut p = reviewed(&d, now);
            let send = p.transcribe(&d, now).unwrap();
            let cancel = match reason {
                "switch" => {
                    d.active = "other".into();
                    p.tick(&d, now)
                }
                "disconnect" => {
                    d.offline();
                    p.tick(&d, now)
                }
                "timeout" => p.tick(&d, now + Duration::from_secs(120)),
                _ => p.cancel(&d),
            };
            if reason == "disconnect" {
                assert!(cancel.is_none());
            } else {
                assert_eq!(
                    cancel,
                    Some(
                        json!({"type":"voice:transcribe:cancel","session_id":"main","request_id":send["request_id"]})
                    )
                );
            }
            d.active = "main".into();
            assert!(p.cancel(&d).is_none());
            p.receive(&d, &mut result(&send), now);
            assert!(!p.insert(&mut d));
            assert!(d.chats["main"].draft.is_empty());
        }
    }

    #[test]
    fn unavailable_expired_and_rebound_reviews_cannot_send() {
        let mut d = deck();
        let now = Instant::now();
        let (mut p, read) = Dictation::open(&d, now);
        let mut unavailable = response(&read);
        unavailable["voice"]["stt"]["providers"][0]["available"] = false.into();
        unavailable["voice"]["stt"]["available"] = false.into();
        p.receive(&d, &mut unavailable, now);
        p.start(&d, now);
        assert!(matches!(p.phase, Phase::Failed(_)));
        let mut p = reviewed(&d, now);
        assert!(p.cancel(&d).is_none());
        assert!(p.transcribe(&d, now).is_none());
        let mut p = reviewed(&d, now);
        assert!(p.transcribe(&d, now + REVIEW_WINDOW).is_none());
        assert!(matches!(p.phase, Phase::Failed(_)));
        let mut p = reviewed(&d, now);
        d.epoch += 1;
        assert!(p.transcribe(&d, now).is_none());
        assert!(p.tick(&d, now).is_none());
        assert!(matches!(p.phase, Phase::Failed(_)));
    }

    #[test]
    fn recordings_stop_at_two_minutes_and_need_review_even_at_the_limit() {
        let d = deck();
        let now = Instant::now();
        let (mut p, read) = Dictation::open(&d, now);
        p.receive(&d, &mut response(&read), now);
        p.start(&d, now);
        assert!(p.tick(&d, now + Duration::from_secs(119)).is_none());
        assert!(matches!(p.phase, Phase::Recording(_)));
        assert!(p.tick(&d, now + Duration::from_secs(120)).is_none());
        assert!(matches!(p.phase, Phase::Review(_)));
        assert!(p.cancel(&d).is_none());
    }

    #[test]
    fn malformed_cancelled_late_or_failed_results_never_enter_a_draft() {
        let mut d = deck();
        let now = Instant::now();
        for (key, value) in [
            ("cancelled", json!(true)),
            ("error", json!("failure")),
            ("text", json!(null)),
            ("text", json!(" \n")),
            ("text", json!("a\u{0}b")),
            ("text", json!("z".repeat(100_001))),
            ("late", json!(true)),
        ] {
            let mut p = reviewed(&d, now);
            let send = p.transcribe(&d, now).unwrap();
            let mut msg = result(&send);
            msg[key] = value;
            let elapsed = if key == "late" {
                Duration::from_secs(120)
            } else {
                Duration::ZERO
            };
            p.receive(&d, &mut msg, now + elapsed);
            assert!(matches!(p.phase, Phase::Failed(_)));
            assert!(!p.insert(&mut d));
            assert!(d.current().unwrap().draft.is_empty());
        }
    }
}

fn open_editor(deck: &Deck, now: Instant) -> (Box<Panel>, Value) {
    let (mut panel, request) = Panel::open(deck, now);
    let mut first = response(&request);
    first["voice"]["provider_options"] = true.into();
    panel.receive(deck, &first, now);
    let target = options::Target {
        capability: credentials::Capability::Tts,
        provider: "kokoro".into(),
    };
    let query = panel.edit_provider(Some(target), now).unwrap();
    assert_eq!(
        query["editor"],
        json!({"capability":"tts","provider":"kokoro"})
    );
    let mut edit = response(&query);
    edit["voice"]["provider_options"] = true.into();
    edit["voice"]["editor"] = json!({"provider":"kokoro","capability":"tts","fields":{"voice":"a","base_url":"","model":"kokoro"}});
    panel.receive(deck, &edit, now);
    (panel, edit)
}

#[test]
fn provider_changes_require_the_exact_editor_review_and_verified_readback() {
    let now = Instant::now();
    let d = deck();
    for matches in [true, false] {
        let (mut p, mut response) = open_editor(&d, now);
        let draft = p.draft.as_mut().unwrap();
        draft.fields.insert("voice".into(), "custom_name".into());
        draft.fields.insert("model".into(), "other/model".into());
        let delta = p
            .draft
            .as_ref()
            .unwrap()
            .changed(p.state().unwrap())
            .unwrap();
        p.propose(Change::Options(delta.clone()));
        p.cancel();
        assert!(p.confirm(&d, now).is_none());
        assert_eq!(p.draft.as_ref().unwrap().fields["voice"], "custom_name");
        p.propose(Change::Options(delta));
        let save = p.confirm(&d, now).unwrap();
        assert_eq!(save["key"], "tts_options");
        assert_eq!(
            save["value"],
            json!({"provider":"kokoro","fields":{"voice":"custom_name","model":"other/model"}})
        );
        assert!(p.confirm(&d, now).is_none());
        assert!(p.draft.is_none());
        let read=p.receive(&d,&json!({"type":"speech:settings:saved","session_id":"main","request_id":save["request_id"],"ok":true}),now).unwrap();
        assert_eq!(
            read["editor"],
            json!({"capability":"tts","provider":"kokoro"})
        );
        response["request_id"] = read["request_id"].clone();
        response["voice"]["editor"]["fields"]["model"] = "other/model".into();
        if matches {
            response["voice"]["editor"]["fields"]["voice"] = "custom_name".into();
            response["voice"]["tts"]["providers"][0]["voice"] = "custom_name".into();
            response["voice"]["tts"]["voice"] = "custom_name".into();
        }
        p.receive(&d, &response, now);
        assert_eq!(
            p.notice,
            if matches {
                "Voice setting saved."
            } else {
                UNCONFIRMED
            }
        );
    }
}

#[test]
fn provider_review_rejects_a_change_to_an_unoffered_field() {
    let now = Instant::now();
    let d = deck();
    let (mut panel, _) = open_editor(&d, now);
    let before = panel.state.as_mut().unwrap().editor.as_mut().unwrap();
    before.fields.remove("model");
    let mut change = before.clone();
    change.fields.clear();
    change.fields.insert("voice".into(), "custom".into());
    assert!(change.allowed(panel.state().unwrap()));
    change.fields.insert("model".into(), "new-model".into());
    panel.propose(Change::Options(change));
    assert!(panel.review().is_none());
    assert!(panel.confirm(&d, now).is_none());
}

#[test]
fn mismatched_or_unsafe_edits_cannot_select_providers_send_audio_or_change_secrets() {
    let now = Instant::now();
    let mut d = deck();
    let (mut p, _) = open_editor(&d, now);
    for (field, value) in [
        ("voice", "../evil"),
        ("voice", "\n"),
        ("api_key", "fake"),
        ("ref_audio", "file.wav"),
        ("model", ".."),
        ("base_url", "https://example.invalid"),
        ("base_url", "http://user@127.0.0.1"),
        ("base_url", "http://127.0.0.1/v1?key=secret"),
    ] {
        let mut edit = p.draft.clone().unwrap();
        edit.fields.insert(field.into(), value.into());
        p.propose(Change::Options(edit.changed(p.state().unwrap()).unwrap()));
        assert!(p.confirm(&d, now).is_none());
    }
    p.propose(Change::Speaker("edge".into()));
    assert!(p.confirm(&d, now).is_none());
    let mut edit = p.draft.clone().unwrap();
    edit.fields
        .insert("base_url".into(), "http://127.0.0.1:8880/v1".into());
    let delta = edit.changed(p.state().unwrap()).unwrap();
    p.state.as_mut().unwrap().tts.enabled = true;
    assert!(!delta.allowed(p.state().unwrap()));
    p.state.as_mut().unwrap().tts.enabled = false;
    p.propose(Change::Options(delta));
    assert!(p.review().is_some());
    d.active = "other".into();
    assert!(p.confirm(&d, now).is_none());
    assert!(p.state().is_none() && p.draft.is_none());
}
