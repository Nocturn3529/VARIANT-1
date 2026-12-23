use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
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

fn python(profile: &Path, main: &str) -> Result<Value> {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()?;
    let executable = std::env::var_os("VARIANT1_TEST_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            backend.join(if cfg!(windows) {
                ".venv/Scripts/python.exe"
            } else {
                ".venv/bin/python"
            })
        });
    let mut child = Command::new(executable);
    child.current_dir(profile).env_clear();
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TMPDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            child.env(key, value);
        }
    }
    for key in ["HOME", "USERPROFILE", "VARIANT1_DATA_DIR"] {
        child.env(key, profile);
    }
    let result = child
        .env("VARIANT1_CONFIG", profile.join("config"))
        .env("VARIANT1_SECRETSTORE_KEY", profile.join("key"))
        .args(["-IB", "-X", "utf8", "-c", PYTHON])
        .arg(backend)
        .arg(main)
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(serde_json::from_slice(&result.stdout)?)
}

const PYTHON: &str = r#"
import sys, json, time
sys.path.insert(0,sys.argv[1])
from chat_sessions.repository import ConversationRepository
from chat_sessions.service import ChatSessionService
from session_runtime import SessionRuntimeRepository, RuntimeIdentity
sessions=ChatSessionService(ConversationRepository("data/conversations/conversations.sqlite3"))
runtime=SessionRuntimeRepository("data/astb/astb.sqlite3")
main=sys.argv[2]
if main in ("", "@bind"):
    main=sessions.create_session("Main")
    sessions.append_messages(main,[{"role":"user","text":"Shared ancestor"}])
    root=sessions.context_head(main)
    for name in ("child", "other"):
        with sessions.repository._write() as conn:
            conn.execute("INSERT INTO conversation_branch(branch_id,conversation_id,name,base_node_id,head_node_id,"
                         "parent_branch_id,runtime_chat_id,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?)",
                         (name,root["conversation_id"],name,root["head_node_id"],root["head_node_id"],
                          root["branch_id"],"chat:"+name,time.time(),time.time()))
    assert sessions.set_model_route("chat:child",{"mode":"cloud","provider":"custom-branch","model":"example"})
    sessions.create_session("Separate")
    runtime.ensure_runtime(main,RuntimeIdentity(catalog_release_id="previous",environment_digest="locked",mount_revision=42))
    runtime.advance_kernel_generation(main,generation_floor=14)
    runtime.create_ticket(main,"queued by Python",delivery="follow_up",ticket_id="legacy")
    runtime.park_tickets(main,reason="interruption")
    if sys.argv[2]=="@bind":
        from messaging_gateway.gateway import MessagingGateway
        gateway=MessagingGateway("config/messaging.json")
        gateway.bind_session("telegram:-9:topic:12","chat:other")
ticket=runtime.get_ticket("legacy")
with sessions.repository._read() as conn:
    assert conn.execute("SELECT count(*) FROM conversation_node").fetchone()[0]==1
    events=conn.execute("SELECT branch_id,actor,old_head_node_id=new_head_node_id FROM conversation_reflog "
                        "WHERE operation='branch.tombstoned'").fetchall()
print(json.dumps({"main":main,"owners":sessions.deletion_chat_ids(main),
    "visible":sorted(row["id"] for row in sessions.list_session_metadata()),
    "deleted":[id for id in (main,"chat:child","chat:other") if sessions.is_tombstoned(id)],
    "events":[list(row) for row in events],"runtime":runtime.get_runtime(main).to_dict(),
    "ticket":[ticket.state,ticket.error]}))
"#;

#[test]
fn disabled_python_gateway_bindings_and_malformed_config_fence_every_affected_owner() -> Result<()>
{
    let dir = profile()?;
    let seed = python(dir.path(), "@bind")?;
    let main = seed["main"].as_str().unwrap();
    let file = dir.path().join("config/messaging.json");
    let original = fs::read(&file)?;
    fs::remove_file(&file)?;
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
fn python_forks_round_trip_preserving_transcript_and_runtime_identity() -> Result<()> {
    let dir = profile()?;
    let seed = python(dir.path(), "")?;
    let main = seed["main"].as_str().unwrap();
    assert_eq!(seed["ticket"][0], "parked");
    let store = SessionStore::open(dir.path())?;
    let prior = store.deletion_plan(main)?;
    assert_eq!(seed["owners"], json!(prior.owners));
    let branch = store.deletion_plan("chat:child")?;
    assert_eq!(branch.owners, ["chat:child"]);
    let selected = store.select("chat:other")?;
    assert_eq!(store.tombstone(&branch)?, selected.session_id);
    assert!(store.tombstone(&prior).is_err());
    drop(store);
    let mid = python(dir.path(), main)?;
    assert_eq!(mid["deleted"], json!(["chat:child"]));
    assert_eq!(mid["events"], json!([["child", "user", 1]]));
    assert_eq!(mid["runtime"], seed["runtime"]);

    let store = SessionStore::open(dir.path())?;
    store.select("chat:other")?;
    let root = store.deletion_plan(main)?;
    assert_eq!(json!(root.owners), mid["owners"]);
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
    let end = python(dir.path(), main)?;
    assert_eq!(end["events"], mid["events"]);
    assert_eq!(end["deleted"], json!([main, "chat:child", "chat:other"]));
    assert_eq!(end["visible"], json!([visible]));
    assert_eq!(
        end["ticket"],
        json!(["cancelled", "conversation_owner_tombstoned"])
    );
    assert_eq!(end["runtime"]["continuation_state"], "owner_tombstoned");
    for key in [
        "kernel_generation",
        "catalog_release_id",
        "environment_digest",
        "mount_revision",
        "lifecycle_state",
    ] {
        assert_eq!(end["runtime"][key], seed["runtime"][key], "{key}");
    }
    let store = SessionStore::open(dir.path())?;
    assert_eq!(store.pending_tombstones()?, owners);
    store.ack_tombstones(&owners)?;
    assert!(store.head(main).is_err());
    Ok(())
}
