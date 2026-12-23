use super::*;
use crate::{
    deck::{PendingTurn, turns::Item},
    library::Edit,
};
use uuid::Uuid;

fn moved(revision: i64) -> Value {
    json!({"id":"a","title":"A","project_rebind_required":true,"project":null,
    "project_revision":revision,"messages":[]})
}

fn list(deck: &mut Deck, row: Value) {
    deck.ingest(json!({"type":"chat:sessions","active_id":"a","items":[row]}));
}

fn load(deck: &mut Deck, row: Value) {
    let reads = deck.ingest(json!({"type":"chat:session","session":row}));
    let check = reads
        .iter()
        .find(|v| v["type"] == "chat:execution:get")
        .unwrap();
    deck.ingest(json!({"type":"chat:execution","session_id":"a","request_id":check["request_id"],
                       "queue":{"schema":"variant1.input-queue.v1","session_id":"a","revision":0,"items":[]}}));
}

fn path(name: &str) -> String {
    if cfg!(windows) {
        format!(r"C:\Notes 東京\{name}")
    } else {
        format!("/Notes 東京/{name}")
    }
}

fn open(revision: i64) -> Deck {
    let mut deck = Deck::default();
    deck.online(2);
    deck.bind_origin("desktop");
    deck.recovery.native = true;
    deck.active = "a".into();
    list(&mut deck, moved(revision));
    load(&mut deck, moved(revision));
    let mut edit = Edit::new(&deck.sessions[0]);
    edit.root = path("choice");
    deck.library.edit = Some(edit);
    deck
}

fn response(cmd: &Value, revision: i64) -> Value {
    json!({"type":"chat:project:result","ok":true,"request_id":cmd["request_id"],
        "chat_id":"a","project":{"root":path("canonical")},"project_revision":revision})
}

#[test]
fn a_matched_rejection_keeps_the_original_draft_through_the_folder_shortcut() {
    let mut d = open(3);
    d.library.edit = None;
    let draft = "A note with  spaces\n新しい行\n";
    d.chats.get_mut("a").unwrap().draft = draft.into();
    assert!(d.project_shortcut(true, None).is_some());
    assert!(d.project_shortcut(false, None).is_none());
    assert!(d.project_shortcut(true, Some("Another notice")).is_none());
    let cmd = d.submit().unwrap();
    assert!(d.project_shortcut(true, None).is_none());
    let mut rejection = json!({"type":"chat:rejected","session_id":"a","ticket_id":"unrelated",
        "error":"project_rebind_required","text":FOLDER_INSTRUCTION});
    assert!(d.ingest(rejection.clone()).is_empty());
    assert!(d.current().unwrap().pending.is_some());
    rejection["ticket_id"] = cmd["ticket_id"].clone();
    assert!(d.ingest(rejection).is_empty());
    let chat = d.current().unwrap();
    assert_eq!(chat.draft, draft);
    assert_eq!(chat.notice, FOLDER_INSTRUCTION);
    let row = d.project_shortcut(true, Some(&chat.notice)).unwrap();
    d.library.edit = Some(Edit::new(row));
    if d.folder_mode(true) == Folder::Refresh {
        assert_eq!(d.refresh_folder(true).len(), 2);
        list(&mut d, moved(3));
        load(&mut d, moved(3));
    }
    d.library.edit.as_mut().unwrap().root = path("new");
    let choice = d.choose_local_folder(true, false).unwrap();
    assert_eq!(
        d.ingest(response(&choice, 4)),
        vec![json!({"type":"chat:session:get","id":"a"})]
    );
    let chat = d.current().unwrap();
    assert!(chat.pending.is_none() && chat.notice.is_empty());
    assert_eq!(chat.draft, draft);
    assert!(d.project_shortcut(true, None).is_none());
}

#[test]
fn a_folder_hint_alone_cannot_expose_the_shortcut() {
    let mut d = open(2);
    list(&mut d, moved(3));
    assert!(d.project_shortcut(true, Some(FOLDER_INSTRUCTION)).is_none());
    load(&mut d, moved(3));
    d.recovery.native = false;
    assert!(d.project_shortcut(true, Some(FOLDER_INSTRUCTION)).is_none());
    d.recovery.native = true;
    load(&mut d, json!({"id":"a","project":null,"messages":[]}));
    assert!(d.project_shortcut(true, Some(FOLDER_INSTRUCTION)).is_none());
}

#[test]
fn a_guarded_change_is_bound_to_this_chat_and_consumes_the_displayed_revision() {
    for rev in [0, 1, i64::MAX - 1] {
        let mut d = open(rev);
        assert!(matches!(d.folder_mode(true),Folder::Select(r) if r==rev));
        assert!(!d.local_project(&d.sessions[0]));
        d.workers.insert("a".into(), (42, 1));
        let edit = d.library.edit.as_mut().unwrap();
        assert!(edit.submit(Action::Project).is_none());
        assert!(d.choose_local_folder(true, true).is_none());
        let cmd = d.choose_local_folder(true, false).unwrap();
        let id = Uuid::parse_str(cmd["request_id"].as_str().unwrap()).unwrap();
        assert_eq!(
            cmd,
            json!({"type":"chat:project:set","chat_id":"a","request_id":id.to_string(),
        "root":path("choice"),"expected_project_revision":rev})
        );
        assert!(d.choose_local_folder(true, false).is_none());
        let reply = response(&cmd, rev + 1);
        assert_eq!(
            d.ingest(reply.clone()),
            vec![json!({"type":"chat:session:get","id":"a"})]
        );
        assert!(d.notice.contains(&path("canonical")));
        assert!(d.library.edit.is_none() && d.workers.is_empty());
        assert!(d.ingest(reply).is_empty());
    }
}

#[test]
fn both_projections_must_describe_the_same_eligible_binding() {
    let mut ambiguous = open(3);
    ambiguous.ingest(json!({"type":"chat:sessions","items":[moved(3),moved(4)]}));
    assert!(ambiguous.choose_local_folder(true, false).is_none());
    for invalid in [
        json!(-1),
        json!(1.5),
        json!("2"),
        json!(true),
        Value::Null,
        json!(i64::MAX),
    ] {
        let mut row = moved(2);
        row["project_revision"] = invalid;
        let mut d = open(2);
        load(&mut d, row.clone());
        assert!(d.choose_local_folder(true, false).is_none());
        list(&mut d, row);
        assert!(d.choose_local_folder(true, false).is_none());
    }
    for mut row in [moved(2), moved(0)] {
        row["project"] = json!({"root":"/must-not-open","name":"hidden"});
        let item = Summary::from_list(&row);
        assert!(item.root.is_empty() && item.project.is_empty());
        assert!(item.binding == Binding::Unverified);
    }
    for key in ["project", "project_rebind_required", "project_revision"] {
        let mut d = open(2);
        let mut row = moved(2);
        row.as_object_mut().unwrap().remove(key);
        load(&mut d, row);
        assert!(d.choose_local_folder(true, false).is_none());
    }
}

#[test]
fn a_second_window_replacing_the_folder_during_review_discards_the_old_selection() {
    let mut d = open(4);
    let next = json!({"id":"a","title":"A","project":{"root":path("replacement")},"project_revision":5,"messages":[]});
    list(&mut d, next.clone());
    assert!(d.folder_mode(true) == Folder::Refresh);
    assert!(d.choose_local_folder(true, false).is_none());
    assert_eq!(d.library.edit.as_ref().unwrap().root, path("replacement"));
    load(&mut d, next);
    assert!(d.folder_mode(true) == Folder::Standard);
    let edit = d.library.edit.as_mut().unwrap();
    assert!(edit.submit(Action::Project).is_none());
    edit.root = path("ordinary");
    let command = edit.submit(Action::Project).unwrap();
    assert!(command.get("expected_project_revision").is_none());
    assert_eq!(command["root"], path("ordinary"));
}

#[test]
fn a_second_window_cannot_redirect_the_first_choice_or_downgrade_it_to_an_ordinary_set() {
    let mut d = open(4);
    d.library.edit.as_mut().unwrap().title = "Unsent title".into();
    d.chats.get_mut("a").unwrap().draft = "unsent prompt".into();
    list(&mut d, moved(5));
    assert!(d.library.edit.as_ref().unwrap().root.is_empty());
    assert!(d.choose_local_folder(true, false).is_none());
    assert_eq!(
        d.refresh_folder(true),
        vec![
            json!({"type":"chat:sessions"}),
            json!({"type":"chat:session:get","id":"a"})
        ]
    );
    load(&mut d, moved(5));
    assert!(d.choose_local_folder(true, false).is_none());
    d.library.edit.as_mut().unwrap().root = path("new selection");
    let cmd = d.choose_local_folder(true, false).unwrap();
    assert_eq!(cmd["expected_project_revision"], 5);
    let replacement = json!({"id":"a","title":"A","project":{"name":"external","root":path("elsewhere")},"project_revision":6});
    list(&mut d, replacement);
    assert!(d.ingest(response(&cmd, 6)).is_empty());
    let edit = d.library.edit.as_ref().unwrap();
    assert!(!edit.busy() && edit.root == path("elsewhere"));
    assert_eq!(edit.title, "Unsent title");
    assert_eq!(d.current().unwrap().draft, "unsent prompt");
    assert!(d.folder_mode(true) == Folder::Refresh);
    assert!(!d.local_project(&d.sessions[0]));
}

#[test]
fn refusal_and_malformed_receipts_never_retry_or_accept_a_binding() {
    for (key, value) in [
        ("chat_id", json!("b")),
        ("project_revision", json!(4)),
        ("project_revision", json!(6)),
        ("project_revision", json!(5.0)),
        ("project", json!({"root":"relative"})),
        ("project", Value::Null),
        ("project_rebind_required", json!(true)),
        ("error", json!({"message":"private reply"})),
        ("ok", json!(false)),
    ] {
        let mut d = open(4);
        let cmd = d.choose_local_folder(true, false).unwrap();
        let mut reply = response(&cmd, 5);
        reply["request_id"] = "different".into();
        assert!(d.ingest(reply.clone()).is_empty());
        assert!(d.library.edit.as_ref().unwrap().busy());
        reply["request_id"] = cmd["request_id"].clone();
        reply[key] = value;
        assert!(d.ingest(reply).is_empty());
        let e = d.library.edit.as_ref().unwrap();
        assert!(!e.busy() && !e.error.is_empty() && !e.error.contains("private"));
        assert!(e.root.is_empty() && d.notice.is_empty());
        assert!(d.choose_local_folder(true, false).is_none());
        assert!(d.refresh_folder(false).is_empty());
        assert_eq!(d.refresh_folder(true).len(), 2);
    }
}

#[test]
fn eligibility_requires_the_idle_current_main_window_and_a_confirmed_empty_queue() {
    let mut d = open(7);
    assert!(d.choose_local_folder(false, false).is_none());
    d.recovery.native = false;
    assert!(d.choose_local_folder(true, false).is_none());
    d.recovery.native = true;
    d.active = "other".into();
    assert!(d.choose_local_folder(true, false).is_none());
    d.active = "a".into();
    d.chats.get_mut("a").unwrap().pending = Some(PendingTurn::default());
    assert!(d.choose_local_folder(true, false).is_none());
    let chat = d.chats.get_mut("a").unwrap();
    chat.pending = None;
    chat.controls.synced = false;
    assert!(d.choose_local_folder(true, false).is_none());
    let controls = &mut d.chats.get_mut("a").unwrap().controls;
    controls.synced = true;
    controls.items.push(Item {
        ticket: "one".into(),
        state: "parked".into(),
        text: "draft".into(),
        follow_up: false,
    });
    assert!(d.choose_local_folder(true, false).is_none());
    d.offline();
    assert!(d.library.edit.as_ref().unwrap().root.is_empty());
    assert!(d.choose_local_folder(true, false).is_none());
}

#[test]
fn a_new_connection_requires_fresh_list_and_hydration_even_if_the_revision_matches() {
    for list_first in [true, false] {
        let mut d = open(7);
        d.online(3);
        assert!(d.library.edit.as_ref().unwrap().root.is_empty());
        if list_first {
            list(&mut d, moved(7));
        } else {
            load(&mut d, moved(7));
        }
        assert!(d.folder_mode(true) == Folder::Refresh);
        if list_first {
            load(&mut d, moved(7));
        } else {
            list(&mut d, moved(7));
        }
        assert!(d.folder_mode(true) == Folder::Select(7));
        assert!(d.choose_local_folder(true, false).is_none());
        d.library.edit.as_mut().unwrap().root = path("new choice");
        let cmd = d.choose_local_folder(true, false).unwrap();
        d.online(4);
        assert!(d.ingest(response(&cmd, 8)).is_empty());
        assert!(d.notice.is_empty());
    }
}

#[test]
fn a_timeout_requires_manual_refresh_and_an_unsolicited_read_is_not_a_retry() {
    let mut d = open(8);
    let cmd = d.choose_local_folder(true, false).unwrap();
    d.library
        .edit
        .as_mut()
        .unwrap()
        .pending
        .as_mut()
        .unwrap()
        .sent -= super::super::TIMEOUT;
    assert!(d.library.tick(true).is_none());
    assert!(d.ingest(response(&cmd, 9)).is_empty());
    list(&mut d, moved(8));
    load(&mut d, moved(8));
    assert!(matches!(d.folder_mode(true), Folder::Refresh));
    assert_eq!(d.refresh_folder(true).len(), 2);
    assert!(d.choose_local_folder(true, false).is_none());
    load(&mut d, moved(8));
    assert!(matches!(d.folder_mode(true), Folder::Select(8)));
    assert!(d.library.edit.as_ref().unwrap().root.is_empty());
}

#[test]
fn a_foreign_folder_can_only_be_replaced_with_a_local_absolute_path() {
    for s in [r"C:\my folder", r"c:/data/工作", r"D:\"] {
        assert!(local_folder(s, true) && !local_folder(s, false));
    }
    for s in ["/", "/dir/some notes", "/Library/資料"] {
        assert!(local_folder(s, false) && !local_folder(s, true));
    }
    for s in [
        "",
        ".",
        "relative",
        "//host/share",
        r"\\server\share",
        r"\\?\C:\dir",
        r"C:relative",
        r"C:\dir:stream",
        r"C:\a\..\b",
        "C:/data/../private",
        "C:/data//dir",
        "C:/data/NUL",
        "/a/../b",
        "/a/./b",
        "/a//b",
        "/a\nb",
        "/tmp/\u{202e}x",
    ] {
        assert!(!local_folder(s, true) && !local_folder(s, false), "{s:?}");
    }
}
