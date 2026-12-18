use anyhow::Result;
use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use serde_json::{json, Value};
use std::path::Path;
use variant1_runtime::goals::{apply, error_code, goal_tokens, GoalRequestUsage};

fn work(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("../../host/src/workspace/schema.sql"))?;
    db.execute(
        "INSERT OR IGNORE INTO work_schema_migration(version,applied_at,description)
        VALUES(5,1,'Fence synchronous Work handlers on lease expiry')",
        [],
    )?;
    Ok(())
}

fn run(db: &Connection, mut req: Value) -> Result<Value> {
    if req.get("chat_id").is_none() {
        req["chat_id"] = json!("owner");
    }
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let response = apply(&tx, &req)?;
    let supported: bool = tx.query_row(
        "SELECT max(version)<=6 AND max(version=5) FROM work_schema_migration",
        [],
        |row| row.get(0),
    )?;
    assert!(supported);
    tx.commit()?;
    Ok(response)
}

fn check(db: &Connection, req: Value, kind: &str) {
    let error = run(db, req).unwrap_err();
    assert_eq!(error_code(&error), Some(kind), "{error:#}");
}

fn tool(action: &str, binding: &Value, args: Value) -> Value {
    json!({"action":action,"chat_id":"owner","run_id":"model-run","generation":2,
        "scope":{"chat_id":"owner","kernel_generation":2,"goal_id":binding["attributed_id"]},
        "origin":{"chat_id":"owner","run_id":"model-run","kernel_generation":"2"},
        "arguments":args,"binding":binding})
}

fn current(db: &Connection) -> Result<Value> {
    run(db, json!({"action":"current"}))
}

fn binding(db: &Connection) -> Result<Value> {
    run(db, json!({"action":"binding"}))
}

fn model_goal(db: &Connection, budget: i64) -> Result<Value> {
    let result = run(
        db,
        tool(
            "create_goal",
            &binding(db)?,
            json!({"objective":"  Prepare the release  ","token_budget":budget}),
        ),
    )?;
    Ok(result["goal"].clone())
}

fn control(id: &Value, op: &str) -> Value {
    json!({"action":"control","operation":op,"goal_id":id})
}

fn charge(id: &Value, delta: i64, key: &str) -> Value {
    json!({"action":"charge","goal_id":id,"usage_key":key,"delta":delta})
}

#[test]
fn same_work_transaction_and_python_public_views() -> Result<()> {
    let db = Connection::open_in_memory()?;
    work(&db)?;
    assert!(apply(&db, &json!({"action":"current","chat_id":"owner"})).is_err());
    let tx = Transaction::new_unchecked(&db, TransactionBehavior::Immediate)?;
    apply(
        &tx,
        &json!({"action":"submit","chat_id":"owner","request_id":"one","objective":"Temporary"}),
    )?;
    assert_eq!(
        apply(&tx, &json!({"action":"current","chat_id":"owner"}))?["objective"],
        "Temporary"
    );
    tx.rollback()?;
    assert_eq!(current(&db)?, Value::Null);
    let initial = binding(&db)?;
    assert_eq!(
        initial,
        json!({"goal_id":"","objective_revision":0,"attributed_id":""})
    );
    assert_eq!(
        run(&db, tool("get_goal", &initial, json!({})))?,
        json!({"goal":null})
    );
    let goal = model_goal(&db, 30)?;
    let id = &goal["goal_id"];
    assert_eq!(id.as_str().unwrap().len(), 37);
    assert!(id.as_str().unwrap().starts_with("goal_"));
    assert_eq!(goal.as_object().unwrap().len(), 16);
    assert_eq!(goal["submission_pending"], false);
    assert_eq!(goal["completed_run_id"], Value::Null);
    assert_eq!(goal["objective"], "Prepare the release");
    assert_eq!(goal["session_id"], "owner");
    assert_eq!(goal["token_budget"], 30);
    assert!(goal.get("first_run_id").is_none());
    let observed = binding(&db)?;
    assert_eq!(
        observed,
        json!({"goal_id":id,"objective_revision":1,"attributed_id":id})
    );
    let read = run(&db, tool("get_goal", &initial, json!({})))?;
    assert_eq!(read["remaining_tokens"], 30);
    assert_eq!(read["goal"]["goal_id"], *id);
    check(
        &db,
        tool("create_goal", &observed, json!({"objective":"duplicate"})),
        "GoalConflict",
    );
    check(
        &db,
        tool("update_goal", &observed, json!({"status":"active"})),
        "GoalValidationError",
    );
    for field in ["scope", "origin"] {
        let mut update = tool("update_goal", &observed, json!({"status":"complete"}));
        update[field]["chat_id"] = json!("other");
        check(&db, update, "GoalConflict");
    }
    let mut stale = tool("update_goal", &observed, json!({"status":"complete"}));
    stale["generation"] = json!(3);
    check(&db, stale, "GoalConflict");
    let paused = run(
        &db,
        tool("update_goal", &observed, json!({"status":"paused"})),
    )?;
    assert_eq!(paused["goal"]["status_reason"], "Paused at your request");
    assert_eq!(paused["time_used_s"], paused["goal"]["time_used_s"]);
    assert_eq!(binding(&db)?["attributed_id"], "");
    check(
        &db,
        tool("update_goal", &observed, json!({"status":"complete"})),
        "GoalConflict",
    );
    let resumed = run(&db, control(id, "resume"))?;
    assert_eq!(resumed["status"], "active");
    assert_eq!(binding(&db)?, observed);
    assert_eq!(
        run(&db, json!({"action":"current","chat_id":"unrelated"}))?,
        Value::Null
    );
    Ok(())
}

#[test]
fn edits_survive_aba_and_accounting_does_not_replace_the_model_observation() -> Result<()> {
    let db = Connection::open_in_memory()?;
    work(&db)?;
    let goal = model_goal(&db, 200)?;
    let id = &goal["goal_id"];
    let initial = binding(&db)?;
    let mut edit = control(id, "edit");
    edit["objective"] = json!("New objective");
    edit["expected_version"] = json!(1);
    let edited = run(&db, edit.clone())?;
    assert_eq!(edited["version"], 2);
    check(&db, edit.clone(), "GoalVersionConflict");
    edit["expected_version"] = Value::Null;
    edit["objective"] = goal["objective"].clone();
    run(&db, edit.clone())?;
    run(&db, edit)?;
    let updated = binding(&db)?;
    assert_eq!(updated["objective_revision"], 3);
    run(&db, charge(id, 50, "req-1"))?;
    assert_eq!(binding(&db)?, updated);
    for status in ["paused", "blocked", "complete"] {
        let request = tool("update_goal", &initial, json!({"status":status}));
        let error = run(&db, request).unwrap_err();
        assert_eq!(error_code(&error), Some("GoalConflict"));
        assert!(error.to_string().contains("objective changed"));
    }
    let done = run(
        &db,
        tool("update_goal", &updated, json!({"status":"complete"})),
    )?;
    assert_eq!(done["tokens_used"], 50);
    assert_eq!(done["goal"]["completed_run_id"], "model-run");
    assert_eq!(done["goal"]["completed_at"], done["goal"]["updated_at"]);
    let event = json!({"action":"completion_event","run_id":"model-run"});
    assert_eq!(
        run(&db, event.clone())?,
        json!({"event":"achieved","goal_id":id,"time_used_s":done["time_used_s"],"tokens_used":50})
    );
    check(
        &db,
        tool("update_goal", &updated, json!({"status":"complete"})),
        "GoalConflict",
    );
    let next = model_goal(&db, 9)?;
    assert_ne!(next["goal_id"], *id);
    check(
        &db,
        tool("update_goal", &updated, json!({"status":"paused"})),
        "GoalConflict",
    );
    assert_eq!(current(&db)?["status"], "active");
    assert_eq!(run(&db, event)?["goal_id"], *id);
    Ok(())
}

#[test]
fn submissions_replay_without_replacing_a_different_goal_and_admit_once() -> Result<()> {
    let db = Connection::open_in_memory()?;
    work(&db)?;
    let request = json!({"action":"submit","request_id":"first","objective":"The first goal"});
    let original = run(&db, request.clone())?;
    assert_eq!(original["submission_pending"], true);
    let id = &original["goal_id"];
    let admit = |stage: bool| json!({"action":"admit","goal_id":id,"run_id":"first-run","submission":stage});
    assert_eq!(run(&db, admit(false))?, false);
    assert_eq!(run(&db, admit(true))?, true);
    assert_eq!(run(&db, admit(true))?, false);
    assert_eq!(current(&db)?["submission_pending"], false);
    let mut edit = control(id, "edit");
    edit["objective"] = json!("Changed objective");
    run(&db, edit)?;
    assert_eq!(run(&db, request.clone())?["objective"], "Changed objective");
    check(
        &db,
        json!({"action":"submit","request_id":"first","objective":"Changed objective"}),
        "GoalConflict",
    );
    let mut replace =
        json!({"action":"submit","request_id":"new","objective":"New goal","replace":true});
    check(&db, replace.clone(), "GoalConflict");
    replace["expected_goal_id"] = id.clone();
    let next = run(&db, replace.clone())?;
    assert_ne!(next["goal_id"], *id);
    assert_eq!(run(&db, request.clone())?["goal_id"], next["goal_id"]);
    assert_eq!(run(&db, replace.clone())?["goal_id"], next["goal_id"]);
    replace["request_id"] = json!("late");
    check(&db, replace.clone(), "GoalConflict");
    check(&db, control(id, "clear"), "GoalNotFound");
    assert_eq!(run(&db, admit(true))?, false);
    assert!(run(&db, control(&next["goal_id"], "clear"))?.is_null());
    assert!(run(&db, request)?.is_null());
    check(&db, replace, "GoalNotFound");
    assert_eq!(run(&db, json!({"action":"active_chat_ids"}))?, json!([]));
    Ok(())
}

#[test]
fn mutations_reject_missing_partial_cross_chat_and_replaced_bindings() -> Result<()> {
    let db = Connection::open_in_memory()?;
    work(&db)?;
    let empty = binding(&db)?;
    for invalid in [
        Value::Null,
        json!({}),
        json!({"goal_id":""}),
        json!({"objective_revision":1}),
        json!({"goal_id":"","objective_revision":1}),
    ] {
        let create = tool("create_goal", &invalid, json!({"objective":"stale"}));
        assert!(run(&db, create).is_err());
        assert!(current(&db)?.is_null());
    }
    let goal = model_goal(&db, 5)?;
    let seen = binding(&db)?;
    let done = tool("update_goal", &seen, json!({"status":"complete"}));
    for invalid in [
        empty,
        Value::Null,
        json!({"goal_id":goal["goal_id"]}),
        json!({"goal_id":goal["goal_id"],"objective_revision":0}),
    ] {
        let mut req = done.clone();
        req["binding"] = invalid;
        assert!(run(&db, req).is_err());
    }
    let mut absent = done.clone();
    absent.as_object_mut().unwrap().remove("binding");
    assert!(run(&db, absent).is_err());
    let mut cross = done.clone();
    cross["origin"]["run_id"] = json!("another-run");
    check(&db, cross, "GoalConflict");
    let other = run(
        &db,
        json!({"action":"submit","chat_id":"other","request_id":"other","objective":"other"}),
    )?;
    let mut forged = done.clone();
    forged["binding"]["goal_id"] = other["goal_id"].clone();
    check(&db, forged, "GoalConflict");
    assert_eq!(current(&db)?["status"], "active");
    run(&db, done)?;
    let mut invalid = seen;
    invalid["objective_revision"] = json!(9);
    check(
        &db,
        tool("create_goal", &invalid, json!({"objective":"different"})),
        "GoalConflict",
    );
    assert_eq!(current(&db)?["goal_id"], goal["goal_id"]);
    Ok(())
}

#[test]
fn only_charge_original_goal_and_preserve_idempotency_after_reopening() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("work.sqlite3");
    let db = Connection::open(&path)?;
    work(&db)?;
    let goal = model_goal(&db, 10)?;
    let id = &goal["goal_id"];
    let chargeable = json!({"action":"chargeable","goal_id":id});
    assert_eq!(run(&db, chargeable.clone())?, true);
    let sample = charge(id, 15, "settlement-1");
    let limited = run(&db, sample.clone())?;
    assert_eq!(limited["reached"], true);
    assert_eq!(limited["goal"]["status"], "budget_limited");
    assert_eq!(run(&db, chargeable.clone())?, true);
    drop(db);
    let db = Connection::open(&path)?;
    let replay = run(&db, sample)?;
    assert_eq!(replay["reached"], false);
    assert_eq!(replay["goal"], limited["goal"]);
    check(&db, charge(id, 5, "settlement-1"), "GoalConflict");
    check(&db, control(id, "resume"), "GoalConflict");
    assert_eq!(
        run(&db, charge(id, -10, "correction-1"))?["goal"]["status"],
        "paused"
    );
    assert_eq!(run(&db, chargeable.clone())?, false);
    assert_eq!(run(&db, charge(id, 6, "late"))?["goal"]["status"], "paused");
    assert_eq!(run(&db, control(id, "resume"))?["status"], "budget_limited");
    check(
        &db,
        tool("update_goal", &binding(&db)?, json!({"status":"blocked"})),
        "GoalConflict",
    );
    let done = run(
        &db,
        tool("update_goal", &binding(&db)?, json!({"status":"complete"})),
    )?;
    assert_eq!(done["goal"]["status"], "complete");
    assert_eq!(done["tokens_used"], 11);
    let first_time = done["time_used_s"].clone();
    let next = model_goal(&db, 12)?;
    let late = run(&db, charge(id, 4, "settlement-2"))?;
    assert_eq!(late["goal"]["goal_id"], *id);
    assert_eq!(late["goal"]["time_used_s"], first_time);
    assert_eq!(late["goal"]["tokens_used"], 15);
    assert_eq!(late["goal"]["status"], "complete");
    assert_eq!(run(&db, chargeable)?, false);
    check(
        &db,
        charge(&next["goal_id"], 4, "settlement-2"),
        "GoalConflict",
    );
    assert_eq!(current(&db)?["tokens_used"], 0);
    let mut cross = charge(&next["goal_id"], 4, "foreign");
    cross["chat_id"] = json!("other");
    assert!(run(&db, cross)?["goal"].is_null());
    assert_eq!(current(&db)?["tokens_used"], 0);
    run(&db, json!({"action":"delete_chat"}))?;
    run(&db, json!({"action":"delete_chat"}))?;
    assert!(current(&db)?.is_null());
    let late =
        json!({"action":"submit","request_id":"late","objective":"resurrect","run_id":"late"});
    assert!(run(&db, late.clone()).is_err());
    let mut other = late;
    other["chat_id"] = "neighbor".into();
    assert_eq!(run(&db, other)?["objective"], "resurrect");
    assert_eq!(
        db.query_row("SELECT count(*) FROM chat_goal_usage", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn cumulative_usage_settles_sparse_finals_corrections_and_cancelled_partials() {
    assert_eq!(
        goal_tokens(&json!({"input_tokens":100,"cached_input_tokens":60,"output_tokens":7})),
        47
    );
    assert_eq!(
        goal_tokens(&json!({"uncached_input_tokens":3,"input_tokens":100,"output_tokens":"2"})),
        5
    );
    assert_eq!(
        goal_tokens(&json!({"input_tokens":false,"output_tokens":-1})),
        0
    );
    let mut request = GoalRequestUsage::default();
    request.observe_partial(&json!({"uncached_input_tokens":22,"output_tokens":2}));
    request.observe_partial(&json!({"output_tokens":5}));
    assert_eq!(request.settle(None), 27);
    assert_eq!(request.settle(None), 0);
    assert_eq!(
        request.settle(Some(
            &json!({"input_tokens":0,"output_tokens":8,"reported_fields":["output_tokens"]})
        )),
        3
    );
    assert_eq!(
        request.settle(Some(
            &json!({"input_tokens":31,"cached_input_tokens":9,"output_tokens":8})
        )),
        0
    );
    request.observe_partial(&json!({"output_tokens":80}));
    assert_eq!(request.settle(None), 0);
    assert_eq!(request.total(), 30);
    assert_eq!(
        request.settle(Some(
            &json!({"output_tokens":0,"reported_fields":["output_tokens"]})
        )),
        -8
    );
    assert_eq!(request.total(), 22);
}

#[test]
fn legacy_migration_is_atomic_prioritizes_unfinished_and_never_runs_work() -> Result<()> {
    let db = Connection::open_in_memory()?;
    work(&db)?;
    assert_eq!(run(&db, json!({"action":"migrate"}))?, 0);
    db.execute_batch(
        "CREATE TABLE workflow_goal(goal_id TEXT,owner_chat_id TEXT,objective TEXT,status TEXT,
        completion_policy_json TEXT,updated_at REAL);
        CREATE TRIGGER interrupted BEFORE INSERT ON chat_goal WHEN new.goal_id='other'
        BEGIN SELECT RAISE(ABORT,'interrupted migration'); END;",
    )?;
    for (goal, chat, status, at) in [
        ("old", "owner", "succeeded", 9),
        ("live", "owner", "running", 2),
        ("other", "second", "succeeded", 5),
        ("bad", "third", "cancelled", 7),
    ] {
        db.execute("INSERT INTO workflow_goal VALUES(?1,?2,?1,?3,?4,?5)",
            params![goal,chat,status,json!({"entrypoint":"composer_goal","submission_request_id":format!("submit-{goal}")}).to_string(),at])?;
    }
    db.execute(
        "INSERT INTO workflow_goal VALUES('invalid','bad','ignored','running','{',10)",
        [],
    )?;
    let migrate = json!({"action":"migrate"});
    assert!(run(&db, migrate.clone()).is_err());
    assert!(current(&db)?.is_null());
    assert_eq!(
        db.query_row(
            "SELECT max(version) FROM work_schema_migration",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        5
    );
    db.execute_batch("DROP TRIGGER interrupted")?;
    assert_eq!(run(&db, migrate.clone())?, 2);
    let owner = current(&db)?;
    assert_eq!(owner["goal_id"], "live");
    assert_eq!(owner["status"], "paused");
    assert_eq!(owner["request_id"], "submit-live");
    assert_eq!(owner["submission_pending"], false);
    let other = run(&db, json!({"action":"current","chat_id":"second"}))?;
    assert_eq!(other["status"], "complete");
    assert_eq!(other["completed_at"], 5.0);
    assert_eq!(run(&db, json!({"action":"active_chat_ids"}))?, json!([]));
    assert_eq!(run(&db, migrate)?, 0);
    assert_eq!(
        db.query_row(
            "SELECT max(version) FROM work_schema_migration",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        6
    );
    Ok(())
}

#[test]
fn upgrades_old_columns_without_consuming_pending_or_resetting_usage() -> Result<()> {
    let db = Connection::open_in_memory()?;
    work(&db)?;
    let request =
        json!({"action":"submit","request_id":"first","objective":"Original","token_budget":5});
    let pending = run(&db, request.clone())?;
    db.execute_batch(
        "ALTER TABLE chat_goal DROP COLUMN objective_revision;
        ALTER TABLE chat_goal DROP COLUMN submitted_objective;
        ALTER TABLE chat_goal DROP COLUMN first_run_id;
        UPDATE chat_goal SET tokens_used=5, active_since=1;",
    )?;
    assert_eq!(binding(&db)?["objective_revision"], 1);
    assert_eq!(
        run(
            &db,
            json!({"action":"admit","goal_id":pending["goal_id"],"submission":true,"run_id":"not-admitted"})
        )?,
        false
    );
    let limited = run(&db, request)?;
    assert_eq!(limited["status"], "budget_limited");
    assert_eq!(limited["submission_pending"], true);
    assert_eq!(limited["tokens_used"], 5);
    assert!(limited["time_used_s"].as_f64().unwrap() > 1.0);
    assert_eq!(
        db.query_row("SELECT first_run_id FROM chat_goal", [], |row| row
            .get::<_, String>(0))?,
        ""
    );
    Ok(())
}

fn python(root: &Path, script: &str) -> Result<Value> {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()?;
    let python = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    let response = std::process::Command::new(python)
        .args(["-I", "-B", "-c"])
        .arg(format!(
            r#"
import json,sys,sqlite3
from pathlib import Path
from types import SimpleNamespace
sys.path.insert(0,sys.argv[1])
from chat_goals import ChatGoalStore, ChatGoalService
from work_fabric.repository import WorkRepository
path=WorkRepository(str(Path("work.sqlite3").resolve())).path
store=ChatGoalStore(path)
service=ChatGoalService(SimpleNamespace(),store)
{script}
"#
        ))
        .arg(backend)
        .env("VARIANT1_DATA_DIR", root)
        .env("VARIANT1_WORK_DB", root.join("work.sqlite3"))
        .current_dir(root)
        .output()?;
    assert!(
        response.status.success(),
        "{}",
        String::from_utf8_lossy(&response.stderr)
    );
    Ok(serde_json::from_slice(&response.stdout)?)
}

#[test]
#[ignore = "requires backend Python virtual environment"]
fn python_work_and_goal_store_open_native_rows_in_both_directions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let saved = python(
        root.path(),
        r#"
goal,_=store.create("owner","A < B & C",request_id="from-python",token_budget=90)
store.admit_turn("owner",goal.goal_id,"py",submission=True)
store.edit(goal.goal_id,"A < B & C 🎯")
store.apply_token_delta(goal.goal_id,15)
store.transition(goal.goal_id,"paused",reason="Paused by you")
print(json.dumps(service.tool_get("owner")))
"#,
    )?;
    let db = Connection::open(root.path().join("work.sqlite3"))?;
    work(&db)?;
    let observed = binding(&db)?;
    assert_eq!(observed["objective_revision"], 2);
    let read = run(&db, tool("get_goal", &observed, json!({})))?;
    assert_eq!(read, saved);
    let id = &observed["goal_id"];
    run(&db, control(id, "resume"))?;
    run(&db, charge(id, 8, "native-1"))?;
    let completed = run(
        &db,
        tool("update_goal", &observed, json!({"status":"complete"})),
    )?;
    let fresh = run(
        &db,
        json!({"action":"submit","request_id":"from-native","objective":"New 🎯"}),
    )?;
    assert_eq!(fresh["submission_pending"], true);
    drop(db);
    let receipt = python(
        root.path(),
        r#"
old=store.completed_by("owner","model-run")
assert old.tokens_used==23 and old.first_run_id=="py" and old.objective_revision==2
current=store.current("owner")
assert current.objective=="New 🎯" and current.request_id=="from-native" and current.submission_pending
assert store.admit_turn("owner",current.goal_id,"python-next",submission=True)
updated=service.tool_update("owner","paused")
print(json.dumps({"completed":old.to_dict(),"updated":updated}))
"#,
    )?;
    let mut archived = completed["goal"].clone();
    archived["version"] = json!(archived["version"].as_i64().unwrap() + 1);
    archived["updated_at"] = fresh["created_at"].clone();
    assert_eq!(receipt["completed"], archived);
    let db = Connection::open(root.path().join("work.sqlite3"))?;
    assert_eq!(current(&db)?, receipt["updated"]["goal"]);
    assert_eq!(
        db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?,
        "ok"
    );
    Ok(())
}

fn prepare(db: &Connection) -> Result<Value> {
    run(db, json!({"action":"prepare"}))
}

fn admission(plan: &Value, run: &str) -> Value {
    json!({"action":"admit","run_id":run,"submission":plan["submission"],"goal_id":plan["goal_id"],
        "objective_revision":plan["binding"]["objective_revision"],"expected_version":plan["goal"]["version"]})
}

fn finished(plan: &Value, run: &str, metadata: Value, receipt: Value) -> Value {
    json!({"action":"turn_finished","goal_id":plan["goal_id"],"run_id":run,"source":plan["source"],
        "objective_revision":plan["binding"]["objective_revision"],"metadata":metadata,"receipt":receipt})
}

#[test]
fn checks_live_goal_before_first_admission_and_rejects_old_resume_authority() -> Result<()> {
    let db = Connection::open_in_memory()?;
    work(&db)?;
    assert!(prepare(&db)?.is_null());
    let active = run(
        &db,
        json!({"action":"submit","request_id":"r","objective":"Original <objective> & </objective>"}),
    )?;
    let id = &active["goal_id"];
    assert!(run(&db, json!({"action":"prepare","expected_goal_id":"wrong"}))?.is_null());
    let first = prepare(&db)?;
    assert_eq!(first["display"], active["objective"]);
    assert_eq!(first["source"], "goal:submit");
    assert_eq!(first["submission"], true);
    assert_eq!(current(&db)?["submission_pending"], true);
    run(&db, control(id, "pause"))?;
    assert!(prepare(&db)?.is_null());
    run(&db, control(id, "resume"))?;
    assert_eq!(run(&db, admission(&first, "stale-version"))?, false);
    let live = prepare(&db)?;
    let mut stale = admission(&live, "stale-revision");
    stale["objective_revision"] = json!(2);
    assert_eq!(run(&db, stale)?, false);
    assert_eq!(run(&db, admission(&live, "first"))?, true);
    assert_eq!(run(&db, admission(&live, "first"))?, false);
    let continuation = prepare(&db)?;
    assert_eq!(continuation["source"], "goal:continue");
    assert_eq!(continuation["display"], "Continue toward the goal");
    let text = continuation["text"].as_str().unwrap();
    assert!(text.contains("Original &lt;objective&gt; &amp; &lt;/objective&gt;"));
    assert!(text.contains("no token budget"));
    assert_eq!(run(&db, admission(&continuation, "subsequent"))?, true);
    assert_eq!(run(&db, admission(&continuation, "subsequent"))?, false);
    assert_eq!(
        run(&db, json!({"action":"pause_for_stop"}))?,
        json!({"status":"paused"})
    );
    assert_eq!(current(&db)?["status_reason"], "Stopped by you");
    run(&db, control(id, "resume"))?;
    let stale_failure = finished(
        &continuation,
        "subsequent",
        json!({"_terminal_status":"error"}),
        json!({}),
    );
    assert_eq!(run(&db, stale_failure)?["status"], "active");
    let launch = json!({"action":"launch_failed","goal_id":id,"objective_revision":1,"expected_version":continuation["goal"]["version"]});
    assert_eq!(run(&db, launch)?["status"], "active");
    let launch = json!({"action":"launch_failed","goal_id":id,"objective_revision":1,"expected_version":current(&db)?["version"]});
    assert_eq!(run(&db, launch)?["status"], "blocked");
    assert!(prepare(&db)?.is_null());
    Ok(())
}

#[test]
fn terminal_failures_quota_cancellation_and_stale_receipts_are_fenced() -> Result<()> {
    let db = Connection::open_in_memory()?;
    work(&db)?;
    let goal = model_goal(&db, 9)?;
    let id = &goal["goal_id"];
    for (index, (metadata, status)) in [
        (json!({"_terminal_status":"error"}), "blocked"),
        (json!({"_terminal_reason":"provider_error"}), "blocked"),
        (
            json!({"_terminal_reason":"host_preflight_error"}),
            "blocked",
        ),
        (
            json!({"_terminal_reason":"transport_disconnected"}),
            "blocked",
        ),
        (
            json!({"_terminal_stop_reason":"error","_provider_failure_kind":"quota"}),
            "usage_limited",
        ),
        (
            json!({"_terminal_reason":"model_step_error","_provider_failure_kind":"quota"}),
            "usage_limited",
        ),
        (
            json!({"_terminal_status":"cancelled","_terminal_reason":"harness_error"}),
            "active",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let plan = prepare(&db)?;
        let run_id = format!("run-{index}");
        assert_eq!(run(&db, admission(&plan, &run_id))?, true);
        let mut request = finished(
            &plan,
            &run_id,
            metadata,
            json!({"detail":"fixture-private-response"}),
        );
        request["metadata"]["provider_detail"] = json!("fixture-private-response");
        let settled = run(&db, request.clone())?;
        assert_eq!(settled["status"], status);
        assert!(!settled.to_string().contains("fixture-private-response"));
        if status != "active" {
            assert!(prepare(&db)?.is_null());
            run(&db, control(id, "resume"))?;
        }
        assert_eq!(run(&db, request)?["status"], "active");
    }
    let plan = prepare(&db)?;
    let mut cancelled = finished(
        &plan,
        "cancelled",
        json!({"_terminal_status":"error"}),
        json!({}),
    );
    cancelled["cancelled"] = json!(true);
    assert_eq!(run(&db, cancelled)?["status"], "active");
    let mut stale = finished(&plan, "edited", json!({}), json!({}));
    stale["error"] = json!(true);
    let mut edit = control(id, "edit");
    edit["objective"] = json!("Revised");
    run(&db, edit)?;
    assert_eq!(run(&db, stale.clone())?["status"], "active");
    let next = run(
        &db,
        json!({"action":"submit","request_id":"new","replace":true,"expected_goal_id":id,"objective":"Replacement"}),
    )?;
    assert_eq!(run(&db, stale)?["goal_id"], next["goal_id"]);
    let new_plan = prepare(&db)?;
    let mut error = finished(&new_plan, "error", json!({}), json!({}));
    error["error"] = json!(true);
    assert_eq!(run(&db, error)?["status"], "blocked");
    Ok(())
}

#[test]
fn duplicate_empty_continuations_do_not_count_twice_and_success_resets_failed_tools() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let path = root.path().join("work.sqlite3");
    let db = Connection::open(&path)?;
    work(&db)?;
    let goal = run(
        &db,
        json!({"action":"submit","request_id":"r","objective":"Objective"}),
    )?;
    let id = &goal["goal_id"];
    let empty = |plan: &Value, run: &str| {
        finished(
            plan,
            run,
            json!({"_terminal_status":"ok","_terminal_reply_empty":true}),
            json!({"tool_calls":0}),
        )
    };
    for turn in ["submit", "continue1", "continue2"] {
        let plan = prepare(&db)?;
        assert_eq!(run(&db, admission(&plan, turn))?, true);
        assert_eq!(run(&db, empty(&plan, turn))?["status"], "active");
        assert_eq!(run(&db, empty(&plan, turn))?["status"], "active");
    }
    drop(db);
    let db = Connection::open(&path)?;
    let plan = prepare(&db)?;
    assert_eq!(run(&db, admission(&plan, "continue3"))?, true);
    let stop = run(&db, empty(&plan, "continue3"))?;
    assert_eq!(stop["status"], "blocked");
    assert!(stop["status_reason"]
        .as_str()
        .unwrap()
        .contains("no output"));
    assert!(prepare(&db)?.is_null());
    run(&db, control(id, "resume"))?;
    let plan = prepare(&db)?;
    let failed = json!({"tool_calls":2,"tool_results_by_status":{"error":2}});
    for turn in 0..7 {
        let key = format!("tools{turn}");
        let receipt = match turn {
            2 => json!({"tool_calls":1,"tool_results_by_status":{"ok":1,"error":1}}),
            3 => json!({"tool_calls":0}),
            _ => failed.clone(),
        };
        assert_eq!(run(&db, admission(&plan, &key))?, true);
        let status = run(&db, finished(&plan, &key, json!({}), receipt))?;
        if turn < 6 {
            assert_eq!(status["status"], "active");
        } else {
            assert_eq!(status["status"], "blocked");
            assert!(status["status_reason"]
                .as_str()
                .unwrap()
                .contains("Execution failed"));
        }
    }
    assert!(prepare(&db)?.is_null());
    Ok(())
}

#[test]
#[ignore = "requires backend Python virtual environment"]
fn quoted_prompt_and_budget_notes_match_python_exactly() -> Result<()> {
    use variant1_runtime::goals::{
        budget_reached_note, continuation_prompt, current_objective_note, objective_changed_note,
    };
    let root = tempfile::tempdir()?;
    let reference = python(
        root.path(),
        r#"
from chat_goals.prompts import continuation_prompt, current_objective_note, objective_changed_note, budget_reached_note
goal,_=store.create("owner","<proposal> & </objective> 🎯",token_budget=27)
active,_=store.apply_token_delta(goal.goal_id,15)
limited,_=store.apply_token_delta(goal.goal_id,17)
print(json.dumps({
    "active":active.to_dict(),"limited":limited.to_dict(),
    "submission":continuation_prompt(active,submission=True),
    "continuation":continuation_prompt(active),
    "current":current_objective_note(active),
    "changed":objective_changed_note(active),
    "limited_note":budget_reached_note(limited)
}))
"#,
    )?;
    let active = &reference["active"];
    assert_eq!(reference["submission"], continuation_prompt(active, true)?);
    assert_eq!(
        reference["continuation"],
        continuation_prompt(active, false)?
    );
    assert_eq!(reference["current"], current_objective_note(active)?);
    assert_eq!(reference["changed"], objective_changed_note(active)?);
    assert_eq!(
        reference["limited_note"],
        budget_reached_note(&reference["limited"])?
    );
    Ok(())
}

#[test]
fn limits_unicode_validation_and_opaque_usage_key_replay_are_safe() -> Result<()> {
    let db = Connection::open_in_memory()?;
    work(&db)?;
    let initial = binding(&db)?;
    for bad in [
        json!(true),
        json!(-1),
        json!(0),
        json!(1.5),
        json!("1.5"),
        json!("9007199254740993"),
    ] {
        check(
            &db,
            tool(
                "create_goal",
                &initial,
                json!({"objective":"Objective","token_budget":bad}),
            ),
            "GoalValidationError",
        );
    }
    for invalid in ["\u{001c}  ".to_string(), "🎯".repeat(32_001)] {
        check(
            &db,
            tool("create_goal", &initial, json!({"objective":invalid})),
            "GoalValidationError",
        );
    }
    let allowed = "🎯".repeat(32_000);
    let created = run(
        &db,
        tool(
            "create_goal",
            &initial,
            json!({"objective":allowed,"token_budget":" 50 "}),
        ),
    )?;
    assert_eq!(created["goal"]["objective"], allowed);
    let id = &created["goal"]["goal_id"];
    let key = "opaque-settlement-key";
    run(&db, charge(id, 0, key))?;
    assert_eq!(current(&db)?["version"], 1);
    check(&db, charge(id, 9, key), "GoalConflict");
    let stored = db.query_row("SELECT usage_key FROM chat_goal_usage", [], |r| {
        r.get::<_, String>(0)
    })?;
    assert!(!stored.contains(key));
    assert_eq!(stored.len(), 64);
    run(&db, charge(id, 55, "charge"))?;
    assert!(prepare(&db)?.is_null());
    assert_eq!(current(&db)?["status"], "budget_limited");
    Ok(())
}

#[test]
fn startup_pauses_just_active_goals_once_and_preserves_charges() -> Result<()> {
    let db = Connection::open_in_memory()?;
    work(&db)?;
    let goal = model_goal(&db, 200)?;
    let id = &goal["goal_id"];
    run(&db, charge(id, 17, "old-request"))?;
    for (chat, status) in [
        ("other", "paused"),
        ("done", "complete"),
        ("limit", "budget_limited"),
    ] {
        run(
            &db,
            json!({"action":"submit", "chat_id":chat, "request_id":"saved","objective":"kept"}),
        )?;
        db.execute("UPDATE chat_goal SET status=?1,active_since=NULL,status_reason='kept' WHERE chat_id=?2", [status, chat])?;
    }
    let active = current(&db)?;
    run(&db, json!({"action":"migrate"}))?;
    assert_eq!(current(&db)?["status"], "active");
    assert_eq!(run(&db, json!({"action":"startup"}))?, 1);
    let held = current(&db)?;
    assert_eq!(held["status"], "paused");
    assert_eq!(held["tokens_used"], 17);
    assert_eq!(held["version"], active["version"].as_i64().unwrap() + 1);
    assert_eq!(held["goal_id"], *id);
    assert_eq!(binding(&db)?["attributed_id"], "");
    assert_eq!(run(&db, json!({"action":"startup"}))?, 0);
    assert_eq!(run(&db, json!({"action":"prepare"}))?, Value::Null);
    assert_eq!(current(&db)?, held);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM chat_goal WHERE status_reason='kept'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        3
    );
    let mut resume = control(id, "resume");
    resume["expected_version"] = active["version"].clone();
    check(&db, resume.clone(), "GoalVersionConflict");
    resume["expected_version"] = held["version"].clone();
    run(&db, resume)?;
    run(&db, charge(id, 17, "old-request"))?;
    assert_eq!(current(&db)?["tokens_used"], 17);
    assert!(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_goal_activation a JOIN chat_goal g USING(chat_id,goal_id,active_since)
         WHERE a.chat_id='owner' AND g.status='active')",[], |r|r.get::<_,bool>(0))?);
    run(&db, json!({"action":"delete_chat"}))?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM native_goal_activation", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}
