use super::*;
use crate::deck::history::Action;
use crate::voice::tests::{deck, provider, response};
use base64::{Engine, engine::general_purpose::STANDARD};

const BODY: &str = "  नेपाल 🦊\n**saved**  ";
fn row() -> Value {
    json!({"role":"assistant","node_id":"n1","text":BODY})
}

fn active() -> Deck {
    let mut d = deck();
    d.ingest(
        json!({"type":"chat:session","session":{"id":"main","messages":[row()],
        "runtime":{"active_run_id":""}}}),
    );
    d.speech_sample = true;
    d.speech_reply = true;
    d
}

fn offer(read: &Value) -> Value {
    let mut v = response(read);
    v["type"] = "speech:reply:reviewed".into();
    v["status"] = "review".into();
    for key in ["node_id", "text_sha256"] {
        v[key] = read[key].clone();
    }
    v["voice"]["sample"] = json!({"schema":"variant1.speech-sample.v1",
        "text":sample::TEXT,"provider":"kokoro","voice":"a","speed":1.0,
        "credential":"none","destination":"local"});
    v
}

pub(crate) fn fixture(body: &str) -> Box<Panel> {
    let mut d = active();
    d.chats.get_mut("main").unwrap().lines[0].text = body.into();
    review_fixture(&d, Instant::now())
}

fn review_fixture(deck: &Deck, now: Instant) -> Box<Panel> {
    let (mut p, read) = Panel::begin(deck, 0, now).unwrap();
    p.receive(deck, &offer(&read), now);
    assert!(p.review().is_some());
    p
}

fn result(request: &Value) -> Value {
    json!({"type":"speech:reply:result","session_id":"main","request_id":request["request_id"],
        "expected_revision":request["expected_revision"],"node_id":request["node_id"],"text_sha256":request["text_sha256"],
        "ok":true,"status":"ready","mime_type":"audio/wav","audio":STANDARD.encode(b"RIFFmockWAVE")})
}

#[test]
fn only_complete_saved_assistant_text_is_eligible() {
    for (key, value) in [
        ("node_id", json!("")),
        ("node_id", json!(" space")),
        ("node_id", json!("a".repeat(257))),
        ("node_id", json!("bad\nid")),
        ("text", json!(null)),
        ("text", json!("\n  ")),
        ("role", json!("system")),
        ("role", json!("user")),
        ("content_omitted", json!(true)),
        ("text", json!("🌎".repeat(12001))),
    ] {
        let mut item = row();
        item[key] = value;
        assert!(saved_node(&item).is_none(), "{key}");
    }
    let mut last = row();
    last["text"] = "🌎".repeat(12000).into();
    assert!(saved_node(&last).is_some());
    let mut d = active();
    let lines = &mut d.chats.get_mut("main").unwrap().lines;
    lines.push(lines[0].clone());
    assert!(Panel::begin(&d, 0, Instant::now()).is_none());
}

#[test]
fn reading_a_reply_contains_only_identity_and_requires_explicit_approval() {
    let d = active();
    let now = Instant::now();
    let (mut p, read) = Panel::begin(&d, 0, now).unwrap();
    let digest = "3b447202ebb9f54514076a969e9f3ca58d71ea60a61567fdc6884eb4ecced7fc";
    assert_eq!(
        read,
        json!({"type":"speech:reply:review","session_id":"main",
        "request_id":read["request_id"],"node_id":"n1","text_sha256":digest})
    );
    assert!(p.approve(&d, now).is_none() && p.cancel(&d).is_none());
    let receipt = offer(&read);
    p.receive(&d, &receipt, now);
    let (text, choice) = p.review().unwrap();
    assert_eq!(text, BODY.trim());
    assert_eq!(choice["provider"], "kokoro");
    assert_eq!(choice["speed"], 1.0);
    assert_eq!(choice.as_object().unwrap().len(), 5);
    let expected = choice.clone();
    let request = p.approve(&d, now).unwrap();
    assert!(p.approve(&d, now).is_none());
    assert_ne!(request["request_id"], read["request_id"]);
    for id in [&request, &read] {
        assert_eq!(
            Uuid::parse_str(id["request_id"].as_str().unwrap())
                .unwrap()
                .get_version_num(),
            4
        );
        assert!(id.get("text").is_none() && id.get("sample").is_none());
    }
    assert_eq!(
        request,
        json!({"type":"speech:reply","session_id":"main","approved":true,
        "request_id":request["request_id"],"node_id":"n1","text_sha256":digest,
        "expected_revision":receipt["revision"],"choice":expected})
    );
    let cancel = p.cancel(&d).unwrap();
    assert_eq!(
        cancel,
        json!({"type":"speech:reply:cancel","session_id":"main",
        "request_id":request["request_id"],"node_id":"n1","text_sha256":digest,
        "expected_revision":receipt["revision"]})
    );
}

#[test]
fn cloud_voice_requires_the_visible_dedicated_credential_and_exact_destination() {
    let d = active();
    let now = Instant::now();
    for (id, delivery, key, ok) in [
        ("openai", "https://api.openai.com/v1", "dedicated", true),
        ("openai", "https://example.invalid", "dedicated", false),
        ("openai", "https://api.openai.com/v1", "shared", false),
        ("edge", "Microsoft Edge", "none", false),
        ("kokoro", "http://127.0.0.1:8080", "none", true),
    ] {
        let (mut p, read) = Panel::begin(&d, 0, now).unwrap();
        let mut m = offer(&read);
        let t = &mut m["voice"]["tts"];
        t["provider"] = id.into();
        t["providers"] = json!([provider(id, delivery)]);
        let sample = &mut m["voice"]["sample"];
        sample["provider"] = id.into();
        sample["destination"] = delivery.into();
        sample["credential"] = key.into();
        p.receive(&d, &m, now);
        assert_eq!(p.review().is_some(), ok, "{id} {key}");
    }
}

#[test]
fn late_malformed_and_mismatched_reviews_have_no_send_path() {
    let d = active();
    let now = Instant::now();
    for (field, value) in [
        ("revision", json!("A".repeat(64))),
        ("node_id", json!("other")),
        ("extra", json!(null)),
        ("session_id", json!("other")),
        ("text_sha256", json!("ab".repeat(32))),
        ("type", json!("speech:settings")),
        ("status", json!("ready")),
        ("ok", json!(false)),
    ] {
        let (mut p, read) = Panel::begin(&d, 0, now).unwrap();
        let mut invalid = offer(&read);
        invalid[field] = value;
        p.receive(&d, &invalid, now);
        p.receive(&d, &offer(&read), now);
        assert!(p.approve(&d, now).is_none(), "{field}");
    }
    let mut p = review_fixture(&d, now);
    assert!(p.approve(&d, now + REVIEW_WINDOW).is_none());
    let (mut p, read) = Panel::begin(&d, 0, now).unwrap();
    p.receive(&d, &offer(&read), now + TIMEOUT);
    assert!(p.review().is_none());
    p.failed();
    assert!(p.approve(&d, now).is_none());
}

#[test]
fn lost_context_blocks_approval_and_discards_even_decoded_audio() {
    let now = Instant::now();
    for change in 0..10 {
        let mut d = active();
        let mut p = review_fixture(&d, now);
        let mut q = review_fixture(&d, now);
        let cmd = q.approve(&d, now).unwrap();
        q.receive(&d, &result(&cmd), now);
        assert!(matches!(q.step, Step::Ready(_)));
        let chat = d.chats.get_mut("main").unwrap();
        match change {
            0 => {
                d.offline();
                d.online(6);
            }
            1 => d.active = "other".into(),
            2 => d.speech_sample = false,
            3 => d.speech_reply = false,
            4 => chat.lines[0].text = "different".into(),
            5 => chat.lines[0].speech_node = None,
            6 => chat.history_unavailable = true,
            7 => chat.pending = Some(Default::default()),
            8 => d.switching = Some(("other".into(), now)),
            _ => d.offline(),
        }
        assert!(p.approve(&d, now).is_none() && !q.tick(&d, now), "{change}");
        if change == 4 {
            let (_, read) = Panel::begin(&d, 0, now).unwrap();
            assert_ne!(read["request_id"], cmd["request_id"]);
            assert_ne!(read["text_sha256"], cmd["text_sha256"]);
        } else {
            assert!(Panel::begin(&d, 0, now).is_none(), "{change}");
        }
    }
}

#[test]
fn the_size_refusal_never_plays_or_retries() {
    let d = active();
    let now = Instant::now();
    let mut p = review_fixture(&d, now);
    let cmd = p.approve(&d, now).unwrap();
    let mut response = result(&cmd);
    response["ok"] = false.into();
    response["status"] = "too_large".into();
    response.as_object_mut().unwrap().remove("audio");
    response.as_object_mut().unwrap().remove("mime_type");
    p.receive(&d, &response, now);
    p.receive(&d, &result(&cmd), now);
    assert!(matches!(p.step, Step::Notice(TOO_LARGE)));
    assert!(p.approve(&d, now).is_none());
}

#[test]
fn audio_receipts_require_exact_identity_header_shape_and_deadline() {
    let d = active();
    let now = Instant::now();
    for (field, value) in [
        ("expected_revision", json!("bad")),
        ("node_id", json!("other")),
        ("session_id", json!("other")),
        ("text_sha256", json!("ab".repeat(32))),
        ("audio", json!("not audio")),
        ("mime_type", json!("audio/mpeg")),
        ("ok", json!(false)),
        ("status", json!("cancelled")),
        ("type", json!("speech:sampled")),
        ("extra", json!("no")),
    ] {
        let mut p = review_fixture(&d, now);
        let play = p.approve(&d, now).unwrap();
        let mut m = result(&play);
        m[field] = value;
        p.receive(&d, &m, now);
        p.receive(&d, &result(&play), now);
        assert!(matches!(p.step, Step::Notice(_)), "{field}");
    }
    let mut p = review_fixture(&d, now);
    let play = p.approve(&d, now).unwrap();
    p.receive(&d, &result(&play), now + PLAY_TIMEOUT);
    assert!(p.tick(&d, now + PLAY_TIMEOUT));
    assert!(matches!(p.step, Step::Notice(_)));
}

#[test]
fn matching_audio_is_held_for_one_last_scope_check_and_starts_only_once() {
    let d = active();
    let now = Instant::now();
    let mut p = review_fixture(&d, now);
    let play = p.approve(&d, now).unwrap();
    let mut unrelated = result(&play);
    unrelated["request_id"] = "other".into();
    p.receive(&d, &unrelated, now);
    assert!(matches!(p.step, Step::Waiting));
    p.receive(&d, &result(&play), now);
    assert!(matches!(p.step, Step::Ready(_)));
    assert!(p.cancel(&d).is_none());
    assert!(p.tick(&d, now) && matches!(p.step, Step::Playing(_)));
    p.receive(&d, &unrelated, now);
    assert!(matches!(p.step, Step::Playing(_)) && p.approve(&d, now).is_none());
}

#[test]
fn earlier_page_can_be_reviewed_but_changing_the_page_retires_it() {
    let now = Instant::now();
    let mut d = active();
    d.recovery.native = true;
    let meta = |i: u64| {
        json!({"schema":"variant1.history-page.v1","start":i,"end":i+1,"total":2,
       "has_before":i>0,"before":if i>0 {json!("a".repeat(48))}else{Value::Null}})
    };
    let mut current = row();
    current["ts"] = 1.25.into();
    d.ingest(
        json!({"type":"chat:session","session":{"id":"main","messages":[current],
       "runtime":{"active_run_id":""}},"history_page":meta(1)}),
    );
    let mut p = review_fixture(&d, now);
    let read = d.history_action(Action::Earlier, now).unwrap();
    assert!(p.approve(&d, now).is_none());
    current["node_id"] = "old".into();
    d.ingest(
        json!({"type":"chat:history:page","ok":true,"request_id":read["request_id"],
       "before":read["before"],"session_id":"main","history_page":meta(0),"messages":[current]}),
    );
    let mut other = review_fixture(&d, now);
    assert_eq!(other.node, "old");
    d.history_action(Action::Latest, now);
    assert!(other.approve(&d, now).is_none());
}
