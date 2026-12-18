use super::*;
use crate::{gateway::RouteKey, sessions::ModelSwitch};
use tempfile::{tempdir, TempDir};

fn sandbox() -> Result<(TempDir, SessionStore)> {
    ensure!(
        std::env::var_os("VARIANT1_CONVERSATION_DB").is_none(),
        "unsafe test root"
    );
    let root = tempdir()?;
    let store = SessionStore::open(root.path())?;
    Ok((root, store))
}

fn route(id: &str) -> Value {
    json!({"mode":"cloud","provider":"custom-example","model":id})
}

fn evidence(id: &str) -> Value {
    json!({"provider_stamp":"ab".repeat(32),"detail":{"id":id,"context_length":8192}})
}

fn sample(store: &SessionStore) -> Result<SessionHead> {
    let head = store.create("", "sample")?;
    store.set_model_route_checked(&head.session_id, &route("old"), Some(&evidence("old")))?;
    store.append(
        &head,
        &[
            json!({"role":"user","text":"First question"}),
            json!({"role":"assistant","text":"Long previous answer."}),
            json!({"role":"user","text":"Next question"}),
            json!({"role":"assistant","text":"Last reply."}),
        ],
    )
}

fn recap() -> Vec<Value> {
    vec![
        json!({"role":"user","content":"First question"}),
        json!({"role":"user","content":"Next question"}),
        json!({"role":"assistant","content":"[Earlier steps in this task, summarized]\nShort.",
            "variant1_compaction":true,"variant1_compaction_revision":2}),
    ]
}

fn raw(store: &SessionStore, sid: &str) -> Result<(String, i64, f64)> {
    store.read(|snapshot| {
        Ok(snapshot.db.query_row(
            "SELECT state_json,version,updated_at FROM conversation_session_state WHERE runtime_chat_id=?1",
            [sid],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?)
    })
}

fn save(store: &SessionStore, pending: &ModelSwitch, cursor: &Value) -> Result<()> {
    store.commit_model_switch(
        pending,
        &route("new"),
        Some(&evidence("new")),
        Some((&recap(), cursor, 8192)),
    )
}

#[test]
fn fresh_switch_is_bound_to_its_owner_and_single_use() -> Result<()> {
    let (_root, store) = sandbox()?;
    let (_other, other) = sandbox()?;
    let head = store.create("", "matching")?;
    assert_eq!(head, other.create("", "matching")?);
    let sid = &head.session_id;
    let pending = store.begin_model_switch(sid)?;
    assert_eq!(pending.head(), &head);
    assert!(pending.previous().is_none());
    assert!(store.clone().model_switch_current(&pending)?);
    assert!(!other.model_switch_current(&pending)?);
    assert!(other
        .commit_model_switch(&pending, &route("new"), None, None)
        .is_err());
    assert!(other.model_route(sid)?.is_none());
    let clone = store.clone();
    let pending = std::thread::spawn(move || -> Result<ModelSwitch> {
        clone.commit_model_switch(&pending, &route("new"), Some(&evidence("new")), None)?;
        Ok(pending)
    })
    .join()
    .unwrap()?;
    assert!(!store.model_switch_current(&pending)?);
    assert_eq!(store.model_route(sid)?, Some(route("new")));
    assert_eq!(
        store.model_receipt(sid, &route("new"))?,
        Some(evidence("new"))
    );
    assert!(store
        .commit_model_switch(&pending, &route("later"), None, None)
        .is_err());
    assert_eq!(store.head(sid)?, head);
    assert_eq!(store.get_context_projection(sid)?, json!({}));
    Ok(())
}

#[test]
fn projection_and_receipt_publish_together_and_reopen_without_transcript_writes() -> Result<()> {
    let (root, store) = sandbox()?;
    let head = sample(&store)?;
    let sid = &head.session_id;
    let before = store.canonical_context(&head)?;
    let pending = store.begin_model_switch(sid)?;
    assert_eq!(pending.previous(), Some(&route("old")));
    save(&store, &pending, &before["cursor"])?;
    assert!(store.model_receipt(sid, &route("old"))?.is_none());
    drop(store);

    let store = SessionStore::open(root.path())?;
    assert_eq!(store.head(sid)?, head);
    assert_eq!(store.canonical_context(&head)?, before);
    assert_eq!(store.model_route(sid)?, Some(route("new")));
    assert_eq!(
        store.model_receipt(sid, &route("new"))?,
        Some(evidence("new"))
    );
    let projection = store.get_context_projection(sid)?;
    assert_eq!(projection["source_message_count"], 4);
    assert_eq!(projection["context_limit_tokens"], 8192);
    assert_eq!(projection["coverage"], before["cursor"]);
    let view = store.inspect_projection(&head, &route("new"))?;
    assert_eq!(view["messages"], json!(recap()));
    assert_eq!(view["projection"], "text");

    let switch = store.begin_model_switch(sid)?;
    let local = json!({"mode":"local","provider":"local","model":"chosen.gguf"});
    store.commit_model_switch(&switch, &local, None, None)?;
    assert_eq!(store.model_route(sid)?, Some(local));
    assert_eq!(store.get_context_projection(sid)?, projection);
    assert!(!raw(&store, sid)?.0.contains("_checked_model_v1"));
    assert_eq!(store.canonical_context(&head)?, before);
    Ok(())
}

#[test]
fn wrong_user_coverage_or_invalid_tool_history_cannot_commit_a_selection() -> Result<()> {
    let (_root, store) = sandbox()?;
    let head = sample(&store)?;
    let sid = &head.session_id;
    let saved = raw(&store, sid)?;
    let switch = store.begin_model_switch(sid)?;
    let cursor = &store.canonical_context(&head)?["cursor"];
    for field in [
        "head_node_id",
        "prefix_sha256",
        "branch_id",
        "conversation_id",
        "node_count",
    ] {
        let mut stale = cursor.clone();
        stale[field] = json!("stale");
        assert!(save(&store, &switch, &stale).is_err());
    }
    for first in [
        json!({"role":"user","content":"Different question"}),
        json!({"role":"user","content":"Prefix: First question"}),
        json!({"role":"user","content":"First question","origin":{"kind":"peer"}}),
        json!({"role":"tool","content":"result"}),
        json!({"role":"assistant","content":"unanswered","tool_calls":[]}),
    ] {
        let mut rows = recap();
        rows[0] = first;
        assert!(store
            .commit_model_switch(
                &switch,
                &route("new"),
                Some(&evidence("new")),
                Some((&rows, cursor, 8192))
            )
            .is_err());
    }
    assert!(store
        .commit_model_switch(
            &switch,
            &route("new"),
            Some(&json!({})),
            Some((&recap(), cursor, 8192))
        )
        .is_err());
    let mut invalid = route("new");
    invalid["account_id"] = "client-supplied".into();
    assert!(store
        .commit_model_switch(&switch, &invalid, None, None)
        .is_err());
    assert_eq!(raw(&store, sid)?, saved);
    assert_eq!(
        store.model_receipt(sid, &route("old"))?,
        Some(evidence("old"))
    );
    Ok(())
}

#[test]
fn updated_state_or_head_invalidates_a_pending_selection_without_changing_either() -> Result<()> {
    let (_root, store) = sandbox()?;
    let head = sample(&store)?;
    let sid = &head.session_id;
    let cursor = &store.canonical_context(&head)?["cursor"];
    for change in ["proof", "projection", "route", "same-route", "head"] {
        let pending = store.begin_model_switch(sid)?;
        assert!(store.model_switch_current(&pending)?);
        match change {
            "proof" => store.retain_checked_models("custom-example", &[])?,
            "projection" => {
                assert!(store.set_context_projection(&head, &recap(), cursor, 16384)?)
            }
            "route" => store.set_model_route(sid, &route("other"))?,
            "same-route" => store.set_model_route(sid, &route("other"))?,
            "head" => {
                store.append(&head, &[json!({"role":"user","text":"Another turn"})])?;
            }
            _ => unreachable!(),
        }
        let current = raw(&store, sid)?;
        assert!(!store.model_switch_current(&pending)?);
        assert!(
            store
                .commit_model_switch(&pending, &route("new"), None, None)
                .is_err(),
            "{change}"
        );
        assert_eq!(raw(&store, sid)?, current);
    }
    Ok(())
}

#[test]
fn even_same_version_edits_to_raw_receipt_route_or_projection_are_detected() -> Result<()> {
    let (_root, store) = sandbox()?;
    let head = sample(&store)?;
    let sid = &head.session_id;
    let cursor = &store.canonical_context(&head)?["cursor"];
    assert!(store.set_context_projection(&head, &recap(), cursor, 16384)?);
    for (path, replacement) in [
        ("$.model_route.updated_at", "1.0"),
        ("$._checked_model_v1", "other-proof"),
        (
            "$.context_projection.messages[2].content",
            "different recap",
        ),
    ] {
        let before = raw(&store, sid)?;
        let switch = store.begin_model_switch(sid)?;
        store.read(|snapshot| {
            snapshot.db.execute(
                "UPDATE conversation_session_state SET state_json=json_set(state_json,?1,?2)
                 WHERE runtime_chat_id=?3",
                params![path, replacement, sid],
            )?;
            Ok(())
        })?;
        let changed = raw(&store, sid)?;
        assert_eq!(before.1, changed.1);
        assert_ne!(before.0, changed.0);
        assert!(!store.model_switch_current(&switch)?);
        assert!(save(&store, &switch, cursor).is_err());
        assert_eq!(raw(&store, sid)?, changed);
    }
    Ok(())
}

#[test]
fn late_sql_refusal_or_tampering_rolls_back_route_proof_and_recap() -> Result<()> {
    let (_root, store) = sandbox()?;
    let head = sample(&store)?;
    let sid = &head.session_id;
    let saved = raw(&store, sid)?;
    let cursor = &store.canonical_context(&head)?["cursor"];
    for statement in [
        "SELECT RAISE(ABORT,'late failure')",
        "UPDATE conversation_session_state SET state_json=json_remove(state_json,'$._checked_model_v1') WHERE runtime_chat_id=NEW.runtime_chat_id",
        "UPDATE conversation_session_state SET state_json=json_remove(state_json,'$.context_projection') WHERE runtime_chat_id=NEW.runtime_chat_id",
    ] {
        store.read(|snapshot| {
            snapshot.db.execute_batch(&format!(
                "CREATE TEMP TRIGGER deny AFTER UPDATE ON conversation_session_state
                 WHEN json_extract(NEW.state_json,'$.model_route.model')='new'
                   AND json_type(NEW.state_json,'$.context_projection')='object'
                   AND json_extract(OLD.state_json,'$.model_route.model')='old'
                 BEGIN {statement}; END;"
            ))?;
            Ok(())
        })?;
        let switch = store.begin_model_switch(sid)?;
        assert!(save(&store, &switch, cursor).is_err());
        assert_eq!(raw(&store, sid)?, saved);
        assert_eq!(store.model_receipt(sid, &route("old"))?, Some(evidence("old")));
        store.read(|snapshot| {
            snapshot.db.execute_batch("DROP TRIGGER deny")?;
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn gateways_and_loss_of_signing_identity_refuse_pending_changes() -> Result<()> {
    let (root, store) = sandbox()?;
    let head = sample(&store)?;
    let sid = &head.session_id;
    let gateway = store.create_gateway(
        &RouteKey {
            adapter: "telegram".into(),
            conversation_id: "-99".into(),
            message_thread_id: None,
        },
        &route("original"),
    )?;
    for invalid in [gateway.session_id, "missing".into(), format!(" {sid} ")] {
        assert!(store.begin_model_switch(&invalid).is_err());
    }
    let pending = store.begin_model_switch(sid)?;
    let saved = raw(&store, sid)?;
    let key = root.path().join("data/conversations/.model-selection.key");
    std::fs::rename(&key, key.with_file_name("detached-key"))?;
    assert!(!store.model_switch_current(&pending)?);
    assert!(store
        .commit_model_switch(&pending, &route("new"), Some(&evidence("new")), None)
        .is_err());
    assert!(!key.exists());
    assert_eq!(raw(&store, sid)?, saved);
    Ok(())
}

#[test]
fn repeated_checks_are_passive_and_detect_gateway_takeover_or_retirement() -> Result<()> {
    let (root, store) = sandbox()?;
    let head = store.create_with_default("", "first", &route("old"))?;
    let second = store.create("", "second")?;
    let pending = store.begin_model_switch(&head.session_id)?;
    let retiring = store.begin_model_switch(&second.session_id)?;
    let before = raw(&store, &head.session_id)?;
    let changes = store.read(|snapshot| {
        snapshot.db.pragma_update(None, "query_only", true)?;
        Ok(snapshot.db.total_changes())
    })?;
    assert!(store.model_switch_current(&pending)?);
    assert!(store.model_switch_current(&pending)?);
    assert!(store.model_switch_current(&retiring)?);
    assert_eq!(raw(&store, &head.session_id)?, before);
    assert!(!root
        .path()
        .join("data/conversations/.model-selection.key")
        .exists());

    store.read(|snapshot| {
        assert_eq!(snapshot.db.total_changes(), changes);
        snapshot.db.pragma_update(None, "query_only", false)?;
        let marker = crate::sessions::store::fixed_id(
            "reflog",
            &format!("gateway:session:v1\0{}", head.conversation_id),
        );
        assert_eq!(
            snapshot.db.execute(
                "INSERT INTO conversation_reflog(reflog_id,conversation_id,branch_id,operation,actor,created_at)
                 VALUES(?1,?2,?3,'branch.created','gateway',1)",
                params![marker, head.conversation_id, head.branch_id],
            )?,
            1
        );
        snapshot.db.execute(
            "UPDATE conversation_branch SET tombstoned_at=1 WHERE branch_id=?1",
            [&second.branch_id],
        )?;
        Ok(())
    })?;
    assert!(!store.model_switch_current(&pending)?);
    assert!(!store.model_switch_current(&retiring)?);
    assert!(store
        .commit_model_switch(&pending, &route("new"), None, None)
        .is_err());
    assert_eq!(raw(&store, &head.session_id)?, before);
    Ok(())
}
