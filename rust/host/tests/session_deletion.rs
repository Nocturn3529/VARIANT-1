use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{fs, path::Path};
use tempfile::{tempdir, TempDir};
use variant1_host::{
    gateway::RouteKey,
    sessions::{interactive::Ledger, SessionStore},
};

const DATABASE: &str = "data/conversations/conversations.sqlite3";

fn profile() -> Result<TempDir> {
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
    Ok(tempdir()?)
}

fn route(provider: &str) -> Value {
    json!({"mode":"cloud","provider":provider,"model":"example"})
}

fn gateway() -> RouteKey {
    RouteKey {
        adapter: "telegram".into(),
        conversation_id: "-9".into(),
        message_thread_id: Some(12),
    }
}

#[test]
fn deletion_never_substitutes_active_chat_or_accepts_stale_or_tampered_owner_sets() -> Result<()> {
    let dir = profile()?;
    let store = SessionStore::open(dir.path())?;
    let target = store.create("Delete only this", "target")?;
    let sid = &target.session_id;
    let visible = store.create("Keep selected", "visible")?;
    let gateway = store.create_gateway(&gateway(), &Value::Null)?;
    for invalid in [
        "",
        "missing",
        "worker:a",
        "childchat_abc",
        &format!(" {sid}"),
        &gateway.session_id,
    ] {
        assert!(store.deletion_plan(invalid).is_err());
    }
    let plan = store.deletion_plan(sid)?;
    let second = profile()?;
    let other = SessionStore::open(second.path())?;
    assert_eq!(other.create("other profile", "target")?, target);
    assert!(other.tombstone(&plan).is_err());
    store.rename(sid, "changed")?;
    assert!(store.tombstone(&plan).is_err());
    let before_append = store.deletion_plan(sid)?;
    let changed = store.append(&target, &[json!({"role":"user","text":"new turn"})])?;
    assert!(store.tombstone(&before_append).is_err());
    let plan = store.deletion_plan(sid)?;
    let mut tampered = plan.clone();
    tampered.owners.push(visible.session_id.clone());
    assert!(store.tombstone(&tampered).is_err());
    assert_eq!(store.head(sid)?, changed);
    assert!(store.pending_tombstones()?.is_empty());
    assert_eq!(store.tombstone(&plan)?, visible.session_id);
    assert_eq!(store.active()?, visible);
    assert_eq!(store.pending_tombstones()?, std::slice::from_ref(sid));
    assert!(store.tombstone(&plan).is_err());
    assert!(store.deletion_plan(sid).is_err());
    assert!(store.select(sid).is_err());
    assert!(store.create("retry", "target").is_err());
    assert!(store
        .append(&changed, &[json!({"role":"assistant","text":"late"})])
        .is_err());
    assert_eq!(store.active()?, visible);
    assert_eq!(store.head(&gateway.session_id)?, gateway);
    Ok(())
}

#[test]
fn last_chat_delete_is_atomic_with_default_creation_and_leaves_project_intact() -> Result<()> {
    let dir = profile()?;
    let store = SessionStore::open(dir.path())?;
    store.create_gateway(&gateway(), &route("custom-gateway"))?;
    let target = store.active()?;
    let project = dir.path().join("project");
    fs::create_dir(&project)?;
    fs::write(project.join("file.txt"), "unchanged")?;
    store.set_project_snapshot(&target.session_id, project.to_str())?;
    let plan = store.deletion_plan(&target.session_id)?;
    assert!(store
        .tombstone_with_default(&plan, &json!({"mode":"invalid"}))
        .is_err());
    assert_eq!(store.active()?, target);
    assert!(store.get_project(&target.session_id)?.is_some());
    assert!(store.pending_tombstones()?.is_empty());
    let selected = store.tombstone_with_default(&plan, &route("custom-default"))?;
    assert_ne!(selected, target.session_id);
    assert_eq!(store.active()?.session_id, selected);
    assert_eq!(store.model_route(&selected)?, Some(route("custom-default")));
    assert!(store.get_project(&target.session_id)?.is_none());
    assert_eq!(fs::read_to_string(project.join("file.txt"))?, "unchanged");
    drop(store);
    let reopened = SessionStore::open(dir.path())?;
    assert_eq!(reopened.active()?.session_id, selected);
    assert_eq!(reopened.pending_tombstones()?, plan.owners);
    Ok(())
}

#[test]
fn cleanup_failure_keeps_recoverable_records_and_never_replays_an_uncertain_effect() -> Result<()> {
    let dir = profile()?;
    let store = SessionStore::open(dir.path())?;
    let ledger = Ledger::open(dir.path())?;
    let sid = store.active()?.session_id;
    let second = store.create("no runtime", "")?.session_id;
    let visible = store.create("survivor", "")?.session_id;
    let root = json!({"text":"one","ticket_id":"t"});
    assert_eq!(ledger.admit(&sid, &root, "r", "a")?, None);
    ledger.committed(&sid, "t", "r", "a")?;
    let active = json!({"active_run_id":"r","active_admission_id":"a","ticket_id":"t"});
    let queue = ledger.enqueue(
        &sid,
        &json!({"text":"later","ticket_id":"q"}),
        "origin",
        &active,
    )?;
    assert_eq!(queue["type"], "chat:queued");
    drop(ledger.reserve_cell(&sid, "r", "a", "call", "ipython", &json!({}), "cell")?);
    for owner in [&sid, &second] {
        assert_eq!(store.tombstone(&store.deletion_plan(owner)?)?, visible);
    }
    drop(store);
    drop(ledger);

    let store = SessionStore::open(dir.path())?;
    let ledger = Ledger::open(dir.path())?;
    let owners = store.pending_tombstones()?;
    assert_eq!(owners, [sid.clone(), second.clone()]);
    let before = ledger.snapshot(&sid)?;
    assert!(ledger
        .tombstone(&[sid.clone(), "worker:other".into()])
        .is_err());
    assert_eq!(ledger.snapshot(&sid)?, before);
    ledger.tombstone(&owners)?;
    ledger.tombstone(&owners)?;
    ledger.startup()?;
    assert_eq!(ledger.snapshot(&sid)?["items"], json!([]));
    let proof = ledger.execution(
        &sid,
        &json!({"ticket_id":"t","run_id":"r","admission_id":"a",
        "request_id":"read","call_ids":["cell","call"]}),
        &Value::Null,
    )?;
    let calls = proof["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call["state"] == "unknown_effect"));
    for owner in &owners {
        assert!(store.head(owner).is_err());
        assert!(ledger
            .admit(
                owner,
                &json!({"text":"blocked","ticket_id":"blocked"}),
                "r2",
                "a2"
            )
            .is_err());
    }
    assert!(store
        .ack_tombstones(&[sid.clone(), visible.clone()])
        .is_err());
    assert_eq!(store.pending_tombstones()?, owners);
    store.ack_tombstones(&owners[..1])?;
    drop(store);
    let reopened = SessionStore::open(dir.path())?;
    assert_eq!(
        reopened.pending_tombstones()?,
        std::slice::from_ref(&second)
    );
    reopened.ack_tombstones(&owners[1..])?;
    assert!(reopened.pending_tombstones()?.is_empty());
    assert!(reopened.head(&second).is_err());
    assert_eq!(reopened.active()?.session_id, visible);
    assert_eq!(
        ledger.admit(
            &visible,
            &json!({"text":"allowed","ticket_id":"fresh"}),
            "r2",
            "a2"
        )?,
        None
    );
    Ok(())
}

#[test]
fn provider_identity_includes_retired_archived_channel_and_checkpoint_routes() -> Result<()> {
    let dir = profile()?;
    let store = SessionStore::open(dir.path())?;
    let retired = store.create_with_default("private", "", &route("  CuStOm-old "))?;
    let archived = store.create_with_default("archive", "", &route("custom-pinned"))?;
    store.set_flag(&archived.session_id, Some(true), Some(true))?;
    store.create_gateway(&gateway(), &route("custom-channel"))?;
    store.create_with_default("other", "", &route("CUSTOM-PINNED"))?;
    store.create_with_default("other", "", &route("standard"))?;
    store.tombstone(&store.deletion_plan(&retired.session_id)?)?;
    drop(store);
    let db = Connection::open(dir.path().join(DATABASE))?;
    db.execute("UPDATE conversation_session_state SET state_json=json_set(state_json,'$.context_projection',
        json_object('model_route',json_object('provider',' Custom-Prior '))) WHERE runtime_chat_id=?",[&retired.session_id])?;
    drop(db);
    let store = SessionStore::open(dir.path())?;
    assert_eq!(
        store.reserved_custom_providers()?,
        [
            "custom-channel",
            "custom-old",
            "custom-pinned",
            "custom-prior"
        ]
    );
    drop(store);
    for broken in [
        "not JSON",
        "[]",
        r#"{"model_route":{"mode":"cloud","provider":123}}"#,
        r#"{"context_projection":{"model_route":false}}"#,
        r#"{"model_route":{"mode":"cloud","provider":"custom-1","provider":"custom-2"}}"#,
        r#"{"model_route":{"mode":"cloud","provider":"custom-1"},"model_route":{"mode":"local"}}"#,
        r#"{"context_projection":{"model_route":{"provider":"a","provider":"custom-2"}}}"#,
    ] {
        Connection::open(dir.path().join(DATABASE))?.execute(
            "UPDATE conversation_session_state SET state_json=? WHERE runtime_chat_id=?",
            [broken, &retired.session_id],
        )?;
        let store = SessionStore::open(dir.path())?;
        assert!(store.reserved_custom_providers().is_err());
    }
    Ok(())
}

const MAIN: &str = "chat:branch_5dc7baadf669487b92075edbb0845125";
const ASTB: &str = "data/astb/astb.sqlite3";

fn seed_forks(profile: &Path) -> Result<()> {
    drop(SessionStore::open(profile)?);
    Connection::open(profile.join(DATABASE))?
        .execute_batch(include_str!("fixtures/legacy_forks.sql"))?;
    drop(Ledger::open(profile)?);
    Connection::open(profile.join(ASTB))?
        .execute_batch(include_str!("fixtures/legacy_fork_tickets.sql"))?;
    Ok(())
}

#[test]
fn disabled_gateway_bindings_and_malformed_config_fence_every_affected_owner() -> Result<()> {
    let dir = profile()?;
    seed_forks(dir.path())?;
    let main = MAIN;
    let file = dir.path().join("config/messaging.json");
    fs::create_dir_all(file.parent().unwrap())?;
    let original = serde_json::to_vec(
        &json!({"enabled":false,"sessions":{"telegram:-9:topic:12":"chat:other"}}),
    )?;
    let store = SessionStore::open(dir.path())?;
    let initial = store.deletion_plan(main)?;
    let selected = store.select("chat:child")?;
    for invalid in [
        r#"{"sessions":[]}"#,
        r#"{"sessions":{"route":null}}"#,
        "truncated",
    ] {
        fs::write(&file, invalid)?;
        assert!(store.deletion_plan(main).is_err());
        assert!(store.tombstone(&initial).is_err());
    }
    fs::write(&file, &original)?;
    assert!(store.deletion_plan("chat:other").is_err());
    assert!(store.deletion_plan(main).is_err());
    assert!(store.tombstone(&initial).is_err());
    assert!(store.pending_tombstones()?.is_empty());
    assert_eq!(store.active()?, selected);
    assert_eq!(fs::read(&file)?, original);
    let mut bindings: Value = serde_json::from_slice(&original)?;
    bindings["sessions"]["telegram:-9:topic:13"] = main.into();
    fs::write(&file, serde_json::to_vec(&bindings)?)?;
    store.set_flag(main, Some(true), None)?;
    let survivor = store.tombstone(&store.deletion_plan("chat:child")?)?;
    assert!(!initial.owners.contains(&survivor));
    assert_eq!(store.active()?.session_id, survivor);
    assert!(store.head(main).is_ok());
    assert!(store.head("chat:other").is_ok());
    Ok(())
}

#[test]
fn legacy_forks_preserve_transcript_and_runtime_identity() -> Result<()> {
    let dir = profile()?;
    seed_forks(dir.path())?;
    let main = MAIN;
    let store = SessionStore::open(dir.path())?;
    let prior = store.deletion_plan(main)?;
    assert_eq!(prior.owners, [main, "chat:child", "chat:other"]);
    let branch = store.deletion_plan("chat:child")?;
    assert_eq!(branch.owners, ["chat:child"]);
    let selected = store.select("chat:other")?;
    assert_eq!(store.tombstone(&branch)?, selected.session_id);
    assert!(store.tombstone(&prior).is_err());
    drop(store);
    let check_events = || -> Result<()> {
        let db = Connection::open(dir.path().join(DATABASE))?;
        assert_eq!(
            db.query_row("SELECT count(*) FROM conversation_node", [], |r| r
                .get::<_, u32>(0))?,
            1
        );
        let mut stmt=db.prepare("SELECT branch_id,actor,old_head_node_id=new_head_node_id FROM conversation_reflog WHERE operation='branch.tombstoned'")?;
        let events = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(events, [("child".into(), "user".into(), true)]);
        Ok(())
    };
    check_events()?;
    let store = SessionStore::open(dir.path())?;
    assert!(store.head("chat:child").is_err());
    store.select("chat:other")?;
    let root = store.deletion_plan(main)?;
    assert_eq!(root.owners, [main, "chat:other"]);
    let visible = store.tombstone(&root)?;
    assert_eq!(store.active()?.session_id, visible);
    assert_eq!(store.reserved_custom_providers()?, ["custom-branch"]);
    let owners = store.pending_tombstones()?;
    assert_eq!(
        owners,
        [
            String::from("chat:child"),
            main.to_owned(),
            String::from("chat:other")
        ]
    );
    Ledger::open(dir.path())?.tombstone(&owners)?;
    drop(store);
    check_events()?;
    let db = Connection::open(dir.path().join(ASTB))?;
    assert!(db.query_row(
        "SELECT state='cancelled' AND error='conversation_owner_tombstoned'
       FROM astb_input_ticket WHERE ticket_id='legacy'",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    assert!(db.query_row(
        "SELECT continuation_state='owner_tombstoned' AND kernel_generation=15
        AND catalog_release_id='previous' AND environment_digest='locked' AND mount_revision=42
        AND lifecycle_state='active' FROM astb_chat_runtime WHERE chat_id=?",
        [main],
        |r| r.get::<_, bool>(0)
    )?);
    let store = SessionStore::open(dir.path())?;
    let rows = store.list()?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], visible);
    for owner in &owners {
        assert!(store.head(owner).is_err());
    }
    assert_eq!(store.pending_tombstones()?, owners);
    store.ack_tombstones(&owners)?;
    assert!(store.head(main).is_err());
    Ok(())
}
