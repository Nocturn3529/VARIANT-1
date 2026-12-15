use super::*;
use crate::deck::{PendingTurn, attachments::File, turns::Item};

const TITLE: &str = "Notes · 東京";
const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

fn open() -> Deck {
    let mut d = Deck::default();
    d.online(3);
    d.bind_origin("desktop");
    d.recovery.native = true;
    d.session_delete_review = true;
    d.active = "a".into();
    d.ingest(json!({"type":"chat:sessions","active_id":"a","items":[
        {"id":"a","title":TITLE},{"id":"b","title":"Branch","archived":true},
        {"id":"c","title":"Other"}]}));
    let reads = d.ingest(json!({"type":"chat:session","session":{"id":"a","messages":[]}}));
    let key = reads
        .iter()
        .find(|v| v["type"] == "chat:execution:get")
        .unwrap();
    d.ingest(
        json!({"type":"chat:execution","session_id":"a","request_id":key["request_id"],
        "queue":{"schema":"variant1.input-queue.v1","session_id":"a","revision":0,"items":[]}}),
    );
    d.library.edit = Some(Edit::new(&d.sessions[0]));
    d
}

fn reply(cmd: &Value) -> Value {
    let review = cmd["type"] == "chat:delete:review";
    let mut r = json!({"type":"chat:delete:result","id":"a","request_id":cmd["request_id"],
        "action":if review {"review"} else {"confirm"},"ok":true,"review_id":TOKEN,
        "scope":"conversation","affected":["b","a"],"title":TITLE});
    if review {
        r["expires_in_ms"] = json!(30000);
    } else {
        r["cleanup_pending"] = json!(false);
        r["next_id"] = json!("c");
    }
    r
}

fn uuid(cmd: &Value) {
    let id = cmd["request_id"].as_str().unwrap();
    let parsed = Uuid::parse_str(id).unwrap();
    assert_eq!(parsed.get_version_num(), 4);
    assert_eq!(parsed.to_string(), id);
}

fn reviewing() -> (Deck, Value) {
    let mut d = open();
    let request = d.review_delete(true).unwrap();
    uuid(&request);
    assert_eq!(
        request,
        json!({"type":"chat:delete:review","id":"a","request_id":request["request_id"]})
    );
    assert!(d.review_delete(true).is_none());
    assert!(d.confirm_delete(true, Instant::now()).is_none());
    (d, reply(&request))
}

fn ready() -> (Deck, Value) {
    let (mut d, response) = reviewing();
    assert!(d.delete_result(&response, Instant::now()).is_none());
    let review = d.deletion.review().unwrap();
    assert_eq!(review.title, TITLE);
    assert_eq!(review.affected, ["b", "a"]);
    assert!(!review.branch);
    (d, response)
}

fn confirming() -> (Deck, Value) {
    let (mut d, review) = ready();
    let cmd = d.confirm_delete(true, Instant::now()).unwrap();
    uuid(&cmd);
    assert_ne!(cmd["request_id"], review["request_id"]);
    assert_eq!(
        cmd,
        json!({"type":"chat:delete:confirm","id":"a","request_id":cmd["request_id"],
        "review_id":TOKEN,"approved":true})
    );
    assert!(d.confirm_delete(true, Instant::now()).is_none());
    assert!(d.review_delete(true).is_none());
    assert!(d.navigate(Some("c")).is_none());
    assert!(!d.ready());
    (d, reply(&cmd))
}

fn next_list() -> Value {
    json!({"type":"chat:sessions","active_id":"c","items":[{"id":"c","title":"Other"}]})
}

fn next_chat() -> Value {
    json!({"type":"chat:session","session":{"id":"c","messages":[]}})
}

#[test]
fn only_idle_current_main_allows_a_review() {
    for i in 0..13 {
        let mut d = open();
        match i {
            0 => d.session_delete_review = false,
            1 => d.recovery.native = false,
            2 => d.epoch = 0,
            3 => d.active = "b".into(),
            4 => d.library.edit.as_mut().unwrap().title = "New".into(),
            5 => d.library.edit.as_mut().unwrap().root = "Changed".into(),
            6 => d.sessions[0].archived = true,
            7 => d.sessions.push(d.sessions[0].clone()),
            8 => d.chats.get_mut("a").unwrap().pending = Some(PendingTurn::default()),
            9 => d.chats.get_mut("a").unwrap().draft = " ".into(),
            10 => d.chats.get_mut("a").unwrap().controls.synced = false,
            11 => d.library.edit = None,
            _ => d.switching = Some(("x".into(), Instant::now())),
        }
        assert!(d.review_delete(true).is_none());
    }
    assert!(open().review_delete(false).is_none());
}

#[test]
fn title_receipt_scope_ids_and_expiry_are_exact() {
    for (field, value) in [
        ("scope", json!("chat")),
        ("title", json!("edited")),
        ("affected", json!([])),
        ("affected", json!(["b"])),
        ("affected", json!(["a", "a"])),
        ("affected", json!(["a", "other"])),
        ("affected", json!(["a", 1])),
        ("affected", json!(["a", " b"])),
        ("affected", json!(["a", "b\n"])),
        ("affected", json!(["a", "q".repeat(257)])),
        ("affected", json!(vec!["a"; 257])),
        ("expires_in_ms", json!(30001)),
        ("expires_in_ms", json!(30000.0)),
        ("review_id", json!("A".repeat(48))),
        ("review_id", json!("c".repeat(47))),
        ("ok", json!(1)),
        ("unexpected", Value::Null),
        ("request_id", json!("late")),
        ("id", json!("b")),
        ("action", json!("confirm")),
    ] {
        let (mut d, mut msg) = reviewing();
        msg[field] = value;
        assert!(d.delete_result(&msg, Instant::now()).is_none());
        assert!(d.confirm_delete(true, Instant::now()).is_none(), "{field}");
        assert_eq!(d.sessions.len(), 3);
    }
    assert!(!valid_id(" \t"));
    assert!(!valid_id("left\u{202e}right"));
    assert!(valid_id(&"界".repeat(256)));
    assert!(!visible(&"界".repeat(513), 512));
}

#[test]
fn single_branch_and_full_conversation_limits_are_accepted_without_reordering() {
    for count in [1, 256] {
        let (mut d, mut msg) = reviewing();
        let mut ids = vec!["a".to_owned()];
        for index in 1..count {
            let id = format!("child-{index}");
            d.sessions.push(Summary {
                id: id.clone(),
                title: format!("Child {index}"),
                archived: true,
                ..Default::default()
            });
            ids.push(id);
        }
        msg["scope"] = json!(if count == 1 { "branch" } else { "conversation" });
        msg["affected"] = json!(ids);
        assert!(d.delete_result(&msg, Instant::now()).is_none());
        let review = d.deletion.review().unwrap();
        assert_eq!(review.branch, count == 1);
        assert_eq!(review.affected, ids);
        let cmd = d.confirm_delete(true, Instant::now()).unwrap();
        let mut confirmed = reply(&cmd);
        confirmed["scope"] = msg["scope"].clone();
        confirmed["affected"] = msg["affected"].clone();
        assert_eq!(d.delete_result(&confirmed, Instant::now()).unwrap(), ids);
        assert_eq!(d.sessions.len(), 2);
    }
}

#[test]
fn filtered_sibling_must_be_listed_once_and_free_from_drafts_or_work() {
    for i in 0..9 {
        let (mut d, _) = ready();
        let b = d.chats.entry("b".into()).or_default();
        match i {
            0 => b.draft = "unsent".into(),
            1 => b
                .files
                .add(vec![
                    File::from_bytes("note.txt", b"draft".to_vec()).unwrap(),
                ])
                .unwrap(),
            2 => b.pending = Some(PendingTurn::default()),
            3 => b.controls.items.push(Item {
                ticket: "q".into(),
                text: "msg".into(),
                state: "parked".into(),
                follow_up: true,
            }),
            4 => {
                d.sessions.remove(1);
            }
            5 => d.sessions.push(d.sessions[1].clone()),
            6 => d.sessions[0].title = "renamed".into(),
            7 => d.epoch += 1,
            _ => {}
        }
        assert!(d.confirm_delete(i != 8, Instant::now()).is_none());
        assert!(d.confirm_delete(true, Instant::now()).is_none());
        if i == 0 {
            assert_eq!(d.chats["b"].draft, "unsent");
        }
        if i == 1 {
            assert!(!d.chats["b"].files.is_empty());
        }
    }
}

#[test]
fn back_timeout_navigation_and_socket_change_consume_the_proof() {
    for i in 0..6 {
        let (mut d, old) = ready();
        match i {
            0 => d.deletion.back(),
            1 => d.deletion.expire(Instant::now() + TTL),
            2 => {
                d.navigate(Some("c"));
            }
            3 => d.offline(),
            4 => {
                d.online(4);
            }
            _ => {
                d.ingest(next_list());
            }
        }
        assert!(d.delete_result(&old, Instant::now()).is_none());
        assert!(d.confirm_delete(true, Instant::now()).is_none());
        assert!(!d.deletion.committing());
    }
    let (mut d, response) = reviewing();
    d.deletion.back();
    let next = d.review_delete(true).unwrap();
    assert_ne!(next["request_id"], response["request_id"]);
    assert!(d.delete_result(&response, Instant::now()).is_none());
    assert!(d.deletion.review().is_none());
}

#[test]
fn confirmation_requires_the_identical_ordered_scope_and_a_different_fallback() {
    for (field, value) in [
        ("scope", json!("branch")),
        ("review_id", json!("1".repeat(48))),
        ("title", json!("different")),
        ("affected", json!(["a", "b"])),
        ("affected", json!(["a"])),
        ("next_id", json!("b")),
        ("next_id", json!("bad ")),
        ("cleanup_pending", json!(1)),
        ("ok", json!("yes")),
        ("extra", Value::Null),
    ] {
        let (mut d, mut msg) = confirming();
        msg[field] = value;
        assert!(d.delete_result(&msg, Instant::now()).is_none());
        assert_eq!(d.deletion.problem(), Some(UNKNOWN));
        assert_eq!(d.sessions.len(), 3);
        assert_eq!(d.active, "a");
    }
}

#[test]
fn refused_or_unsettled_confirmation_requires_manual_refresh_and_cannot_replay() {
    for (code, expected) in [
        ("busy", BUSY),
        ("unavailable", STALE),
        ("stale", STALE),
        ("unconfirmed", UNKNOWN),
        ("unknown", UNKNOWN),
    ] {
        let (mut d, msg) = confirming();
        assert!(
            d.delete_result(
                &json!({"type":"chat:delete:result","id":"a","request_id":msg["request_id"],
            "action":"confirm","ok":false,"reason_code":code}),
                Instant::now()
            )
            .is_none()
        );
        assert_eq!(d.deletion.problem(), Some(expected));
        assert!(d.delete_result(&msg, Instant::now()).is_none());
        d.deletion.back();
        assert!(d.review_delete(true).is_none());
        assert_eq!(d.deletion.refresh(), Some(json!({"type":"chat:sessions"})));
        assert!(d.deletion.refresh().is_none());
        d.ingest(next_list());
        assert!(d.deletion.warning().is_none());
        assert!(d.library.edit.is_none());
    }
    for i in 0..3 {
        let (mut d, msg) = confirming();
        match i {
            0 => d.deletion.expire(Instant::now() + TTL),
            1 => d.offline(),
            _ => {
                d.failed_send(&json!({"type":"chat:delete:confirm","request_id":msg["request_id"]}))
            }
        }
        assert_eq!(d.deletion.problem(), Some(UNKNOWN));
        assert!(d.delete_result(&msg, Instant::now()).is_none());
        assert!(d.chats.contains_key("a"));
    }
}

#[test]
fn successful_confirmation_retires_only_reviewed_chats_and_opens_the_supplied_session_once() {
    for cleanup in [true, false] {
        let (mut d, mut response) = confirming();
        d.workers.insert("a".into(), (22, 1));
        d.workers.insert("c".into(), (23, 1));
        d.chats.entry("c".into()).or_default().draft = "keep".into();
        response["cleanup_pending"] = json!(cleanup);
        assert_eq!(
            d.delete_result(&response, Instant::now()).unwrap(),
            ["b", "a"]
        );
        assert!(d.delete_result(&response, Instant::now()).is_none());
        assert!(d.library.edit.is_none());
        assert_eq!(d.sessions.len(), 1);
        assert!(!d.chats.contains_key("a") && !d.workers.contains_key("a"));
        assert!(d.workers.contains_key("c"));
        assert!(d.ingest(next_list()).is_empty());
        assert_eq!(d.active, "c");
        let reads = d.ingest(next_chat());
        assert!(reads.iter().all(|cmd| !matches!(
            cmd["type"].as_str(),
            Some("chat" | "chat:session:get" | "chat:delete:confirm")
        )));
        assert!(d.ready());
        assert_eq!(d.chats["c"].draft, "keep");
        assert!(!d.deletion.active());
        assert_eq!(d.notice.contains("still"), cleanup);
    }
}

#[test]
fn missing_or_conflicting_fallback_is_distinct_from_a_lost_confirmation() {
    for i in 0..8 {
        let (mut d, response) = confirming();
        assert!(d.delete_result(&response, Instant::now()).is_some());
        if i >= 4 {
            assert!(d.ingest(next_list()).is_empty());
        }
        let wrong = match i {
            0 => next_chat(),
            1 => json!({"type":"chat:sessions","active_id":"other","items":[{"id":"c"}]}),
            2 => json!({"type":"chat:sessions","active_id":"c","items":[{"id":"c"},{"id":"a"}]}),
            3 => json!({"type":"chat:sessions","active_id":"c","items":[{"id":"c"},{"id":"c"}]}),
            4 => json!({"type":"chat:session","session":{"id":"wrong","messages":[]}}),
            5 => json!({"type":"chat:session","session":{"id":"c","messages":true}}),
            6 => json!({"type":"chat:session","session":{"id":"c","messages":[]},"navigation":{}}),
            _ => {
                d.deletion.expire(Instant::now() + TTL);
                Value::Null
            }
        };
        assert!(d.ingest(wrong).is_empty());
        assert_eq!(d.deletion.problem(), Some(NAVIGATION));
        assert!(!d.chats.contains_key("a"));
        assert!(d.ingest(next_list()).is_empty());
        assert!(d.ingest(next_chat()).is_empty());
        assert!(!d.ready());
        assert_eq!(d.deletion.refresh(), Some(json!({"type":"chat:sessions"})));
        assert_eq!(
            d.ingest(next_list()),
            [json!({"type":"chat:session:get","id":"c"})]
        );
        d.ingest(next_chat());
        assert!(d.ready() && !d.deletion.active());
    }
}
