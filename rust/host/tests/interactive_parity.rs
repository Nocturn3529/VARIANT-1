use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::tempdir;
use variant1_host::sessions::interactive::{fingerprint, Ledger};

const CHAT: &str = "chat:branch_py";

const DB: &str = "data/astb/astb.sqlite3";

fn query(ticket: &str, run: &str, admission: &str, call: &str) -> Value {
    json!({"ticket_id":ticket,"session_id":CHAT,"run_id":run,"admission_id":admission,
        "request_id":"check","call_ids":[call]})
}

#[test]
fn legacy_identity_unresolved_calls_and_receipts_survive_native_restart() -> Result<()> {
    let dir = tempdir()?;
    drop(Ledger::open(dir.path())?);
    Connection::open(dir.path().join(DB))?
        .execute_batch(include_str!("fixtures/legacy_ledger.sql"))?;
    let before: Value = serde_json::from_str(include_str!("fixtures/legacy_receipts.json"))?;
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
    let db = Connection::open(dir.path().join(DB))?;
    let runtime:String=db.query_row(
        "SELECT budget_used_json FROM astb_chat_runtime WHERE chat_id=? AND kernel_generation=19
        AND catalog_release_id='old_release' AND environment_digest='fixed' AND mount_revision=7 AND version=4",
        [CHAT],|r|r.get(0))?;
    let expected: Value = serde_json::from_str(
        r#"{"tokens":322.0,"provider_calls":1.0,"cost_usd":1e-8,"wall_time_s":1.25}"#,
    )?;
    assert_eq!(serde_json::from_str::<Value>(&runtime)?, expected);
    let (hash,outcome):(String,String)=db.query_row(
        "SELECT request_fingerprint,outcome_json FROM astb_outer_tool_call WHERE chat_id=? AND run_id='native_run' AND call_id='c'",
        [CHAT],|r|Ok((r.get(0)?,r.get(1)?)))?;
    assert_eq!(
        hash,
        "a6732d16d43ebce72d7388dc9a7fdadb54740c418bc80ade85d07788f4878cb2"
    );
    let outcome: Value = serde_json::from_str(&outcome)?;
    assert_eq!(outcome["tool"], "ipython");
    assert_eq!(outcome["call_id"], "c");
    assert!(outcome.get("args").is_none());
    drop(db);
    let reopened = Ledger::open(dir.path())?;
    reopened.startup()?;
    let read = |ticket, run, admission, call| {
        reopened.execution(CHAT, &query(ticket, run, admission, call), &Value::Null)
    };
    assert_eq!(
        read("py", "pyrun", "pyadm", "pya")?["submission"],
        before["python"]
    );
    assert_eq!(
        read("legacyBusy", "old", "lost", "")?["submission"],
        before["active"]
    );
    assert_eq!(
        read("legacy", "next", "admit2", "")?["submission"]["settlement"]["final_reply"],
        "finished continuation"
    );
    let after = read("native", "native_run", "native_adm", "c")?;
    for key in ["submission", "calls", "queue"] {
        assert_eq!(after[key], native[key]);
    }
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
fn new_native_database_reopens_with_the_expected_runtime_defaults() -> Result<()> {
    let dir = tempdir()?;
    let ledger = Ledger::open(dir.path())?;
    native_turn(&ledger)?;
    let queue = ledger.snapshot(CHAT)?;
    drop(ledger);
    let db = Connection::open(dir.path().join(DB))?;
    assert!(db.query_row(
        "SELECT mount_revision=0 AND kernel_generation=0 AND mutation_write_enabled=0
        AND trust_profile='trusted-local.v1' AND action_surface='trusted-local.v1'
        FROM astb_chat_runtime WHERE chat_id=?",
        [CHAT],
        |r| r.get::<_, bool>(0)
    )?);
    let reopened = Ledger::open(dir.path())?;
    reopened.startup()?;
    let state = reopened.execution(
        CHAT,
        &query("native", "native_run", "native_adm", "c"),
        &Value::Null,
    )?;
    assert_eq!(
        state["submission"]["settlement"]["final_reply"],
        "native answer"
    );
    assert_eq!(queue, reopened.snapshot(CHAT)?);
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
