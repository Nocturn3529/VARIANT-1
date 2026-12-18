use anyhow::Result;
use rusqlite::Connection;
use serde_json::json;
use std::{fs, path::PathBuf};
use tempfile::{tempdir, TempDir};
use variant1_host::sessions::SessionStore;

fn profile() -> Result<(TempDir, PathBuf)> {
    for key in [
        "VARIANT1_CONVERSATION_DB",
        "VARIANT1_AGENT_SNAPSHOT_DB",
        "VARIANT1_AGENT_SNAPSHOT_DIR",
    ] {
        assert!(
            std::env::var_os(key).is_none(),
            "unset {key} before testing"
        );
    }
    let temp = tempdir()?;
    let file = temp.path().join("data/conversations/conversations.sqlite3");
    Ok((temp, file))
}

#[tokio::test]
async fn detached_search_is_filtered_before_the_limit_and_cannot_change_owner() -> Result<()> {
    let (profile, _) = profile()?;
    let store = SessionStore::open(profile.path())?;
    let own = store.create("Mine", "")?;
    store.append(&own, &[json!({"role":"user","text":"visible needle"})])?;
    let foreign = store.create("Needle", "")?;
    store.append(&foreign, &[json!({"role":"user","text":"private needle"})])?;
    let reader = store.reader();
    let mut msg = json!({"type":"chat:search","query":"needle","limit":1,
        "view_role":"main","pinned_chat_id":foreign.session_id});
    let frame = reader.handle(&msg, Some(&own.session_id)).await.unwrap();
    let hits = frame["items"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["session_id"], own.session_id);
    assert_eq!(hits[0]["snippet"], "visible needle");
    assert_eq!(hits[0]["score"].as_f64(), Some(0.0));
    assert_eq!(
        reader.handle(&msg, Some("")).await.unwrap()["items"],
        json!([])
    );
    msg["session_id"] = foreign.session_id.into();
    assert_eq!(
        reader.handle(&msg, Some(&own.session_id)).await.unwrap()["error"],
        "detached_chat_owner_mismatch"
    );
    msg["limit"] = 30.into();
    assert_eq!(
        reader.handle(&msg, None).await.unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    Ok(())
}

#[test]
fn legacy_binding_is_rechecked_at_commit_and_malformed_settings_do_not_grant_writes() -> Result<()>
{
    let (profile, _) = profile()?;
    let store = SessionStore::open(profile.path())?;
    let desktop = store.create("Desktop", "")?;
    let bound = store.create("Bound", "once")?;
    let sid = &bound.session_id;
    let config = profile.path().join("config/messaging.json");
    fs::create_dir_all(config.parent().unwrap())?;
    let receipt = json!({"role":"user","text":"local","ticket_id":"local"});
    assert!(!store.is_gateway(sid)?);
    assert!(store
        .capture_context(sid, &json!({"chat_id":sid,"action":"capture"}))
        .is_ok());
    for raw in [
        r#"{"sessions":[]}"#,
        r#"{"sessions":{"telegram:17":null}}"#,
        "{",
    ] {
        fs::write(&config, raw)?;
        assert!(store.is_gateway(sid).is_err());
        assert!(store
            .append(&bound, std::slice::from_ref(&receipt))
            .is_err());
        assert_eq!(store.head(sid)?, bound);
    }
    fs::write(
        &config,
        serde_json::to_vec(&json!({"enabled":false,"sessions":{"telegram:17":sid}}))?,
    )?;
    assert!(store.is_gateway(sid)?);
    assert!(store.create("again", "once").is_err());
    assert!(store
        .set_model_route(sid, &json!({"mode":"local"}))
        .is_err());
    assert_eq!(store.model_route(sid)?, None);
    assert!(store
        .append(&bound, std::slice::from_ref(&receipt))
        .is_err());
    assert!(store
        .capture_context(sid, &json!({"chat_id":sid,"action":"capture"}))
        .is_err());
    assert_eq!(store.head(sid)?, bound);
    store.set_flag(sid, Some(true), None)?;
    drop(store);
    let store = SessionStore::open(profile.path())?;
    assert_eq!(store.active()?, desktop);
    store.append(&desktop, &[receipt])?;
    assert!(store.get(sid)?.is_some());
    Ok(())
}

#[test]
fn v2_migrates_legacy_branches_without_fabricating_history_or_an_empty_fts_index() -> Result<()> {
    let (profile, file) = profile()?;
    let store = SessionStore::open(profile.path())?;
    let first = store.create("Older", "")?;
    let kept = store.append(
        &first,
        &[json!({"role":"user","text":"older needle","ticket_id":"original"})],
    )?;
    let deleted = store.create("Deleted", "removed")?;
    let plan = store.deletion_plan(&deleted.session_id)?;
    store.tombstone(&plan)?;
    drop(store);
    let db = Connection::open(&file)?;
    db.execute_batch(
        "DROP INDEX uq_conversation_branch_runtime_chat;
        DROP TABLE conversation_session_state;
        ALTER TABLE conversation_branch DROP COLUMN runtime_chat_id;
        DROP TABLE conversation_node_fts;
        DROP TRIGGER trg_conversation_node_no_update;",
    )?;
    drop(db);
    for _ in 0..2 {
        let store = SessionStore::open(profile.path())?;
        assert_eq!(store.active()?, kept);
        assert_eq!(store.list()?.len(), 1);
        assert!(store.has_ticket(&kept.session_id, "original")?);
        assert!(store.get(&deleted.session_id)?.is_none());
        assert!(store.create("again", "removed").is_err());
        assert_eq!(store.pending_tombstones()?, plan.owners);
        store.set_model_route(&kept.session_id, &json!({"mode":"local"}))?;
    }
    let db = Connection::open(&file)?;
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM conversation_branch WHERE runtime_chat_id='chat:'||branch_id",
            [],
            |r| r.get::<_, usize>(0)
        )?,
        2
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='conversation_node_fts'",
            [],
            |r| r.get::<_, usize>(0)
        )?,
        0
    );
    assert!(db
        .execute(
            "UPDATE conversation_branch SET runtime_chat_id=?",
            [&kept.session_id]
        )
        .is_err());
    assert!(db
        .execute("UPDATE conversation_node SET content_text='changed'", [])
        .is_err());
    Ok(())
}

#[test]
fn v2_fills_only_missing_owners_and_preserves_existing_state() -> Result<()> {
    let (profile, file) = profile()?;
    let store = SessionStore::open(profile.path())?;
    let first = store.create("Pinned", "")?;
    let second = store.create("Incomplete", "")?;
    let model = json!({"mode":"cloud","provider":"fixture","model":"stable"});
    store.set_model_route(&first.session_id, &model)?;
    drop(store);
    let db = Connection::open(file)?;
    db.execute(
        "UPDATE conversation_branch SET runtime_chat_id='legacy' WHERE branch_id=?",
        [&first.branch_id],
    )?;
    db.execute(
        "UPDATE conversation_session_state SET runtime_chat_id='legacy' WHERE branch_id=?",
        [&first.branch_id],
    )?;
    db.execute(
        "UPDATE conversation_branch SET runtime_chat_id='' WHERE branch_id=?",
        [&second.branch_id],
    )?;
    drop(db);
    let store = SessionStore::open(profile.path())?;
    assert_eq!(store.head("legacy")?.branch_id, first.branch_id);
    assert_eq!(store.model_route("legacy")?, Some(model));
    assert_eq!(store.head(&second.session_id)?, second);
    assert!(store.head(&first.session_id).is_err());
    Ok(())
}

#[test]
fn rejects_ambiguous_owners_and_incompatible_v2_before_any_persistent_change() -> Result<()> {
    for damage in [
        "ALTER TABLE conversation_node RENAME COLUMN content_json TO incompatible",
        "DROP INDEX uq_conversation_branch_runtime_chat;
         CREATE INDEX uq_conversation_branch_runtime_chat ON conversation_branch(name)",
        "DROP INDEX uq_conversation_branch_runtime_chat;
         CREATE UNIQUE INDEX uq_conversation_branch_runtime_chat ON conversation_branch(runtime_chat_id) WHERE runtime_chat_id <> ' '",
        "DROP TRIGGER trg_conversation_node_no_update;
         CREATE TRIGGER trg_conversation_node_no_update BEFORE UPDATE ON conversation_node BEGIN SELECT 1; END",
        "UPDATE conversation_session_state SET runtime_chat_id='chat:elsewhere'",
        "DROP TABLE conversation_session_state;
         DROP INDEX uq_conversation_branch_runtime_chat;
         UPDATE conversation_branch SET runtime_chat_id='duplicate'",
        "DROP TABLE conversation_session_state;
         DROP INDEX uq_conversation_branch_runtime_chat;
         UPDATE conversation_branch SET runtime_chat_id='';
         UPDATE conversation_branch SET runtime_chat_id='chat:'||(SELECT min(branch_id) FROM conversation_branch)
           WHERE branch_id=(SELECT max(branch_id) FROM conversation_branch)",
        "UPDATE conversation_branch SET runtime_chat_id='';
         CREATE TRIGGER bad_owner AFTER UPDATE ON conversation_branch BEGIN DELETE FROM conversation_session_state; END",
        "DROP TABLE conversation_session_state;
         DROP INDEX uq_conversation_branch_runtime_chat;
         ALTER TABLE conversation_branch DROP COLUMN runtime_chat_id;
         ALTER TABLE conversation_turn ADD COLUMN unsupported TEXT",
    ] {
        let (profile,file) = profile()?;
        let store = SessionStore::open(profile.path())?;
        let first = store.create("First", "one")?;
        store.create("Second", "two")?;
        store.set_model_route(&first.session_id,&json!({"mode":"local"}))?;
        drop(store);
        let db = Connection::open(&file)?;
        db.execute_batch("PRAGMA journal_mode=DELETE;")?;
        db.execute_batch(damage)?;
        drop(db);
        let before = fs::read(&file)?;
        assert!(SessionStore::open(profile.path()).is_err(),"{damage}");
        assert!(fs::read(&file)? == before,"changed store after rejecting {damage}");
    }
    Ok(())
}
