use super::*;

const ID: &str = "summary_0123456789abcdef0123456789abcdef";

fn run() -> (Deck, Value) {
    let (mut deck, _) = ready();
    deck.chats.get_mut("a").unwrap().route["mode"] = json!("cloud");
    let cmd = send(&mut deck, "question");
    start(&mut deck, &cmd);
    (
        deck,
        json!({"type":"thinking","session_id":"a","ticket_id":cmd["ticket_id"],"run_id":"r","admission_id":"m",
    "summary_id":ID,"summary_source":"provider_summary","summary_revision":1,"status":"running","segment":1,"text":"Public outline"}),
    )
}

fn pending(deck: &Deck) -> &[Step] {
    &deck.chats["a"].pending.as_ref().unwrap().steps
}

fn summary(steps: &[Step]) -> &PublicSummary {
    let [Step::Summary(value)] = steps else {
        panic!("Expected one provider summary")
    };
    value
}

fn finish(deck: &mut Deck, status: &str) {
    deck.ingest(json!({"type":"done","session_id":"a","run_id":"r","admission_id":"m","text":"reply","status":status}));
}

#[test]
fn summaries_must_be_public_cloud_and_match_every_owner_id() {
    let (mut d, event) = run();
    for (key, value) in [
        ("session_id", json!("b")),
        ("chat_id", json!("b")),
        ("ticket_id", json!("wrong")),
        ("admission_id", json!("wrong")),
        ("run_id", json!("old")),
        ("summary_source", json!("provider_reasoning")),
        ("status", json!("unknown")),
        ("segment", json!(0)),
        ("summary_revision", json!(0)),
        ("summary_id", json!("summary_x")),
        ("text", json!(" \n")),
        ("text", json!({"summary":"untyped"})),
        ("text", json!("x".repeat(16_001))),
    ] {
        for item in [value, Value::Null] {
            let mut other = event.clone();
            other[key] = item;
            d.ingest(other);
            assert!(pending(&d).is_empty(), "{key}");
        }
    }
    d.chats.get_mut("a").unwrap().route["mode"] = json!("local");
    d.ingest(event);
    assert!(pending(&d).is_empty());
}

#[test]
fn live_revisions_replace_once_without_changing_the_reply_or_tool_order() {
    let (mut d, mut event) = run();
    d.ingest(event.clone());
    assert!(summary(pending(&d)).running);
    event["text"] = json!("Public outline 範囲");
    event["summary_revision"] = json!(3);
    event["status"] = json!("done");
    d.ingest(event.clone());
    for (revision, segment) in [(1, 1), (3, 1), (4, 2), (5, 1)] {
        let mut other = event.clone();
        other["summary_revision"] = json!(revision);
        other["segment"] = json!(segment);
        other["text"] = json!("ignored");
        d.ingest(other);
    }
    let item = summary(pending(&d));
    assert!(!item.running);
    assert_eq!(item.text, "Public outline 範囲");
    assert_eq!(item.revision, 3);
    d.ingest(json!({"type":"activity","event":"tool:result","call_id":ID,"tool":"ipython","session_id":"a","run_id":"r","status":"ok"}));
    finish(&mut d, "ok");
    d.ingest(event);
    let line = &d.chats["a"].lines[1];
    assert_eq!(line.text, "reply");
    assert_eq!(line.steps.len(), 2);
    assert_eq!(summary(&line.steps[..1]).text, "Public outline 範囲");
    assert_eq!(line.steps[1].expect_tool().name, "Python");
}

#[test]
fn withdrawn_or_partial_summaries_cannot_be_replayed() {
    for status in ["discarded", "cancelled", "running"] {
        let (mut d, mut event) = run();
        d.ingest(event.clone());
        if status != "running" {
            let stale = event.clone();
            event["summary_revision"] = json!(2);
            event["status"] = json!(status);
            d.ingest(event);
            d.ingest(stale);
            assert!(summary(pending(&d)).text.is_empty());
        }
        finish(&mut d, "ok");
        assert!(d.chats["a"].lines[1].steps.is_empty());
    }
    for status in ["cancelled", "error"] {
        let (mut d, mut event) = run();
        event["status"] = json!("done");
        d.ingest(event);
        finish(&mut d, status);
        assert!(d.chats["a"].lines[1].steps.is_empty());
    }
    let (mut d, event) = run();
    d.ingest(event.clone());
    assert!(d.cancel().is_some());
    d.ingest(event);
    assert!(pending(&d).is_empty());
    let (mut d, event) = run();
    d.ingest(event.clone());
    d.offline();
    d.ingest(event.clone());
    assert!(pending(&d).is_empty());
    d.online(2);
    d.ingest(event);
    assert!(pending(&d).is_empty());
}

#[test]
fn restore_only_completed_public_assistant_summaries_and_merge_echoes() {
    let (mut d, _) = ready();
    let mut stored = session("a");
    let entry = json!({"kind":"thinking","id":ID,"source":"provider_summary","detail":"Public summary","status":"done","segment":3,"summary_revision":2});
    let mut private = entry.clone();
    private["source"] = json!("provider_reasoning");
    private["detail"] = json!("excluded");
    let mut incomplete = entry.clone();
    incomplete["status"] = json!("running");
    let mut old = entry.clone();
    old["summary_revision"] = json!(1);
    old["detail"] = json!("earlier");
    stored["session"]["messages"] = json!([
        {"role":"user","text":"untrusted","receipt":{"route":"cloud"},"provider_summaries":[entry]},
        {"role":"assistant","text":"answer","receipt":{"route":"cloud"},"steps":[old],"provider_summaries":[entry]},
        {"role":"assistant","text":"private","receipt":{"route":"cloud"},"steps":[private],"provider_summaries":[private,incomplete]},
        {"role":"assistant","text":"local","receipt":{"route":"local"},"provider_summaries":[entry]},
        {"role":"assistant","text":"echo","receipt":{"route":"cloud"},"steps":[entry],"provider_summaries":[entry]}
    ]);
    d.ingest(stored);
    let lines = &d.chats["a"].lines;
    for i in [0, 2, 3] {
        assert!(lines[i].steps.is_empty());
    }
    for i in [1, 4] {
        assert_eq!(summary(&lines[i].steps).text, "Public summary");
    }
}
