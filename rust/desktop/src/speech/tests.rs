use super::*;
use crate::deck::{Deck, Summary};
use base64::{Engine, engine::general_purpose::STANDARD};

fn status(cmd: &Value, enabled: bool) -> Value {
    json!({"type":"config","request_id":cmd["request_id"],"voice":{"tts":{
        "provider":"kokoro","available":true,"enabled":enabled,"config_key":"b".repeat(64)
    }}})
}
fn ready(now: Instant) -> (Speech, Deck) {
    let mut deck = Deck::default();
    deck.online(5);
    deck.active = "a".into();
    deck.sessions.push(Summary {
        id: "a".into(),
        ..Default::default()
    });
    deck.chats.entry("a".into()).or_default().loaded = true;
    let mut s = Speech::default();
    let read = s.connect(5, now);
    s.receive(&deck, &status(&read, true), now);
    assert!(s.available());
    (s, deck)
}
fn submit(s: &mut Speech, d: &mut Deck) -> Value {
    d.chats.get_mut("a").unwrap().draft = "local question".into();
    let cmd = d.submit().unwrap();
    s.posted(d, &cmd);
    json!({"type":"start","session_id":"a","ticket_id":cmd["ticket_id"],"admission_id":"first","run_id":"run"})
}
fn event(s: &mut Speech, d: &mut Deck, v: Value, now: Instant) {
    s.receive(d, &v, now);
    d.ingest(v);
    s.tick(d, now);
}
fn start(now: Instant) -> (Speech, Deck, Value) {
    let (mut s, mut d) = ready(now);
    let mut v = submit(&mut s, &mut d);
    event(&mut s, &mut d, v.clone(), now);
    v["type"] = "done".into();
    v["status"] = "ok".into();
    v["durable"] = true.into();
    v["cancelled"] = false.into();
    v["text"] = "Response.".into();
    (s, d, v)
}
fn complete(s: &mut Speech, d: &mut Deck, mut v: Value, now: Instant) {
    event(s, d, v.clone(), now);
    v["type"] = "run:settled".into();
    event(s, d, v, now);
}
fn audio() -> Value {
    json!({"type":"speak","session_id":"a","admission_id":"first","run_id":"run","mime_type":"audio/wav","audio":STANDARD.encode(b"RIFF1234WAVEsynthetic")})
}

#[test]
fn only_once_after_durable_successful_settlement_for_the_exact_owner() {
    let now = Instant::now();
    let (mut s, mut d, mut v) = start(now);
    event(&mut s, &mut d, v.clone(), now);
    s.receive(&d, &audio(), now);
    assert!(!s.can_stop());
    v["type"] = "run:settled".into();
    event(&mut s, &mut d, v, now);
    assert!(s.can_stop());
    for key in [
        "session_id",
        "chat_id",
        "admission_id",
        "run_id",
        "ticket_id",
    ] {
        let mut other = audio();
        other[key] = "other".into();
        s.receive(&d, &other, now);
        s.tick(&d, now);
        assert!(!s.playing());
    }
    s.receive(&d, &audio(), now);
    s.tick(&d, now);
    assert!(s.playing());
    assert!(s.stop().is_none());
    s.receive(&d, &audio(), now);
    s.tick(&d, now);
    assert!(!s.playing());
}

#[test]
fn unconfirmed_completion_cannot_be_followed_by_playback() {
    let now = Instant::now();
    let (mut s, mut d, done) = start(now);
    event(&mut s, &mut d, done.clone(), now);
    event(
        &mut s,
        &mut d,
        json!({"type":"activity","event":"run:settlement_unknown","status":"unknown",
        "session_id":"a","run_id":"run","admission_id":"first","ticket_id":done["ticket_id"]}),
        now,
    );
    let mut late = done;
    late["type"] = "run:settled".into();
    event(&mut s, &mut d, late, now);
    event(&mut s, &mut d, audio(), now);
    assert!(!s.can_stop() && !s.playing());
}

#[test]
fn no_sound_after_early_stop_error_non_durable_or_wrong_ticket() {
    let now = Instant::now();
    for key in [
        "cancelled",
        "status",
        "durable",
        "ticket_id",
        "admission_id",
        "run_id",
        "text",
        "stop",
        "missing_ticket",
        "missing_cancelled",
    ] {
        let (mut s, mut d, mut done) = start(now);
        match key {
            "stop" => {
                let stop = d.cancel().unwrap();
                s.posted(&d, &stop);
            }
            "text" => done[key] = "".into(),
            "missing_ticket" | "missing_cancelled" => {
                done.as_object_mut()
                    .unwrap()
                    .remove(if key == "missing_ticket" {
                        "ticket_id"
                    } else {
                        "cancelled"
                    });
            }
            "cancelled" => done[key] = true.into(),
            "durable" => done[key] = false.into(),
            _ => done[key] = "different".into(),
        }
        complete(&mut s, &mut d, done, now);
        s.receive(&d, &audio(), now);
        s.tick(&d, now);
        assert!(!s.can_stop());
    }
    let (mut s, mut d) = ready(now);
    let mut v = submit(&mut s, &mut d);
    v["ticket_id"] = "other".into();
    event(&mut s, &mut d, v, now);
    assert!(s.reply.is_none());
}

#[test]
fn stale_or_cancelled_audio_cannot_play_even_when_returning_to_that_chat() {
    let now = Instant::now();
    for playing in [false, true] {
        for reason in [
            "switch",
            "delete",
            "deleted",
            "disconnect",
            "disable",
            "stop",
            "next",
            "supersede",
            "provider",
        ] {
            let (mut s, mut d, done) = start(now);
            complete(&mut s, &mut d, done, now);
            if playing {
                s.receive(&d, &audio(), now);
                s.tick(&d, now);
                assert!(s.playing());
            }
            match reason {
                "switch" => {
                    let switch = d.navigate(Some("b")).unwrap();
                    s.posted(&d, &switch);
                    d.switching = None;
                }
                "delete" => d.sessions.clear(),
                "deleted" => {
                    s.receive(
                        &d,
                        &json!({"type":"chat:session:deleted","session_id":"a","id":"a"}),
                        now,
                    );
                }
                "disconnect" => d.offline(),
                "disable" => {
                    s.posted(&d,&json!({"type":"speech:settings:set","request_id":"disable","session_id":d.active}));
                }
                "provider" => {
                    let mut v = status(&Value::Null, true);
                    v["type"] = "engine".into();
                    v["voice"]["tts"]["provider"] = "new".into();
                    s.receive(&d, &v, now);
                }
                "stop" => {
                    let cancel = s.stop();
                    if !playing {
                        assert_eq!(
                            cancel.unwrap(),
                            json!({"type":"cancel","session_id":"a","run_id":"run","admission_id":"first"})
                        );
                    }
                }
                "next" => {
                    submit(&mut s, &mut d);
                }
                _ => {
                    s.receive(&d,&json!({"type":"start","session_id":"a","ticket_id":"other","run_id":"next","admission_id":"next"}),now);
                }
            }
            s.tick(&d, now);
            s.receive(&d, &audio(), now);
            s.tick(&d, now);
            assert!(!s.can_stop());
        }
    }
}

#[test]
fn stop_discards_buffered_audio_before_output_and_late_settings_cannot_reenable_it() {
    let now = Instant::now();
    let (mut s, mut d, v) = start(now);
    complete(&mut s, &mut d, v, now);
    s.receive(&d, &audio(), now);
    assert!(s.can_stop() && !s.playing());
    assert!(s.stop().is_none());
    s.tick(&d, now);
    assert!(s.reply.is_none());
    let mut update = status(&Value::Null, false);
    update["type"] = "engine".into();
    s.receive(&d, &update, now);
    assert!(!s.available());
    update["voice"]["tts"]["enabled"] = true.into();
    let check = s.receive(&d, &update, now).unwrap();
    assert_eq!(check["type"], "config:get");
    assert!(s.receive(&d, &update, now).is_none());
    assert!(!s.available());
    s.receive(&d, &status(&check, false), now);
    assert!(!s.available() && !s.busy());
    submit(&mut s, &mut d);
    assert!(s.reply.is_none());
}

#[test]
fn interrupted_enable_or_disable_waits_for_a_verified_read_and_never_retries() {
    let now = Instant::now();
    let (mut s, d) = ready(now);
    let cmd = json!({"type":"speech:settings:set","request_id":"disable","session_id":d.active});
    s.posted(&d, &cmd);
    assert!(!s.available());
    assert!(s.refresh(now).is_none());
    s.receive(
        &d,
        &json!({"type":"speech:settings:saved","request_id":"wrong","session_id":d.active}),
        now,
    );
    assert!(s.busy());
    let receipt = json!({"type":"speech:settings:saved","ok":true,"request_id":"disable","session_id":d.active});
    let next = s.receive(&d, &receipt, now).unwrap();
    assert_eq!(next["type"], "config:get");
    assert_ne!(cmd["request_id"], next["request_id"]);
    s.receive(&d, &status(&next, false), now);
    assert!(!s.busy() && !s.available());
    s.posted(
        &d,
        &json!({"type":"speech:settings:set","request_id":"enable","session_id":d.active}),
    );
    s.tick(&d, now + REQUEST_TIMEOUT + Duration::from_secs(1));
    assert!(s.voice.is_none());
    assert!(s.receive(&d,&json!({"type":"speech:settings:saved","request_id":"enable","ok":true,"session_id":d.active}),now).is_none());
    let read = s.refresh(now).unwrap();
    assert_eq!(read["type"], "config:get");
    assert!(s.failed(&read));
    assert!(s.voice.is_none());
}

#[test]
fn invalid_or_expired_payloads_are_dropped() {
    let now = Instant::now();
    for kind in ["format", "body", "encoded", "expired"] {
        let (mut s, mut d, v) = start(now);
        complete(&mut s, &mut d, v, now);
        let mut a = audio();
        let instant = match kind {
            "expired" => now + Duration::from_secs(91),
            "format" => {
                a["mime_type"] = "text/html".into();
                now
            }
            "body" => {
                a["audio"] = STANDARD.encode(b"other").into();
                now
            }
            _ => {
                a["audio"] = "%%".into();
                now
            }
        };
        s.receive(&d, &a, instant);
        s.tick(&d, instant);
        assert!(!s.can_stop());
    }
    let mut mp3 = audio();
    mp3["mime_type"] = "audio/mpeg".into();
    mp3["audio"] = STANDARD.encode(b"ID3synthetic").into();
    assert!(player::decode(&mp3).is_some());
}
