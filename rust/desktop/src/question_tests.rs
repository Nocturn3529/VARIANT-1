use super::*;

fn ask(owner: &str) -> Value {
    json!({"type":"clarification:request","id":"question","run_id":"r","kind":"clarification",
    "chat_id":owner,"session_id":owner,"questions":[
        {"id":"q1","header":"Color","question":"Choose a color","options":[{"label":"one"},{"label":"two"}]},
        {"id":"q2","header":"Sizes","question":"Choose sizes","multiSelect":true,"options":[{"label":"two"},{"label":"three"}]}
    ]})
}

fn fill(store: &mut Questions) -> Value {
    store.ingest(&ask("a"));
    let form = &mut store.by_chat.get_mut("a").unwrap().forms[0];
    assert!(form.send("a", false).is_none());
    form.draft[0].custom = "other".into();
    form.draft[0].toggle(&form.questions[0], "one");
    form.draft[1].toggle(&form.questions[1], "two");
    form.draft[1].custom = " three ".into();
    let msg = form.send("a", false).unwrap();
    assert_eq!(msg["answers"], json!({"q1":"one","q2":["two","three"]}));
    assert!(form.send("a", true).is_none());
    msg
}

#[test]
fn ownership_correlation_and_delayed_snapshot() {
    let mut q = Questions::default();
    let list = q.refresh("a").unwrap();
    let response = fill(&mut q);
    q.ingest(&ask("b"));
    assert_eq!(q.pending_chats(), 2);
    q.ingest(&json!({"type":"clarification:snapshot","chat_id":"a","request_id":list["request_id"],"pending":[]}));
    let mut ack = json!({"type":"clarification:response:ack","chat_id":"a","id":"question","status":"resolved","request_id":"late"});
    q.ingest(&ack);
    assert!(q.pending("a"));
    ack["request_id"] = response["request_id"].clone();
    ack["chat_id"] = json!("b");
    q.ingest(&ack);
    assert!(q.pending("b"));
    ack["chat_id"] = json!("a");
    q.ingest(&ack);
    assert!(!q.pending("a"));
    assert!(q.pending("b"));
    q.ingest(
        &json!({"type":"clarification:closed","chat_id":"b","id":"question","status":"timed_out"}),
    );
    assert!(!q.pending("b"));
}

#[test]
fn stale_answer_rechecks_once_and_keeps_unchanged_draft() {
    let mut q = Questions::default();
    let response = fill(&mut q);
    let list=q.ingest(&json!({"type":"clarification:response:ack","chat_id":"a","id":"question","status":"stale","request_id":response["request_id"]})).unwrap();
    assert!(q.by_chat["a"].stale);
    q.ingest(&json!({"type":"clarification:snapshot","chat_id":"a","request_id":list["request_id"],"pending":[ask("a"),ask("b")]}));
    assert_eq!(q.by_chat["a"].forms.len(), 1);
    assert_eq!(
        q.by_chat["a"].forms[0].draft[0].value(false),
        Some(json!("one"))
    );
    assert!(!q.by_chat["a"].stale);
    let mut changed = ask("a");
    changed["questions"][0]["question"] = json!("Updated?");
    q.ingest(&changed);
    assert_eq!(q.by_chat["a"].forms[0].draft[0].value(false), None);
    let skip = q.by_chat.get_mut("a").unwrap().forms[0]
        .send("a", true)
        .unwrap();
    assert_eq!(skip["skipped"], true);
    assert_eq!(skip["answers"], json!({}));
}

#[test]
fn no_automatic_answer_replay_on_disconnect_or_timeout() {
    let mut q = Questions::default();
    let _ = fill(&mut q);
    q.offline();
    assert!(!q.waiting());
    let msg = q.refresh("a").unwrap();
    assert_eq!(msg["type"], "clarification:list");
    let mut invalid = ask("a");
    invalid["session_id"] = json!("b");
    q.ingest(&json!({"type":"clarification:snapshot","chat_id":"a","request_id":msg["request_id"],"pending":[ask("a"),invalid]}));
    let form = &mut q.by_chat.get_mut("a").unwrap().forms[0];
    form.send("a", false).unwrap();
    form.submission.as_mut().unwrap().started = Instant::now() - Duration::from_secs(16);
    assert_eq!(q.expire().unwrap()["type"], "clarification:list");
    assert!(q.expire().is_none());
    assert_eq!(q.by_chat["a"].forms.len(), 1);
}
