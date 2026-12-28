use super::*;

fn folder() -> &'static str {
    if cfg!(windows) {
        r"C:\project"
    } else {
        "/project"
    }
}

fn chat(id: &str) -> Value {
    json!({"id":id,"branch_id":format!("branch-{id}"),"title":"Control","project_revision":12,
    "project":{"name":"Work","root":folder()},"messages":[]})
}

pub(crate) fn ready() -> Deck {
    let mut deck = Deck::default();
    deck.online(7);
    deck.recovery.native = true;
    deck.notebook.enabled = true;
    deck.ingest(json!({"type":"chat:sessions","active_id":"a","items":[chat("a"),chat("b")]}));
    deck.ingest(json!({"type":"chat:session","session":chat("a")}));
    assert!(deck.has_notebook());
    assert!(deck.notebook.load(0).is_some());
    let response = reply(&deck.notebook, 0);
    deck.ingest(response);
    assert_eq!(deck.notebook.page.as_ref().unwrap().rows.len(), 1);
    deck
}

fn reply(book: &Notebook, revision: u64) -> Value {
    json!({"type":"chat:project:notebook","version":1,"session_id":"a","branch_id":"branch-a",
       "request_id":book.flight.as_ref().unwrap().id, "project_revision":12,"revision":revision,
       "offset":0,"full":false,"next_offset":null,
       "items":[{"session_id":"b","branch_id":"branch-b","chat_title":"Previous analysis","id":"n",
          "entry":{"kind":"task","title":"Reconcile refunds","body":"Group refunds by order.","checks":"Match line totals."}}]})
}

fn create(d: &mut Deck) {
    d.notebook.edit("", "handoff");
    let editor = d.notebook.editor.as_mut().unwrap();
    editor.entry.title = "Handoff".into();
    editor.entry.body = "Open question".into();
}

#[test]
fn saves_require_review_and_timeout_does_not_repost_or_replace_a_newer_draft() {
    let mut d = ready();
    d.notebook.edit("n", "task");
    assert!(d.notebook.editor.is_none());
    d.notebook.remove = Some("n".into());
    assert!(d.notebook.delete("n").is_none());
    create(&mut d);
    assert!(d.notebook.save().is_none());
    d.notebook.editor.as_mut().unwrap().confirm = true;
    let save = d.notebook.save().unwrap();
    assert_eq!(save["operation"]["revision"], 0);
    assert_eq!(save["operation"]["id"], "");
    assert_eq!(save["expected_branch_id"], "branch-a");
    assert!(d.notebook.writing() && d.notebook.save().is_none());
    let late = reply(&d.notebook, 1);
    let expired = Instant::now() + Duration::from_secs(20);
    assert!(d.tick_notebook(true, expired).is_none());
    assert!(d.notebook.stale() && d.notebook.notice.contains("unconfirmed"));
    let next = d.notebook.load(0).unwrap();
    assert_ne!(next["request_id"], save["request_id"]);
    assert!(d.ingest(late).is_empty());
    assert!(d.notebook.waiting());
    let fresh = reply(&d.notebook, 1);
    d.ingest(fresh);
    assert!(d.notebook.stale() && d.notebook.save().is_none());
    assert_eq!(d.notebook.dirty_count(), 1);
}

#[test]
fn malformed_old_or_foreign_records_do_not_enter_the_panel() {
    for (key, value) in [
        ("branch_id", json!("stale")),
        ("project_revision", json!(13)),
        ("version", json!(2)),
        ("next_offset", json!(2)),
        ("session_id", json!("b")),
    ] {
        let mut d = ready();
        d.notebook.page = None;
        d.notebook.load(0);
        let mut report = reply(&d.notebook, 0);
        report[key] = value;
        d.ingest(report);
        assert!(!d.notebook.waiting() && d.notebook.page.is_none());
    }
    let mut d = ready();
    d.sessions[1].archived = true;
    d.notebook.reconcile(&d.sessions);
    assert!(d.tick_notebook(true, Instant::now()).is_none());
    assert!(d.notebook.page.is_none());
    d.notebook.load(0);
    let stale = reply(&d.notebook, 0);
    d.ingest(stale);
    assert!(d.notebook.page.is_none());
    d.sessions[1].archived = false;
    d.notebook.load(0);
    let mut forged = reply(&d.notebook, 0);
    forged["items"][0]["entry"]["title"] = "untrusted\u{202e}name".into();
    d.ingest(forged);
    assert!(d.notebook.page.is_none());
}

#[test]
fn project_match_opens_the_exact_node_after_navigation_without_global_search() {
    let mut d = ready();
    d.library.query = "global filter".into();
    d.chats.get_mut("a").unwrap().draft = "keep me".into();
    d.notebook.query = "refund".into();
    let cmd = d.notebook.search(0).unwrap();
    assert_eq!(cmd["type"], "chat:search:project");
    assert_eq!(cmd["project_revision"], 12);
    assert!(cmd.get("root").is_none());
    let result = json!({"type":"chat:search:project:results","version":1,"request_id":cmd["request_id"],
      "session_id":"a","branch_id":"branch-a","project_revision":12,"next_offset":null,
      "items":[{"kind":"message","session_id":"b","branch_id":"branch-b","node_id":"precise",
                "role":"user","ts":12.0,"snippet":"refund"}]});
    d.ingest(result);
    let chat_id = d.notebook.jump_to(0).unwrap();
    let nav = d.navigate(Some(&chat_id)).unwrap();
    assert!(d.tick_notebook(true, Instant::now()).is_none());
    d.ingest(json!({"type":"chat:session","session":chat("b"),"navigation":{"request_id":nav["request_id"],"effective_id":"b"}}));
    let inspect = d.tick_notebook(true, Instant::now()).unwrap();
    assert_eq!(inspect["type"], "chat:history:around");
    assert_eq!(inspect["session_id"], "b");
    assert_eq!(inspect["node_id"], "precise");
    assert_eq!(inspect["query"], "refund");
    assert_eq!(inspect["expected_branch_id"], "branch-b");
    assert!(d.tick_notebook(true, Instant::now()).is_none());
    assert_eq!(d.library.query, "global filter");
    assert_eq!(d.chats["a"].draft, "keep me");
}

#[test]
fn notes_and_drafts_never_follow_another_chat_or_folder() {
    let mut d = ready();
    create(&mut d);
    d.notebook.editor.as_mut().unwrap().confirm = true;
    d.notebook.disconnect();
    assert!(!d.has_notebook());
    assert!(d.notebook.page.is_none() && d.notebook.editor.is_none());
    d.notebook.enabled = true;
    d.notebook.bind(&chat("b"), 8, true);
    assert!(d.notebook.editor.is_none());
    let mut other = chat("a");
    other["project"]["root"] = if cfg!(windows) { r"C:\other" } else { "/other" }.into();
    d.notebook.bind(&other, 8, true);
    assert!(d.notebook.editor.is_none());
    d.notebook.bind(&chat("a"), 8, true);
    let editor = d.notebook.editor.as_ref().unwrap();
    assert_eq!(editor.entry.body, "Open question");
    assert!(!editor.confirm);
    d.notebook.deleted(&["a".to_owned()]);
    assert_eq!(d.notebook.dirty_count(), 0);
}
