use serde_json::{json, Value};
use std::path::Path;
use tempfile::tempdir;
use variant1_host::{peers::PeerService, sessions::SessionStore};

fn chats(profile: &Path) -> (SessionStore, String, String, String) {
    assert!(std::env::var_os("VARIANT1_CONVERSATION_DB").is_none());
    let store = SessionStore::open(profile).unwrap();
    let a = store.create("Málaga", "a").unwrap().session_id;
    let b = store.create("Straße", "b").unwrap().session_id;
    let c = store.create("Zebra", "c").unwrap().session_id;
    (store, a, b, c)
}

fn notice(a: &str, b: &str, id: &str) -> Value {
    json!({"type":"peers:send","chat_id":a,"peer_id":format!("chat:{b}"),"request_id":id,
        "message_kind":"notice","text":"  hello 🪴  "})
}

fn legacy(root: &Path) -> rusqlite::Connection {
    let path = root.join("data/astb/astb.sqlite3");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        &include_str!("../src/peers/schema.sql")
            .replace("claim_connection_id TEXT NOT NULL DEFAULT '',", ""),
    )
    .unwrap();
    db.execute_batch(
        "CREATE TABLE astb_fixture(id INTEGER PRIMARY KEY, content TEXT);
        INSERT INTO astb_fixture VALUES(1,'unchanged');",
    )
    .unwrap();
    db
}

#[tokio::test]
async fn legacy_reads_and_atomic_inbox_migration_do_not_mutate_other_domains() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let (store, a, b, _) = chats(root);
    let service = PeerService::open(root, &store).unwrap();
    let db = legacy(root);
    db.execute("INSERT INTO peer_message(message_id,exchange_id,sender_peer_id,target_peer_id,content,delivery,state,revision,created_at,updated_at)
        VALUES('prior','prior',?,?,'old','steer','observed',1,1,1)",[format!("chat:{a}"),format!("chat:{b}")]).unwrap();
    db.execute("UPDATE peer_clock SET revision=1", []).unwrap();
    let columns = || {
        db.query_row(
            "SELECT count(*) FROM pragma_table_info('peer_message')
        WHERE name IN ('claim_connection_id','message_kind')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    assert_eq!(columns(), 0);
    let prior = service
        .read_for_chat(
            &b,
            &json!({"operation":"inspect_message","message_id":"prior"}),
            &[],
        )
        .unwrap();
    assert_eq!(prior["message_kind"], "request");
    assert_eq!(prior["claim_connection_id"], "");
    assert_eq!(columns(), 0);
    let created = service
        .handle(&notice(&b, &a, "new"), None, &[])
        .await
        .unwrap();
    assert_eq!(created["ok"], true, "{created}");
    assert_eq!(columns(), 2);
    assert_eq!(created["result"]["revision"], 3);
    assert_eq!(
        db.query_row("SELECT content FROM astb_fixture", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "unchanged"
    );
    assert_eq!(
        service
            .read_for_chat(
                &a,
                &json!({"operation":"inspect_message","message_id":"prior"}),
                &[]
            )
            .unwrap(),
        prior
    );
    let competing = PeerService::open(root, &store).unwrap();
    let denied = competing
        .handle(&notice(&b, &a, "other"), None, &[])
        .await
        .unwrap();
    assert_eq!(denied["error"]["commit_state"], "not_committed");
    drop(service);
    assert_eq!(
        competing
            .handle(&notice(&b, &a, "other"), None, &[])
            .await
            .unwrap()["ok"],
        true
    );
}

#[tokio::test]
async fn trigger_rejection_and_interrupted_schema_update_leave_no_peer_mutations() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let (store, a, b, _) = chats(root);
    let service = PeerService::open(root, &store).unwrap();
    let db = legacy(root);
    db.execute_batch(
        "CREATE TRIGGER side_effect AFTER UPDATE ON peer_clock
        BEGIN UPDATE astb_fixture SET content='triggered'; END;",
    )
    .unwrap();
    let denied = service
        .handle(&notice(&a, &b, "fail"), None, &[])
        .await
        .unwrap();
    assert_eq!(denied["error"]["commit_state"], "not_committed");
    assert_eq!(
        db.query_row("SELECT content FROM astb_fixture", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "unchanged"
    );
    db.execute_batch("DROP TRIGGER side_effect; CREATE TABLE peer_message_reply(id TEXT);")
        .unwrap();
    let denied = service
        .handle(&notice(&a, &b, "fail"), None, &[])
        .await
        .unwrap();
    assert_eq!(denied["error"]["commit_state"], "not_committed");
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM pragma_table_info('peer_message') WHERE name IN
        ('claim_connection_id','message_kind')",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT revision FROM peer_clock", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn inspect_projects_only_the_exact_recipient_ticket_and_settlement() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let (store, a, b, c) = chats(root);
    let service = PeerService::open(root, &store).unwrap();
    let db = legacy(root);
    let sender = format!("chat:{a}");
    let recipient = format!("chat:{b}");
    db.execute("INSERT INTO peer_message(message_id,exchange_id,sender_peer_id,target_peer_id,content,delivery,
        delivery_ticket_id,state,revision,created_at,updated_at)
        VALUES('m','m',?,?,'request','steer','t','queued',1,1,1)",(&sender,&recipient)).unwrap();
    db.execute_batch(r#"
        CREATE TABLE astb_input_ticket(ticket_id TEXT,chat_id TEXT,source TEXT,client_id TEXT,state TEXT,
            run_id TEXT,proof_json TEXT,error TEXT);
        CREATE TABLE astb_run_settlement(sequence INTEGER PRIMARY KEY,chat_id TEXT,admission_id TEXT,run_id TEXT,
            receipt_json TEXT,final_reply TEXT,reply_truncated INTEGER);
    "#).unwrap();
    let proof = json!({"admission_id":"admitted","run_id":"run"});
    db.execute(
        "INSERT INTO astb_input_ticket VALUES('t',?,?,'peer-message:m','completed','run',?,'')",
        (&b, format!("peer:{sender}"), proof.to_string()),
    )
    .unwrap();
    for (chat, admission, run) in [
        (&c, "admitted", "run"),
        (&b, "wrong", "run"),
        (&b, "admitted", "wrong"),
    ] {
        db.execute("INSERT INTO astb_run_settlement(chat_id,admission_id,run_id,receipt_json,final_reply,reply_truncated)
            VALUES(?,?,?,'{}','unrelated',0)",(chat,admission,run)).unwrap();
    }
    let inspect = || {
        service
            .read_for_chat(
                &a,
                &json!({"operation":"inspect_message","message_id":"m"}),
                &[],
            )
            .unwrap()
    };
    assert_eq!(inspect()["native_completion"], Value::Null);
    db.execute(
        "INSERT INTO astb_run_settlement VALUES(4,?,'admitted','run',?,'exact',1)",
        (&b, json!({"status":"ok"}).to_string()),
    )
    .unwrap();
    let row = inspect();
    assert_eq!(row["state"], "observed");
    assert_eq!(
        row["native_completion"],
        json!({
            "request_message_id":"m","recipient_peer_id":recipient,"run_id":"run","admission_id":"admitted",
            "status":"ok","final_answer":"exact","truncated":true,"basis":"native_turn_settlement",
            "settlement_sequence":4,"independently_verified":false,
        })
    );
    db.execute(
        "UPDATE astb_input_ticket SET client_id='peer-message:other'",
        [],
    )
    .unwrap();
    assert_eq!(inspect()["native_completion"], Value::Null);
    assert_eq!(
        db.query_row("SELECT state FROM peer_message", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "queued"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn linked_peer_database_is_rejected_without_reading_or_writing() {
    let first = tempdir().unwrap();
    let second = tempdir().unwrap();
    let (store, a, b, _) = chats(first.path());
    let service = PeerService::open(first.path(), &store).unwrap();
    let db = legacy(second.path());
    std::os::unix::fs::symlink(
        second.path().join("data/astb"),
        first.path().join("data/astb"),
    )
    .unwrap();
    assert!(service
        .read_for_chat(&a, &json!({"operation":"inbox"}), &[])
        .is_err());
    let denied = service
        .handle(&notice(&a, &b, "denied"), None, &[])
        .await
        .unwrap();
    assert_eq!(denied["error"]["commit_state"], "not_committed");
    assert_eq!(
        db.query_row("SELECT count(*) FROM peer_message", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}
