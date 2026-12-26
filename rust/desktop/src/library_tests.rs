use super::*;
use crate::deck::Deck;

fn chat(id: &str) -> Summary {
    Summary {
        id: id.into(),
        title: format!("Chat {id}"),
        ..Summary::default()
    }
}

fn open(id: &str) -> Library {
    Library {
        edit: Some(Edit::new(&chat(id))),
        ..Library::default()
    }
}

fn project() -> String {
    std::env::temp_dir()
        .join("Violet project")
        .to_string_lossy()
        .into_owned()
}

#[test]
fn group_once_by_archive_pin_and_project_identity() {
    let mut items = ["a", "b", "c", "d", "e", "f"].map(chat);
    for item in &mut items[1..] {
        item.root = "first/Docs".into();
        item.project = "Docs".into();
    }
    items[1].pinned = true;
    items[3].root = "other/Docs".into();
    items[4].pinned = true;
    items[4].archived = true;
    let mut state = Library::default();
    let lists = |state: &Library| {
        state
            .groups(&items)
            .into_iter()
            .map(|group| {
                (
                    group.title,
                    group
                        .items
                        .iter()
                        .map(|s| s.id.as_str())
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        lists(&state),
        vec![
            ("Pinned", vec!["b"]),
            ("Docs", vec!["c", "f"]),
            ("Docs", vec!["d"]),
            ("Conversations", vec!["a"]),
            ("Archived", vec!["e"])
        ]
    );
    state.query = "  dOcS ".into();
    assert_eq!(lists(&state).len(), 4);
    state.query = "CHAT e".into();
    assert_eq!(lists(&state), vec![("Archived", vec!["e"])]);
}

pub(crate) fn search(state: &mut Library, query: &str) -> Value {
    state.query = query.into();
    assert!(state.tick(true).is_none());
    assert!(state.searching());
    state.changed = Some(Instant::now() - DEBOUNCE);
    let cmd = state.tick(true).unwrap();
    assert_eq!(cmd["type"], "chat:search");
    assert_eq!(cmd["query"], query.trim());
    assert!(state.tick(true).is_none());
    cmd
}

#[test]
fn each_displayed_message_can_open_only_with_a_verified_search_echo() {
    let mut library = Library::default();
    let request = search(&mut library, "  night  ");
    let first = json!({"kind":"message","session_id":"a","branch_id":"branch","node_id":"n1",
        "ts":3.5,"role":"user","snippet":"first night"});
    let mut next = first.clone();
    next["node_id"] = "n2".into();
    next["snippet"] = "later night".into();
    let mut response = json!({"type":"chat:search:results","query":"night","request_id":request["request_id"],
        "items":[{"kind":"title","session_id":"b","snippet":"night"},first,next]});
    library.ingest(&response);
    assert_eq!(library.snippets["a"], "first night");
    assert!(library.message_match("b").is_none());
    let (hit, query) = library.message_match("a").unwrap();
    assert!(hit.user && hit.node == "n1" && hit.branch == "branch" && query == "night");
    assert_eq!(library.match_position("a"), Some((0, 2)));
    assert!(library.step_match("a", false));
    assert_eq!(library.message_match("a").unwrap().0.node, "n2");
    assert_eq!(library.snippets["a"], "later night");
    assert!(library.step_match("a", true));
    assert_eq!(library.message_match("a").unwrap().0.node, "n1");
    assert!(!library.step_match("b", true));
    library.query = "new term".into();
    assert!(!library.step_match("a", true));
    assert!(library.message_match("a").is_none());
    let new = search(&mut library, "new term");
    response["query"] = new["query"].clone();
    library.ingest(&response);
    assert!(library.searching() && library.message_match("a").is_none());
    response.as_object_mut().unwrap().remove("request_id");
    library.ingest(&response);
    assert_eq!(library.snippets["a"], "first night");
    assert!(library.message_match("a").is_none());
}

#[test]
fn invalid_or_uncorrelated_metadata_cannot_promote_a_snippet_to_a_match() {
    for (path, value) in [
        ("/request_id", json!("")),
        ("/request_id", json!(false)),
        ("/ok", json!(false)),
        ("/items/0/node_id", json!("")),
        ("/items/0/branch_id", json!(" branch")),
        ("/items/0/branch_id", json!(null)),
        ("/items/0/node_id", json!("n".repeat(513))),
        ("/items/0/role", json!("tool")),
        ("/items/0/ts", json!("3")),
        ("/items/0/kind", json!("other")),
    ] {
        let mut state = Library::default();
        let cmd = search(&mut state, "example");
        let mut reply = json!({"type":"chat:search:results","query":"example","request_id":cmd["request_id"],
            "ok":true,"items":[{"kind":"message","session_id":"a","branch_id":"branch","node_id":"n",
                "ts":4.0,"role":"assistant","snippet":"example"}]});
        *reply.pointer_mut(path).unwrap() = value;
        state.ingest(&reply);
        assert!(state.message_match("a").is_none(), "{path}");
    }
}

#[test]
fn stale_or_failed_search_never_overwrites_a_newer_query() {
    let mut state = Library::default();
    let old = search(&mut state, "blue");
    let new = search(&mut state, "  indigo  ");
    let mut reply = json!({"type":"chat:search:results","items":[
        {"session_id":"a","kind":"title","snippet":"skip"},
        {"session_id":"b","snippet":"The\n    indigo notebook  "},
        {"session_id":"b","snippet":"second result"},
        {"session_id":"hidden","snippet":"not in the list"}
    ], "query":"blue"});
    state.ingest(&reply);
    assert!(state.searching() && state.snippets.is_empty());
    reply["query"] = new["query"].clone();
    reply["request_id"] = old["request_id"].clone();
    state.ingest(&reply);
    assert!(!state.failed(&old));
    assert!(state.searching() && state.snippets.is_empty());
    reply.as_object_mut().unwrap().remove("request_id");
    state.ingest(&reply);
    assert!(!state.searching());
    assert_eq!(state.snippets["b"], "The indigo notebook");
    let sessions = [chat("a"), chat("b")];
    let groups = state.groups(&sessions);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].items.len(), 1);
    assert_eq!(groups[0].items[0].id, "b");
    state.query.clear();
    assert!(state.tick(true).is_none());
    assert!(!state.searching() && state.snippets.is_empty());
    let cmd = search(&mut state, "else");
    assert!(state.failed(&cmd));
    assert!(state.search_error);
    assert!(state.tick(true).is_none());
}

#[test]
fn list_updates_only_confirm_the_expected_change_on_the_right_chat() {
    let mut state = open("b");
    let edit = state.edit.as_mut().unwrap();
    for name in ["  ".to_owned(), "字".repeat(81), "invalid\0name".to_owned()] {
        edit.title = name;
        assert!(edit.submit(Action::Rename).is_none());
        assert!(!edit.error.is_empty() && !edit.busy());
    }
    edit.title = " Violet \n notes  ".into();
    let cmd = edit.submit(Action::Rename).unwrap();
    assert_eq!(cmd["id"], "b");
    assert_eq!(cmd["title"], "Violet notes");
    assert!(edit.submit(Action::Pin).is_none());
    let mut rows = [chat("a"), chat("b")];
    rows[0].title = "Violet notes".into();
    rows[1].pinned = true;
    state.reconcile(&rows);
    assert!(state.edit.as_ref().unwrap().busy());
    rows[1].title = "Violet notes".into();
    state.reconcile(&rows);
    assert!(state.edit.is_none());
}

#[test]
fn pin_archive_and_restore_follow_latest_metadata_and_preserve_pending_edits() {
    let mut state = open("b");
    let mut item = chat("b");
    state.edit.as_mut().unwrap().title = "Unsent title".into();
    item.pinned = true;
    item.root = project();
    state.reconcile(std::slice::from_ref(&item));
    let edit = state.edit.as_mut().unwrap();
    assert_eq!(edit.root, item.root);
    assert_eq!(edit.submit(Action::Pin).unwrap()["value"], false);
    item.pinned = false;
    state.reconcile(std::slice::from_ref(&item));
    let edit = state.edit.as_mut().unwrap();
    assert!(!edit.busy());
    assert_eq!(edit.title, "Unsent title");
    edit.title.clone_from(&item.title);
    for archived in [true, false] {
        let cmd = state
            .edit
            .as_mut()
            .unwrap()
            .submit(Action::Archive)
            .unwrap();
        assert_eq!(cmd["id"], "b");
        assert_eq!(cmd["value"], archived);
        item.archived = archived;
        state.reconcile(std::slice::from_ref(&item));
        assert!(state.edit.is_none());
        assert!(state.archived_open);
        state.edit = Some(Edit::new(&item));
    }
    state.reconcile(&[]);
    assert!(state.edit.is_none());
}

#[test]
fn project_results_require_both_identifiers_and_do_not_change_the_view() {
    let mut deck = Deck::default();
    deck.online(3);
    deck.active = "a".into();
    deck.library = open("b");
    deck.workers.insert("a".into(), (71, 1));
    deck.workers.insert("b".into(), (72, 2));
    let edit = deck.library.edit.as_mut().unwrap();
    edit.root = "relative/path".into();
    assert!(edit.submit(Action::Project).is_none());
    edit.root = project();
    let cmd = edit.submit(Action::Project).unwrap();
    assert_eq!(cmd["chat_id"], "b");
    assert_eq!(cmd["root"], project());
    let mut reply = json!({"type":"chat:project:result","chat_id":"a","request_id":cmd["request_id"],"ok":true});
    assert!(deck.ingest(reply.clone()).is_empty());
    reply["chat_id"] = json!("b");
    reply["request_id"] = json!("old");
    assert!(deck.ingest(reply.clone()).is_empty());
    assert!(deck.library.edit.as_ref().unwrap().busy());
    assert_eq!(deck.workers.len(), 2);
    reply["request_id"] = cmd["request_id"].clone();
    assert!(deck.ingest(reply.clone()).is_empty());
    assert_eq!(deck.active, "a");
    assert!(deck.library.edit.is_none());
    assert_eq!(deck.workers.len(), 1);
    assert!(deck.workers.contains_key("a"));
    assert!(deck.ingest(reply).is_empty());
}

#[test]
fn removing_a_project_can_be_rejected_and_then_confirmed_on_explicit_retry() {
    let mut deck = Deck::default();
    deck.online(4);
    deck.active = "a".into();
    let mut item = chat("a");
    item.root = project();
    let mut edit = Edit::new(&item);
    edit.root.clear();
    let cmd = edit.submit(Action::Project).unwrap();
    assert_eq!(cmd.get("root"), Some(&Value::Null));
    deck.library.edit = Some(edit);
    let mut reply = json!({"type":"chat:project:result","chat_id":"a","request_id":cmd["request_id"],"ok":false,"error":{"message":"Session busy"}});
    assert!(deck.ingest(reply.clone()).is_empty());
    let edit = deck.library.edit.as_mut().unwrap();
    assert_eq!(edit.error, "Session busy");
    let retry = edit.submit(Action::Project).unwrap();
    assert_ne!(retry["request_id"], cmd["request_id"]);
    reply["ok"] = json!(true);
    assert!(deck.ingest(reply.clone()).is_empty());
    reply["request_id"] = retry["request_id"].clone();
    assert_eq!(
        deck.ingest(reply),
        [json!({"type":"chat:session:get","id":"a"})]
    );
    assert!(deck.library.edit.is_none());
}

#[test]
fn failed_sends_timeouts_and_disconnects_do_not_replay_writes() {
    let mut state = open("a");
    let cmd = state.edit.as_mut().unwrap().submit(Action::Pin).unwrap();
    assert!(!state.failed(&json!({"request_id":"other"})));
    assert!(state.failed(&cmd));
    let edit = state.edit.as_mut().unwrap();
    assert!(!edit.busy() && !edit.error.is_empty());
    edit.submit(Action::Archive).unwrap();
    edit.pending.as_mut().unwrap().sent = Instant::now() - TIMEOUT;
    assert_eq!(state.tick(true), Some(json!({"type":"chat:sessions"})));
    assert!(state.tick(true).is_none());
    state.edit.as_mut().unwrap().submit(Action::Pin).unwrap();
    let search = search(&mut state, "violet");
    state.searching.as_mut().unwrap().1 = Instant::now() - TIMEOUT;
    assert!(state.tick(true).is_none());
    assert!(state.search_error && !state.failed(&search));
    state.offline();
    let edit = state.edit.as_ref().unwrap();
    assert!(!edit.busy() && !edit.error.is_empty());
    assert!(state.tick(false).is_none());
    assert!(state.tick(true).is_none());
    assert!(state.searching());
}
