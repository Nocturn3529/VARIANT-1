use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::tempdir;
use variant1_host::sessions::interactive::{fingerprint, Ledger};

const CHAT: &str = "chat:branch_py";

fn fixture(profile: &Path, action: &str) -> Result<Value> {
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
        .arg(action)
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(serde_json::from_slice(&result.stdout)?)
}

const PYTHON: &str = r#"
import sys, json
sys.path.insert(0,sys.argv[1])
from core_invariants import canonical_digest, request_fingerprint
from session_runtime import SessionRuntimeRepository, SessionRuntimeRegistry, RuntimeIdentity
repo=SessionRuntimeRepository("data/astb/astb.sqlite3")
registry=SessionRuntimeRegistry(repo)
chat="chat:branch_py"
args={"category":"operate","code":"inspect(λ)"}
payload={"text":"first ☃","attachments":[{"v":1e-7,"desc":"unicode: あ","exact":123456789012345678901}],
         "delivery":"steer","source":"composer","resume":False}
if sys.argv[2]=="seed":
    repo.ensure_runtime(chat,RuntimeIdentity(catalog_release_id="old_release",environment_digest="fixed",
        selected_category_id="operate",mount_revision=7))
    repo.advance_kernel_generation(chat,generation_floor=18)
    repo.admit_initial_ticket(chat,"py",canonical_digest(payload),"pyadm")
    repo.bind_initial_ticket_run(chat,"py","pyadm","pyrun")
    repo.store_run_settlement(chat,"pyadm",{"run_id":"pyrun","settled":True,"status":"ok","settled_at":4.5},"Complete λ")
    repo.create_ticket(chat,"parked by Python",delivery="follow_up",ticket_id="legacy",source="composer",
        submission_fingerprint=canonical_digest({"text":"parked by Python","delivery":"follow_up","source":"composer"}))
    repo.park_tickets(chat,reason="interruption")
    repo.create_ticket(chat,"legacy action",delivery="steer",ticket_id="legacyBusy")
    repo.transition_ticket("legacyBusy","running",proof={"run_id":"old","admission_id":"lost"})
    repo.reserve_outer_tool_call(chat_id=chat,run_id="pyrun",call_id="pya",tool_name="ipython",
        request_fingerprint=request_fingerprint("ipython",args))
    repo.finish_outer_tool_call(chat_id=chat,run_id="pyrun",call_id="pya",state="succeeded",
        request_fingerprint=request_fingerprint("ipython",args),outcome={"status":"ok","duration_ms":1.5,"text":"private"})
def observe(ticket):
    return registry.submission_observation(chat,ticket,connection_id="fixture")
out={"runtime":repo.get_runtime(chat).to_dict(),"hash":canonical_digest(payload),"payload":payload,
     "queue":repo.queue_snapshot(chat),"legacy":observe("legacy"),"active":observe("legacyBusy"),
     "python":observe("py"),"native":observe("native"),"calls":repo.outer_tool_results(chat,"pyrun",["pya"])}
if sys.argv[2]=="read":
    delta = registry.record_run_usage(chat, "native_run", {"llm_calls":1, "total_tokens":322, "cost_usd":1e-8, "wall_time_s":1.25})
    assert delta.to_dict() == out["runtime"]
    assert repo.get_ticket("native").submission_fingerprint==canonical_digest({"text":"native test"})
    record=repo.get_outer_tool_call(chat,"native_run","c")
    assert record["request_fingerprint"]==request_fingerprint("ipython",args)
    assert record["outcome"]["tool"]=="ipython" and record["outcome"]["call_id"]=="c"
    assert "args" not in record["outcome"]
    out["outer"]=repo.outer_tool_results(chat,"native_run",["c"])
print(json.dumps(out))
"#;

fn query(ticket: &str, run: &str, admission: &str, call: &str) -> Value {
    json!({"ticket_id":ticket,"session_id":CHAT,"run_id":run,"admission_id":admission,
        "request_id":"check","call_ids":[call]})
}

#[test]
fn python_to_native_and_back_preserves_identity_unresolved_calls_and_receipts() -> Result<()> {
    let dir = tempdir()?;
    let before = fixture(dir.path(), "seed")?;
    let ledger = Ledger::open(dir.path())?;
    ledger.startup()?;
    let mut msg = before["payload"].clone();
    msg["ticket_id"] = "py".into();
    msg["client_id"] = "another".into();
    assert_eq!(fingerprint(&msg)?, before["hash"]);
    let duplicate = ledger.admit(CHAT, &msg, "excluded", "never")?.unwrap();
    assert_eq!(duplicate["submission"], before["python"]);
    let check = ledger.execution(CHAT, &query("py", "pyrun", "pyadm", "pya"), &Value::Null)?;
    assert_eq!(check["calls"], before["calls"]);
    assert!(!check["calls"].to_string().contains("private"));
    assert_eq!(check["queue"], before["queue"]);
    let held = ledger.execution(CHAT, &query("legacyBusy", "old", "lost", ""), &Value::Null)?;
    assert_eq!(held["submission"], before["active"]);
    assert_eq!(held["submission"]["status"], "unknown");
    let next = ledger.continue_ticket(
        CHAT,
        "legacy",
        before["queue"]["revision"].as_u64().unwrap(),
        "next",
        "admit2",
    )?;
    assert_eq!(next["text"], "parked by Python");
    ledger.committed(CHAT, "legacy", "next", "admit2")?;
    ledger.settle(
        CHAT,
        "next",
        "admit2",
        &json!({"settled":true,"run_id":"next","status":"ok"}),
        "finished continuation",
    )?;
    native_turn(&ledger)?;
    let native = ledger.execution(
        CHAT,
        &query("native", "native_run", "native_adm", "c"),
        &Value::Null,
    )?;
    drop(ledger);
    let after = fixture(dir.path(), "read")?;
    let mut expected = before["runtime"].clone();
    expected["budget_used"] = serde_json::from_str(
        r#"{"tokens":322.0,"provider_calls":1.0,"cost_usd":1e-08,"wall_time_s":1.25}"#,
    )?;
    expected["version"] = (expected["version"].as_u64().unwrap() + 2).into();
    assert!(after["runtime"]["updated_at"].as_f64() >= expected["updated_at"].as_f64());
    expected["updated_at"] = after["runtime"]["updated_at"].clone();
    assert_eq!(after["runtime"], expected);
    assert_eq!(after["python"], before["python"]);
    assert_eq!(after["active"], before["active"]);
    assert_eq!(
        after["legacy"]["settlement"]["final_reply"],
        "finished continuation"
    );
    assert_eq!(after["native"], native["submission"]);
    assert_eq!(after["outer"], native["calls"]);
    assert_eq!(after["queue"], native["queue"]);
    Ok(())
}

fn native_turn(ledger: &Ledger) -> Result<()> {
    let run = "native_run";
    let adm = "native_adm";
    let initial = json!({"ticket_id":"native","text":"native test"});
    assert!(ledger.admit(CHAT, &initial, run, adm)?.is_none());
    ledger.committed(CHAT, "native", run, adm)?;
    let active = json!({"active_run_id":run,"active_admission_id":adm,"ticket_id":"native"});
    ledger.enqueue(
        CHAT,
        &json!({"ticket_id":"later","text":"later","delivery":"follow_up"}),
        "socket",
        &active,
    )?;
    let args = json!({"category":"operate","code":"inspect(λ)"});
    let permit = ledger.reserve_call(CHAT, run, adm, "c", "ipython", &args)?;
    ledger.finish_call(permit, "succeeded", "ok", 7)?;
    ledger.settle(
        CHAT,
        run,
        adm,
        &json!({"run_id":run,"settled":true,"settled_at":86.25,"status":"ok",
            "llm_calls":1,"total_tokens":322,"cost_usd":1e-8,"wall_time_s":1.25}),
        "native answer",
    )?;
    Ok(())
}

#[test]
fn python_can_open_a_new_native_database_and_migrate_its_other_domains() -> Result<()> {
    let dir = tempdir()?;
    native_turn(&Ledger::open(dir.path())?)?;
    let state = fixture(dir.path(), "read")?;
    assert_eq!(
        state["native"]["settlement"]["final_reply"],
        "native answer"
    );
    assert_eq!(state["runtime"]["mount_revision"], 0);
    assert_eq!(state["runtime"]["kernel_generation"], 0);
    assert_eq!(state["runtime"]["mutation_write_enabled"], false);
    assert_eq!(state["runtime"]["trust_profile"], "trusted-local.v1");
    assert_eq!(state["runtime"]["action_surface"], "trusted-local.v1");
    let reopened = Ledger::open(dir.path())?;
    reopened.startup()?;
    assert_eq!(state["queue"], reopened.snapshot(CHAT)?);
    Ok(())
}

#[test]
fn unsupported_or_malformed_ledger_is_not_partially_installed() -> Result<()> {
    for statement in [
        "CREATE TABLE schema_migration(version INTEGER PRIMARY KEY, applied_at REAL NOT NULL);INSERT INTO schema_migration VALUES(99,0);",
        "CREATE TABLE astb_input_ticket(ticket_id TEXT PRIMARY KEY,chat_id TEXT);",
        "CREATE VIEW astb_input_ticket AS SELECT 'bad' AS ticket_id;",
    ] {
        let dir=tempdir()?;
        let folder=dir.path().join("data/astb");
        std::fs::create_dir_all(&folder)?;
        let db=Connection::open(folder.join("astb.sqlite3"))?;
        db.execute_batch(statement)?;
        assert!(Ledger::open(dir.path()).is_err());
        assert!(!db.table_exists(None,"astb_run_settlement")?);
        assert!(!db.table_exists(None,"astb_chat_runtime")?);
    }
    Ok(())
}
