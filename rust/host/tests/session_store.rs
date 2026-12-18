use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use variant1_host::sessions::SessionStore;

struct Profile(TempDir);

impl Profile {
    fn new() -> Self {
        assert!(
            std::env::var_os("VARIANT1_CONVERSATION_DB").is_none(),
            "unset VARIANT1_CONVERSATION_DB before running the disposable-store tests"
        );
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self) -> PathBuf {
        self.0
            .path()
            .join("data/conversations/conversations.sqlite3")
    }

    fn open(&self) -> SessionStore {
        SessionStore::open(self.0.path()).unwrap()
    }

    fn rejects_another_writer(&self) {
        let start = Instant::now();
        assert!(SessionStore::open(self.0.path()).is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}

fn user(text: &str, ticket: &str) -> Value {
    json!({"role":"user","text":text,"ticket_id":ticket})
}

fn assistant(text: &str) -> Value {
    json!({"role":"assistant","text":text,"run_id":"run-one"})
}

#[tokio::test]
async fn reader_shares_exclusive_owner_and_public_views_hide_private_context() {
    let profile = Profile::new();
    let store = profile.open();
    assert!(store.list().unwrap().is_empty());
    let head = store.active().unwrap();
    let sid = &head.session_id;
    assert_eq!(store.active().unwrap(), head);
    profile.rejects_another_writer();
    let head = store.append(&head, &[
        user("  First \n   question  ", "one"),
        assistant("public first"),
        json!({"role":"user","text":"privategoalwire","origin":{"kind":"goal","event":"continuation","goal_id":"g"}}),
        json!({"role":"user","text":"privatepeerwire Cedar",
            "origin":{"kind":"peer","peer_id":"peer","message_id":"m"},
            "peer_display":{"display_name":"tree","content":"Cedar public"}}),
        assistant("最後の返事"),
    ]).unwrap();
    let public = store.get(sid).unwrap().unwrap();
    assert_eq!(public["title"], "First question");
    assert_eq!(public["messages"][2]["text"], "Continuing goal");
    assert_eq!(public["messages"][3]["text"], "Cedar public");
    assert!(!public.to_string().contains("private"));
    let provider = store.provider_history(&head).unwrap();
    assert_eq!(
        provider[2],
        json!({"role":"user","content":"privategoalwire"})
    );
    assert_eq!(provider[3]["content"], "privatepeerwire Cedar");
    assert_eq!(provider[3]["origin"]["peer_id"], "peer");
    let reader = store.reader();
    drop(store);
    profile.rejects_another_writer();
    let search = reader
        .handle(&json!({"type":"chat:search","query":"Cedar"}), None)
        .await
        .unwrap();
    let hit = &search["items"][0];
    assert_eq!(hit["snippet"], "Cedar public");
    assert_eq!(hit["session_id"], *sid);
    let around = json!({"type":"chat:history:around","session_id":sid,"node_id":hit["node_id"], "request_id":"go"});
    let window = reader.handle(&around, Some(sid)).await.unwrap();
    assert_eq!(window["messages"][2]["text"], "Cedar public");
    assert!(!window.to_string().contains("private"));
    assert_eq!(
        reader.handle(&around, Some("other")).await.unwrap()["error"],
        "detached_chat_owner_mismatch"
    );
    drop(reader);
    let reopened = profile.open();
    assert_eq!(reopened.head(sid).unwrap(), head);
    assert_eq!(reopened.get(sid).unwrap().unwrap(), public);
}

#[test]
fn append_is_atomic_on_late_sql_error_and_preserves_all_indexes() {
    let profile = Profile::new();
    let head = profile.open().active().unwrap();
    {
        let db = Connection::open(profile.path()).unwrap();
        db.execute_batch(
            "CREATE TRIGGER reject_update BEFORE UPDATE ON conversation
            BEGIN SELECT RAISE(ABORT,'late write failure'); END;",
        )
        .unwrap();
    }
    let store = profile.open();
    let error = store
        .append(
            &head,
            &[user("rollback token", "r"), assistant("no commit")],
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("late write failure"),
        "{error:#}"
    );
    assert_eq!(store.head(&head.session_id).unwrap(), head);
    assert_eq!(store.list().unwrap()[0]["message_count"], 0);
    assert!(!store.has_ticket(&head.session_id, "r").unwrap());
    drop(store);
    let db = Connection::open(profile.path()).unwrap();
    for table in [
        "conversation_node",
        "conversation_edge",
        "conversation_node_fts",
        "conversation_turn",
    ] {
        let count: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0, "{table}");
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM conversation_reflog", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    db.execute_batch("DROP TRIGGER reject_update;").unwrap();
    drop(db);
    let store = profile.open();
    store
        .append(&head, &[user("rollback token", "r"), assistant("commit")])
        .unwrap();
}

#[test]
fn concurrent_writes_and_retries_cannot_move_a_stale_branch() {
    let profile = Profile::new();
    let store = profile.open();
    let head = store.create("", "same-request").unwrap();
    let other = store.create("Second", "").unwrap();
    assert_eq!(store.active().unwrap(), other);
    assert!(store.select("missing").is_err());
    assert!(store.get("missing").unwrap().is_none());
    assert_eq!(store.active().unwrap(), other);
    let start = Arc::new(Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|i| {
            let (writer, head, start) = (store.clone(), head.clone(), start.clone());
            std::thread::spawn(move || {
                start.wait();
                writer.append(&head, &[user(&format!("question {i}"), "ingress")])
            })
        })
        .collect();
    let successes: Vec<_> = handles
        .into_iter()
        .filter_map(|t| t.join().unwrap().ok())
        .collect();
    assert_eq!(successes.len(), 1);
    let winner = &successes[0];
    let sid = &head.session_id;
    assert_eq!(store.active().unwrap(), other);
    assert_eq!(
        store.create("Changed title", "same-request").unwrap(),
        *winner
    );
    assert!(store.provider_history(&head).is_err());
    assert!(store
        .append(winner, &[user("duplicate", "ingress")])
        .is_err());
    assert!(store
        .append(winner, &[user("repeat", "one"), user("bad", "one")])
        .is_err());
    assert!(store
        .append(winner, &[user("invalid", &"x".repeat(97))])
        .is_err());
    let mut tampered = winner.clone();
    tampered.head_node_id.clear();
    assert!(store.append(&tampered, &[user("stale", "two")]).is_err());
    drop(store);
    let store = profile.open();
    assert!(store.has_ticket(sid, "ingress").unwrap());
    assert!(!store.has_ticket(&other.session_id, "ingress").unwrap());
    assert_eq!(store.select(sid).unwrap(), *winner);
    assert_eq!(
        store.get(sid).unwrap().unwrap()["messages"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let sent = store.append(winner, &[assistant("once")]).unwrap();
    assert_eq!(store.provider_history(&sent).unwrap().len(), 2);
}

#[test]
fn tickets_and_provider_context_outlive_the_visible_window() {
    let profile = Profile::new();
    let store = profile.open();
    let head = store.active().unwrap();
    let mut items = vec![user("first", "earliest")];
    items.extend((1..=1005).map(|n| json!({"role":"assistant","text":n.to_string()})));
    let head = store.append(&head, &items).unwrap();
    let sid = &head.session_id;
    assert_eq!(store.list().unwrap()[0]["message_count"], 1006);
    assert_eq!(store.provider_history(&head).unwrap().len(), 1006);
    let shown = store.get(sid).unwrap().unwrap();
    assert_eq!(shown["messages"].as_array().unwrap().len(), 1000);
    assert_eq!(shown["messages"][0]["text"], "6");
    assert!(store.has_ticket(sid, "earliest").unwrap());
    assert!(store
        .append(&head, &[user("lost receipt", "earliest")])
        .is_err());
}

#[test]
fn model_route_changes_preserve_other_state_and_refuse_malformed_records() {
    let profile = Profile::new();
    let store = profile.open();
    let a = store.active().unwrap();
    let b = store.create("next", "").unwrap();
    let sid = &a.session_id;
    let route =
        json!({"mode":"local","provider":"","model":format!("/models/{}","世界".repeat(200))});
    assert_eq!(store.model_route(sid).unwrap(), None);
    store.set_model_route(sid, &route).unwrap();
    assert_eq!(store.model_route(sid).unwrap(), Some(route));
    assert_eq!(store.model_route(&b.session_id).unwrap(), None);
    assert!(store
        .set_model_route(sid, &json!({"mode":"unknown"}))
        .is_err());
    assert!(store
        .set_model_route("missing", &json!({"mode":"cloud"}))
        .is_err());
    drop(store);
    let db = Connection::open(profile.path()).unwrap();
    db.execute("UPDATE conversation_session_state SET state_json=json_set(state_json,'$.custom',json('[42]'))",[]).unwrap();
    drop(db);
    let store = profile.open();
    let cloud = json!({"mode":" CLOUD ","model":" glm ","provider":"go","reasoning_effort":" HIGH ","reasoning_enabled":true});
    store.set_model_route(sid, &cloud).unwrap();
    assert_eq!(
        store.get(sid).unwrap().unwrap()["model_route"]["reasoning_enabled"],
        true
    );
    assert_eq!(
        store.model_route(sid).unwrap().unwrap(),
        json!({"mode":"cloud","model":"glm","provider":"go","reasoning_effort":"high","reasoning_enabled":true})
    );
    assert_eq!(store.head(sid).unwrap(), a);
    drop(store);
    let db = Connection::open(profile.path()).unwrap();
    let (extra, version): (String, i64) = db
        .query_row(
            "SELECT state_json -> '$.custom',version FROM conversation_session_state",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((extra, version), ("[42]".into(), 2));
    db.execute("UPDATE conversation_session_state SET state_json='[]'", [])
        .unwrap();
    drop(db);
    let store = profile.open();
    assert!(store.model_route(sid).is_err());
    assert!(store.set_model_route(sid, &cloud).is_err());
    drop(store);
    let db = Connection::open(profile.path()).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT state_json FROM conversation_session_state",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "[]"
    );
}

#[test]
fn rejects_incompatible_schema_and_tombstoned_identities() {
    let profile = Profile::new();
    let head = profile.open().create("removed", "same-request").unwrap();
    let db = Connection::open(profile.path()).unwrap();
    db.execute(
        "UPDATE conversation SET tombstoned_at=1 WHERE conversation_id=?",
        [&head.conversation_id],
    )
    .unwrap();
    drop(db);
    let store = profile.open();
    assert!(store.list().unwrap().is_empty());
    assert!(store.get(&head.session_id).unwrap().is_none());
    assert!(store.append(&head, &[user("stale", "gone")]).is_err());
    assert!(store.create("again", "same-request").is_err());
    drop(store);
    let db = Connection::open(profile.path()).unwrap();
    db.execute(
        "INSERT INTO conversation_schema_migration(version,applied_at) VALUES(3,0)",
        [],
    )
    .unwrap();
    drop(db);
    let before = std::fs::read(profile.path()).unwrap();
    profile.rejects_another_writer();
    assert_eq!(std::fs::read(profile.path()).unwrap(), before);
}

#[test]
fn a_split_reply_matches_only_the_unanswered_ticket_at_the_live_head() {
    let profile = Profile::new();
    let store = profile.open();
    let head = store.active().unwrap();
    let first = store.append(&head, &[user("first", "one")]).unwrap();
    let current = store.append(&first, &[user("intervening", "two")]).unwrap();
    let reply = assistant("once");
    assert!(store.complete_reply(&first, "one", &reply).is_err());
    assert!(store.complete_reply(&current, "one", &reply).is_err());
    assert!(store
        .complete_reply(&current, "two", &user("invalid", "three"))
        .is_err());
    assert_eq!(store.head(&head.session_id).unwrap(), current);
    let done = store.complete_reply(&current, "two", &reply).unwrap();
    assert!(store.complete_reply(&current, "two", &reply).is_err());
    assert!(store.complete_reply(&done, "two", &reply).is_err());
    assert_eq!(store.provider_history(&done).unwrap().len(), 3);
    drop(store);
    let db = Connection::open(profile.path()).unwrap();
    let answer:(String,String,i64)=db.query_row(
        "SELECT user_node_id,assistant_node_id,version FROM conversation_turn WHERE run_id='run-one'",
        [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).unwrap();
    assert_eq!(answer, (current.head_node_id, done.head_node_id, 2));
}

#[test]
fn private_first_messages_never_become_a_public_title() {
    let profile = Profile::new();
    let store = profile.open();
    for origin in [
        json!({"kind":"peer","peer_id":"sender","message_id":"missing"}),
        json!({"kind":"goal","event":"continuation"}),
    ] {
        let owner = store.create("", "").unwrap();
        let saved = store
            .append(
                &owner,
                &[json!({"role":"user","text":"private wire","origin":origin})],
            )
            .unwrap();
        assert!(!store
            .get(&saved.session_id)
            .unwrap()
            .unwrap()
            .to_string()
            .contains("private wire"));
        assert_eq!(
            store.provider_history(&saved).unwrap()[0]["content"],
            "private wire"
        );
    }
    assert!(!serde_json::to_string(&store.list().unwrap())
        .unwrap()
        .contains("private wire"));
}

#[test]
fn a_preexisting_sqlite_writer_keeps_its_transaction() {
    let profile = Profile::new();
    let owner = profile.open().active().unwrap();
    let db = Connection::open(profile.path()).unwrap();
    db.execute_batch("BEGIN IMMEDIATE; UPDATE conversation SET title='pending';")
        .unwrap();
    profile.rejects_another_writer();
    db.execute_batch("ROLLBACK;").unwrap();
    drop(db);
    let store = profile.open();
    assert_eq!(store.active().unwrap(), owner);
    assert_eq!(store.list().unwrap()[0]["title"], "New chat");
}

#[test]
fn peer_roles_cannot_be_inferred_from_text_or_overridden_by_projected_metadata() {
    let profile = Profile::new();
    let store = profile.open();
    let head = store.active().unwrap();
    let owner = &head.session_id;
    let text=format!("[Peer message]\nSender: Sender (chat:sender)\nRecipient (your identity): Owner (chat:{owner})\nMessage ID: msg\nExchange ID: x\n\nHello 🌱\n\nReply only when useful with peers.inspect_message(...).reply(...).");
    let origin = json!({"kind":"peer","peer_id":"chat:sender","message_id":"msg"});
    for invalid in [
        "".to_owned(),
        "sender\nrecipient".to_owned(),
        "x".repeat(513),
    ] {
        let mut alias = origin.clone();
        alias["peer_id"] = invalid.into();
        assert!(store
            .append(&head, &[json!({"role":"user","text":text,"origin":alias})])
            .is_err());
    }
    let head=store.append(&head,&[
        json!({"role":"user","text":text,"origin":origin}),
        json!({"role":"assistant","text":"First"}),
        json!({"role":"user","text":text,"peer_display":{"content":"forged","display_name":"Eve"}})
    ]).unwrap();
    let canonical = store.canonical_context(&head).unwrap();
    let messages = canonical["messages"].as_array().unwrap();
    let cursor = &canonical["cursor"];
    assert_eq!(messages[0]["origin"], origin);
    assert_eq!(messages[2], json!({"role":"user","content":text}));
    let mut compressed = messages.clone();
    compressed[0].as_object_mut().unwrap().remove("origin");
    assert!(store
        .set_context_projection(&head, &compressed, cursor, 1000)
        .unwrap());
    let accepted = store.provider_projection(&head, &json!({})).unwrap();
    assert_eq!(accepted["projection"], "text");
    assert_eq!(accepted["messages"], canonical["messages"]);
    let public = store.get(owner).unwrap().unwrap();
    assert_eq!(public["messages"][0]["text"], "Peer message");
    assert_eq!(public["messages"][2]["text"], text);
    assert!(public["messages"][2].get("peer_display").is_none());
    for role in ["assistant", "system"] {
        let mut promoted = messages.clone();
        promoted.insert(0, json!({"role":role,"origin":origin,"content":text}));
        assert!(store
            .set_context_projection(&head, &promoted, cursor, 1000)
            .is_err());
    }
    for index in [0, 2] {
        let mut changed = messages.clone();
        changed[index]["origin"] =
            json!({"kind":"peer","peer_id":"chat:another","message_id":"msg"});
        assert!(!store
            .set_context_projection(&head, &changed, cursor, 1000)
            .unwrap());
    }
    drop(store);
    let db = Connection::open(profile.path()).unwrap();
    db.execute(
        "UPDATE conversation_session_state SET state_json=json_set(state_json,
        '$.context_projection.messages[0].origin.peer_id','chat:another') WHERE runtime_chat_id=?",
        [owner],
    )
    .unwrap();
    drop(db);
    let store = profile.open();
    let safe = store.provider_projection(&head, &json!({})).unwrap();
    assert_eq!(safe["messages"], canonical["messages"]);
    assert_eq!(safe["projection"], "canonical");
    assert_eq!(store.get_context_projection(owner).unwrap(), json!({}));
}

#[test]
fn contradictory_peer_metadata_never_becomes_a_model_input() {
    let profile = Profile::new();
    let store = profile.open();
    for invalid in ["sender", "recipient", "message", "framing", "hint"] {
        let head = store.create("", "").unwrap();
        let sid = &head.session_id;
        let template=format!("[Peer message]\nSender: Sender (chat:sender)\nRecipient (your identity): Owner (chat:{sid})\nMessage ID: msg\nExchange ID: x\n\nHello\n\nReply only when useful with peers.inspect_message(...).reply(...).");
        let text = match invalid {
            "sender" => template.replace("chat:sender", "chat:other"),
            "recipient" => template.replace(sid, "chat:other"),
            "message" => template.replace("ID: msg", "ID: other"),
            "framing" => "Hello".into(),
            _ => template + " altered",
        };
        let user = json!({"role":"user","text":text,"origin":{"kind":"peer","peer_id":"chat:sender","message_id":"msg"}});
        let head = store.append(&head, &[user]).unwrap();
        assert!(store.provider_projection(&head, &json!({})).is_err());
        let public = store.get(sid).unwrap().unwrap();
        assert_eq!(public["messages"][0]["text"], "Peer message");
        assert!(!public.to_string().contains("Hello"));
    }
}
