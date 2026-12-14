use super::*;
use crate::voice::tests::{deck, provider, response};
use base64::{Engine, engine::general_purpose::STANDARD};

fn config() -> Deck {
    let mut d = deck();
    d.speech_sample = true;
    d
}

fn sample(id: &str, dest: &str, key: &str) -> Value {
    json!({"schema":"variant1.speech-sample.v1","text":"Hello from VARIANT-1.","provider":id,
        "voice":"a","speed":1,"destination":dest,"credential":key})
}

fn ready(d: &Deck, now: Instant, change: impl FnOnce(&mut Value)) -> Box<Panel> {
    let (mut p, cmd) = Panel::open(d, now);
    let mut msg = response(&cmd);
    msg["voice"]["sample"] = sample("kokoro", "local", "none");
    change(&mut msg["voice"]);
    assert!(p.receive(d, &msg, now).is_none());
    p
}

fn request(d: &Deck, now: Instant, approved: bool) -> (Box<Panel>, Value) {
    let mut p = ready(d, now, |_| {});
    assert!(p.decide_sample(d, approved, now).is_none());
    p.review_sample(d, now);
    assert!(p.refresh(now).is_none());
    let cmd = p.decide_sample(d, approved, now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"speech:sample","session_id":"main","request_id":cmd["request_id"],
        "expected_revision":"af".repeat(32),"approved":approved,"sample":sample("kokoro","local","none")})
    );
    assert!(p.decide_sample(d, !approved, now).is_none());
    (p, cmd)
}

fn reply(cmd: &Value, status: &str) -> Value {
    let mut msg = json!({"type":"speech:sampled","ok":true,"session_id":"main","request_id":cmd["request_id"],
        "expected_revision":cmd["expected_revision"],"status":status});
    if status == "ready" {
        msg["audio"] = STANDARD.encode(b"RIFF1234WAVEtest").into();
        msg["mime_type"] = "audio/wav".into();
    }
    msg
}

#[test]
fn settings_and_review_pin_voice_address_credential_and_speed() {
    let mut d = config();
    d.chats.get_mut("main").unwrap().draft = "private draft".into();
    let now = Instant::now();
    for (id, dest, key) in [
        ("kokoro", "local", "none"),
        ("kokoro", "http://[::1]:3456/api/v1", "none"),
        ("piper", "local", "none"),
        ("mistral", "https://api.mistral.ai/v1", "dedicated"),
        ("openai", "http://127.0.0.1:4400/v1", "dedicated"),
        ("elevenlabs", "https://api.elevenlabs.io", "dedicated"),
    ] {
        let expected = sample(id, dest, key);
        let mut p = ready(&d, now, |m| {
            m["tts"]["provider"] = id.into();
            m["tts"]["providers"] = json!([provider(id, dest)]);
            m["sample"] = expected.clone();
        });
        assert!(p.sample_available(&d));
        p.review_sample(&d, now);
        let cmd = p.decide_sample(&d, true, now).unwrap();
        assert_eq!(cmd["sample"], expected);
        assert_eq!(cmd.as_object().unwrap().len(), 6);
        assert!(!cmd.to_string().contains("private draft"));
    }
    assert_eq!(d.current().unwrap().draft, "private draft");
}

#[test]
fn decline_consumes_the_revision_without_playback_or_refresh() {
    let now = Instant::now();
    let d = config();
    let (mut p, cmd) = request(&d, now, false);
    assert!(p.stop_sample(&d, now).is_none());
    p.sampled(&d, &reply(&cmd, "declined"), now);
    assert_eq!(p.notice, DECLINED);
    assert!(p.revision.is_empty());
    assert!(!p.sample_available(&d));
    assert_eq!(p.refresh(now).unwrap()["type"], "speech:settings:get");
    assert_ne!(p.request, cmd["request_id"]);
}

#[test]
fn invalid_sample_declarations_preserve_ordinary_voice_settings() {
    let now = Instant::now();
    let d = config();
    for (field, value) in [
        ("provider", json!("piper")),
        ("voice", json!("other")),
        ("text", json!("custom")),
        ("credential", json!("shared")),
        ("speed", json!(1.25)),
        ("destination", json!("http://localhost:3080")),
        ("schema", json!("old")),
        ("reference_audio", json!("extra")),
    ] {
        let mut p = ready(&d, now, |m| m["sample"][field] = value);
        assert!(p.state().is_some());
        assert!(!p.sample_available(&d));
        p.review_sample(&d, now);
        assert!(p.decide_sample(&d, true, now).is_none());
    }
    for (id, dest, key) in [
        ("edge", "Microsoft Edge", "none"),
        ("neutts", "local", "none"),
        ("kittentts", "local", "none"),
        ("piper", "local", "dedicated"),
        ("kokoro", "http://127.0.0.1:2222", "dedicated"),
        ("openai", "https://api.openai.com/v1", "shared"),
        ("openai", "https://api.openai.com/v1", "none"),
    ] {
        let p = ready(&d, now, |m| {
            m["tts"]["providers"] = json!([provider(id, dest)]);
            m["tts"]["provider"] = id.into();
            m["sample"] = sample(id, dest, key);
        });
        assert!(!p.sample_available(&d));
    }
    let p = ready(&d, now, |m| m["tts"]["providers"][0]["voice"] = "b".into());
    assert!(!p.sample_available(&d));
    let mut old = deck();
    let p = ready(&old, now, |_| {});
    old.speech_sample = true;
    assert!(!p.sample_available(&old));
}

#[test]
fn stop_uses_the_original_request_and_cannot_accept_late_audio() {
    let now = Instant::now();
    let d = config();
    for status in ["cancelled", "ready"] {
        let (mut p, cmd) = request(&d, now, true);
        let stop = p.stop_sample(&d, now).unwrap();
        assert_eq!(
            stop,
            json!({"type":"speech:sample:cancel","session_id":"main",
            "request_id":cmd["request_id"],"expected_revision":cmd["expected_revision"]})
        );
        assert!(p.stop_sample(&d, now).is_none());
        p.sampled(&d, &reply(&cmd, status), now);
        p.sampled(&d, &reply(&cmd, "ready"), now);
        p.play_sample(&d, now);
        assert!(p.sample_step().is_none());
        assert_eq!(p.notice, CANCELLED);
    }
}

#[test]
fn play_once_from_memory_then_stop_locally() {
    let now = Instant::now();
    let d = config();
    for mp3 in [false, true] {
        let (mut p, cmd) = request(&d, now, true);
        let mut msg = reply(&cmd, "ready");
        if mp3 {
            msg["mime_type"] = "audio/mpeg".into();
            msg["audio"] = STANDARD.encode(b"ID3synthetic").into();
        }
        let mut stale = msg.clone();
        stale["request_id"] = "old".into();
        p.sampled(&d, &stale, now);
        assert!(matches!(p.sample_step(), Some(Step::Waiting { .. })));
        p.sampled(&d, &msg, now);
        assert!(matches!(p.sample_step(), Some(Step::Ready(_))));
        p.play_sample(&d, now);
        assert!(matches!(p.sample_step(), Some(Step::Playing(_))));
        assert!(p.stop_sample(&d, now).is_none());
        p.sampled(&d, &msg, now);
        assert!(p.sample_step().is_none());
        assert_eq!(p.notice, STOPPED);
    }
}

#[test]
fn decoded_size_limit_includes_the_last_padded_block() {
    let mut bytes = b"RIFF1234WAVE".to_vec();
    bytes.resize(4 << 20, 0);
    let mut data = json!({"mime_type":"audio/wav","audio":STANDARD.encode(&bytes)});
    assert_eq!(decode_sample(&data).unwrap().len(), 4 << 20);
    bytes.push(0);
    data["audio"] = STANDARD.encode(bytes).into();
    assert!(decode_sample(&data).is_none());
}

#[test]
fn changed_settings_or_expired_reviews_cannot_be_used() {
    let d = config();
    let now = Instant::now();
    let mut p = ready(&d, now, |_| {});
    p.speed = 1.25;
    assert!(!p.sample_available(&d));
    p.speed = 1.;
    p.review_sample(&d, now);
    assert!(
        p.decide_sample(&d, true, now + super::super::REVIEW_WINDOW)
            .is_none()
    );
    let mut p = ready(&d, now, |_| {});
    p.review_sample(&d, now);
    p.drop_sample();
    assert!(p.decide_sample(&d, true, now).is_none());
    let (mut p, cmd) = request(&d, now, true);
    p.sampled(&d, &reply(&cmd, "ready"), now);
    p.play_sample(&d, now);
    p.drop_sample();
    assert!(p.sample_step().is_none());
}

#[test]
fn reject_malformed_audio_unmatched_reads_and_stale_owners() {
    let now = Instant::now();
    for (field, value) in [
        ("session_id", json!("other")),
        ("expected_revision", json!("cc".repeat(32))),
        ("mime_type", json!("audio/mpeg")),
        ("mime_type", json!("text/html")),
        ("audio", json!("not base64")),
        ("unknown", json!("extra")),
        ("ok", json!(false)),
        ("type", json!("speak")),
        ("status", json!("declined")),
    ] {
        let d = config();
        let (mut p, cmd) = request(&d, now, true);
        let mut msg = reply(&cmd, "ready");
        msg[field] = value;
        p.sampled(&d, &msg, now);
        assert!(p.sample_step().is_none());
        assert_eq!(p.notice, UNAVAILABLE);
    }
    for i in 0..8 {
        let mut d = config();
        let (mut p, cmd) = request(&d, now, true);
        let played = reply(&cmd, "ready");
        match i {
            0 => d.active = "next".into(),
            1 => d.epoch += 1,
            2 => d.speech_sample = false,
            3 => p.drop_sample(),
            4 => assert!(p.failed(&cmd)),
            5 => {
                p.tick(&d, now + TIMEOUT);
            }
            6 => d.offline(),
            _ => {
                p.sampled(&d, &played, now);
                p.drop_sample();
            }
        }
        p.sampled(&d, &played, now);
        p.play_sample(&d, now);
        assert!(p.sample_step().is_none() && p.revision.is_empty());
    }
}
