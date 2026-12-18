use super::*;
use crate::voice::{
    Change, Panel,
    tests::{deck, provider, response},
};
use serde_json::json;
use std::time::{Duration, Instant};

const URL: &str = "https://api.openai.com/v1";

fn data(read: &Value, stored: bool) -> Value {
    let mut reply = response(read);
    reply["voice"]["credentials"] = json!({"schema":"variant1.speech-credentials.v1","access":true,"items":[
        {"capability":"stt","provider":"openai","destination":URL,"stored":stored,"shared_provider":"openai"}
    ]});
    reply
}

fn editing(now: Instant, stored: bool, clear: bool) -> Box<Panel> {
    let d = deck();
    let (mut panel, read) = Panel::open(&d, now);
    panel.receive(&d, &data(&read, stored), now);
    let target = panel.state().unwrap().credentials.as_ref().unwrap().items[0].clone();
    panel.propose(Change::Credential(Edit { target, clear }));
    assert!(panel.review().is_some());
    panel
}

fn ack(msg: &Value) -> Value {
    json!({"type":"speech:credential:saved","request_id":msg["request_id"],"session_id":"main","ok":true,
        "operation":msg["operation"],"capability":"stt","provider":"openai","destination":URL})
}

#[test]
fn add_replace_clear_consume_one_review_and_verify_one_refresh() {
    let d = deck();
    let now = Instant::now();
    for (stored, clear) in [(false, false), (true, false), (true, true)] {
        let mut p = editing(now, stored, clear);
        let mut expected = json!({"type":"speech:credential:save","session_id":"main","expected_revision":"af".repeat(32),"approved":true,"operation":if clear{"clear"}else{"set"},"provider":"openai","destination":URL,"capability":"stt"});
        if !clear {
            assert!(p.confirm(&d, now).is_none());
            p.key.push_str("synthetic-only");
            expected["key"] = "synthetic-only".into();
        }
        let sent = p.confirm(&d, now).unwrap();
        expected["request_id"] = sent["request_id"].clone();
        assert_eq!(sent, expected);
        assert!(p.key.is_empty() && p.revision.is_empty() && p.review().is_none());
        assert!(p.confirm(&d, now).is_none());
        assert!(p.receive(&d, &json!({"type":"tts:engine"}), now).is_none());
        let read = p.receive(&d, &ack(&sent), now).unwrap();
        assert_eq!(
            read,
            json!({"type":"speech:settings:get","session_id":"main","request_id":read["request_id"]})
        );
        assert_ne!(read["request_id"], sent["request_id"]);
        assert!(p.receive(&d, &ack(&sent), now).is_none());
        assert!(p.receive(&d, &data(&read, !clear), now).is_none());
        assert!(p.notice.starts_with("Dedicated speech key") && !p.busy() && p.key.is_empty());
    }
}

#[test]
fn credential_offer_requires_exact_channel_address_storage_and_fallback() {
    for (ptr, bad) in [
        ("/schema", json!("old")),
        ("/access", json!(false)),
        ("/items/0/shared_provider", json!("wrong")),
        ("/items/0/capability", json!("tts")),
        ("/items/0/destination", json!("http://127.0.0.1:8000")),
        ("/items/0/provider", json!("groq")),
        ("/items/0/stored", json!(1)),
    ] {
        let mut voice = data(&json!({}), true)["voice"].clone();
        *voice["credentials"].pointer_mut(ptr).unwrap() = bad;
        assert!(
            Settings::parse(&voice).unwrap().credentials.is_none(),
            "{ptr}"
        );
    }
    let mut voice = data(&json!({}), true)["voice"].clone();
    let old = voice["credentials"]["items"][0].clone();
    voice["credentials"]["items"]
        .as_array_mut()
        .unwrap()
        .push(old);
    assert!(Settings::parse(&voice).unwrap().credentials.is_none());
    let mut voice = data(&json!({}), true)["voice"].clone();
    voice["stt"]["providers"][1] = provider("openai", "http://127.0.0.1:9111/v1");
    voice["credentials"]["items"][0]["destination"] = "http://127.0.0.1:9111/v1".into();
    assert!(Settings::parse(&voice).unwrap().credentials.is_none());
    voice["credentials"] =
        json!({"schema":"variant1.speech-credentials.v1","access":false,"items":[]});
    assert!(!Settings::parse(&voice).unwrap().credentials.unwrap().access);
}

#[test]
fn keys_are_masked_in_state_transitions_and_rejected_when_invalid() {
    let now = Instant::now();
    let d = deck();
    let mut panel = editing(now, false, false);
    for raw in [
        "".into(),
        "a b".into(),
        "a\nb".into(),
        "ñ".into(),
        "x".repeat(8193),
    ] {
        *panel.key = raw;
        assert!(panel.confirm(&d, now).is_none());
    }
    *panel.key = "x".repeat(8192);
    assert!(panel.confirm(&d, now).is_some() && panel.key.is_empty());
    for case in ["cancel", "timeout", "other", "disconnect", "refresh"] {
        let mut p = editing(now, true, false);
        p.key.push_str("synthetic-only");
        let mut d = deck();
        match case {
            "cancel" => p.cancel(),
            "timeout" => {
                p.tick(&d, now + Duration::from_secs(300));
            }
            "other" => {
                d.active = "elsewhere".into();
                p.tick(&d, now);
            }
            "disconnect" => {
                d.epoch += 1;
                p.tick(&d, now);
            }
            _ => {
                p.refresh(now);
            }
        }
        assert!(
            p.key.is_empty() && p.review().is_none() && p.confirm(&d, now).is_none(),
            "{case}"
        );
    }
}

#[test]
fn mismatched_receipts_never_claim_a_save_or_send_another_key() {
    let now = Instant::now();
    let d = deck();
    for (field, bad) in [
        ("ok", json!(false)),
        ("operation", json!("set")),
        ("destination", json!("wrong")),
        ("provider", json!("wrong")),
        ("capability", json!("tts")),
        ("type", json!("speech:settings:saved")),
        ("key", json!("never-return-this")),
        ("session_id", json!("other")),
        ("request_id", json!("old")),
    ] {
        let mut p = editing(now, true, true);
        let sent = p.confirm(&d, now).unwrap();
        let mut reply = ack(&sent);
        reply[field] = bad;
        assert!(p.receive(&d, &reply, now).is_none());
        p.tick(&d, now + Duration::from_secs(15));
        assert!(p.notice.contains("verify") && p.confirm(&d, now).is_none() && p.key.is_empty());
    }
    let mut p = editing(now, true, true);
    let sent = p.confirm(&d, now).unwrap();
    let read = p.receive(&d, &ack(&sent), now).unwrap();
    p.receive(&d, &data(&read, true), now);
    assert!(p.notice.contains("verify"));
}
