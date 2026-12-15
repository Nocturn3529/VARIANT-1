#[path = "children/history.rs"]
mod history;

#[path = "children/inspection.rs"]
mod inspection;

use anyhow::{bail, ensure, Result};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch};
use variant1_runtime::{
    bridge::Cancellation,
    broker::{ToolRegistry, ToolRuntime},
    children::{self, JOB_KIND},
    context::SessionContext,
    execution_store::new_execution_id,
    kernel::{CellRequest, KernelConfig, KernelManager},
};

const SCHEMA: &str = include_str!("../../host/src/workspace/schema.sql");
const PARENT: &str = "parent";

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn submission(chat: &str, nested: &str) -> Value {
    json!({"action":"spawn","parent_chat_id":chat,"task":"check fixture","name":"fixture","context":"local only",
        "cwd":std::env::temp_dir(),"workspace_root_ids":["workspace"],
        "scope":{"chat_id":chat,"workspace_id":"workspace","goal_id":"goal","kernel_generation":4},
        "origin":{"chat_id":chat,"run_id":"run","outer_tool_call_id":"outer","cell_execution_id":"cell","nested_call_id":nested},
        "model_route":{"provider":"fixture","model":"demo","adapter":"local"}})
}

fn handle(child: &Value) -> Value {
    json!({"service":"children","kind":"child","revision":1,"id":child["child_id"],"generation":child["run_generation"]})
}

fn target(child: &Value, action: &str) -> Value {
    json!({"action":action,"child_id":child["child_id"],"parent_chat_id":child["parent_chat_id"],"generation":child["run_generation"]})
}

fn job(db: &Connection, id: &str) -> Result<Value> {
    let encoded:String=db.query_row(
        "SELECT json_object('job_id',job_id,'owner',json_object('kind',owner_kind,'id',owner_id),
        'kind',kind,'status',status,'scope',json(scope_json),'input_manifest',json(input_manifest_json),
        'lease',json_object('epoch',lease_epoch,'owner',lease_owner,'expires_at',lease_expires_at),
        'cancel_requested',json(CASE WHEN cancel_requested THEN 'true' ELSE 'false' END))
        FROM work_job WHERE job_id=?",[id],|r|r.get(0))?;
    Ok(serde_json::from_str(&encoded)?)
}

fn enqueue(db: &Connection, data: &Value) -> Result<Value> {
    ensure!(!db.is_autocommit() && data["kind"] == JOB_KIND && data["max_attempts"] == 1);
    let id = new_execution_id("job")?;
    let at = now();
    db.execute("INSERT INTO work_job(job_id,owner_kind,owner_id,kind,status,scope_json,chat_id,workspace_id,goal_id,
        input_manifest_json,max_attempts,idempotency_key,request_fingerprint,available_at,created_at,updated_at)
        VALUES(?,?,?,?,'queued',?,?,?,?,?,1,?,?,?,?,?)",params![id,data["owner_kind"].as_str(),data["owner_id"].as_str(),
        data["kind"].as_str(),data["scope"].to_string(),data["scope"]["chat_id"].as_str(),data["scope"]["workspace_id"].as_str(),
        data["scope"]["goal_id"].as_str(),data["input_manifest"].to_string(),data["idempotency_key"].as_str(),data.to_string(),at,at,at])?;
    job(db, &id)
}

fn cancel(db: &Connection, data: &Value) -> Result<Value> {
    let id = data["job_id"].as_str().unwrap();
    let row = job(db, id)?;
    ensure!(!db.is_autocommit() && row["scope"]["chat_id"] == data["chat_id"]);
    let immediate = row["status"] != "running";
    let at = now();
    db.execute("UPDATE work_job SET status=CASE WHEN ?1 THEN 'cancelled' ELSE status END,cancel_requested=1,cancel_reason=?2,
        lease_owner=CASE WHEN ?1 THEN '' ELSE lease_owner END,lease_expires_at=CASE WHEN ?1 THEN NULL ELSE lease_expires_at END,
        completed_at=?3,updated_at=?4,revision=revision+1 WHERE job_id=?5 AND cancel_requested=0",
        params![immediate,data["reason"].as_str(),immediate.then_some(at),at,id])?;
    job(db, id)
}

#[derive(Clone)]
struct Work(Arc<Mutex<Connection>>);
impl Work {
    fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")?;
        db.execute_batch(SCHEMA)?;
        Ok(Self(Arc::new(Mutex::new(db))))
    }
    fn memory() -> Result<Self> {
        Self::open(Path::new(":memory:"))
    }
    fn transaction<T>(&self, run: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = run(&tx)?;
        tx.commit()?;
        Ok(value)
    }
    fn apply(&self, request: &Value) -> Result<Value> {
        self.transaction(|db| {
            children::apply(db, request, &|args| enqueue(db, args), &|args| {
                cancel(db, args)
            })
        })
    }
    fn claim(&self, child: &Value) -> Result<Value> {
        self.transaction(|db|{
            let id=child["work_job_id"].as_str().unwrap();
            ensure!(db.execute("UPDATE work_job SET status='running',lease_owner='fixture',lease_epoch=lease_epoch+1,
                lease_expires_at=?,revision=revision+1,attempt=attempt+1 WHERE job_id=? AND status='queued' AND cancel_requested=0",params![now()+60.0,id])?==1);
            job(db,id)
        })
    }
    fn update_status(&self, job: &Value, status: &str) -> Result<()> {
        self.transaction(|db| {
            ensure!(
                db.execute(
                    "UPDATE work_job SET status=?,updated_at=? WHERE job_id=?",
                    params![status, now(), job["job_id"].as_str()]
                )? == 1
            );
            Ok(())
        })
    }
    fn complete(&self, job: &Value, outcome: &Value) -> Result<Value> {
        self.transaction(|db|{
            let report=children::complete(db,job,outcome)?;
            ensure!(db.execute("UPDATE work_job SET status=?,updated_at=? WHERE job_id=? AND status='running' AND lease_epoch=?",
                params![report["status"].as_str(),now(),job["job_id"].as_str(),job["lease"]["epoch"].as_u64()])?==1);
            Ok(report)
        })
    }
}

#[test]
fn admissions_and_job_enqueue_are_atomic_idempotent_and_scoped() -> Result<()> {
    let work = Work::memory()?;
    let request = submission(PARENT, "one");
    assert!(children::apply(
        &work.0.lock().unwrap(),
        &request,
        &|_| bail!("not reached"),
        &|_| bail!("not reached")
    )
    .is_err());
    let failed = work.transaction(|db| {
        children::apply(
            db,
            &request,
            &|data| {
                let mut forged = enqueue(db, data)?;
                forged["input_manifest"]["generation"] = 7.into();
                Ok(forged)
            },
            &|_| bail!("not reached"),
        )
    });
    assert!(failed.is_err());
    assert_eq!(
        work.transaction(|db| Ok(
            db.query_row("SELECT COUNT(*) FROM work_job", [], |r| r.get::<_, u32>(0))?
        ))?,
        0
    );
    let admitted = work.apply(&request)?;
    assert_eq!(admitted["status"], "queued");
    assert_eq!(work.apply(&request)?, admitted);
    let mut conflict = request.clone();
    conflict["task"] = "different".into();
    assert!(work.apply(&conflict).is_err());
    let mut secret = submission(PARENT, "secret");
    secret["model_route"]["nested"] = json!([{"TOKEN":"forbidden"}]);
    assert!(work.apply(&secret).is_err());
    assert!(work.apply(&submission("worker:background", "x")).is_err());
    assert!(work
        .apply(&submission(
            admitted["child_chat_id"].as_str().unwrap(),
            "x"
        ))
        .is_err());
    let foreign = work.apply(&submission("other", "one"))?;
    assert_ne!(admitted["child_id"], foreign["child_id"]);
    for op in [
        "inspect",
        "refresh",
        "handle_wait",
        "restart",
        "send",
        "cancel",
    ] {
        let mut req = target(&admitted, op);
        req["parent_chat_id"] = "other".into();
        req["text"] = "forged".into();
        assert!(work.apply(&req).is_err(), "{op}");
    }
    let list = work.apply(&json!({"action":"list","parent_chat_id":PARENT}))?;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["child_id"], admitted["child_id"]);
    assert!(work
        .apply(&json!({"action":"wait","parent_chat_id":PARENT,"targets":[handle(&foreign)]}))
        .is_err());
    Ok(())
}

#[test]
fn worker_requires_an_unexpired_lease_for_start_ack_and_single_completion() -> Result<()> {
    let work = Work::memory()?;
    let child = work.apply(&submission(PARENT, "a"))?;
    let job = work.claim(&child)?;
    let begin = json!({"action":"begin","job":job});
    for (path, bad) in [
        ("/job/lease/owner", json!("foreign")),
        ("/job/lease/epoch", json!(3)),
        ("/job/owner/id", json!("x")),
        ("/job/scope/chat_id", json!("other")),
        ("/job/scope/workspace_id", json!("other")),
        ("/job/input_manifest/generation", json!(2)),
        ("/job/cancel_requested", json!(true)),
    ] {
        let mut invalid = begin.clone();
        *invalid.pointer_mut(path).unwrap() = bad;
        assert!(work.apply(&invalid).is_err(), "{path}");
    }
    let mut send = target(&child, "send");
    send["text"] = "before start".into();
    work.apply(&send)?;
    let assignment = work.apply(&begin)?;
    assert_eq!(assignment["child_chat_id"], child["child_chat_id"]);
    assert_eq!(assignment["task"], "check fixture");
    assert_eq!(assignment["scope"]["goal_id"], "goal");
    assert_eq!(assignment["scope"]["chat_id"], PARENT);
    assert_eq!(assignment["work_scope"]["chat_id"], child["child_chat_id"]);
    assert_eq!(assignment["work_scope"]["goal_id"], "goal");
    assert_eq!(child["work_scope"]["chat_id"], child["child_chat_id"]);
    assert_eq!(assignment["workspace_root_ids"], json!(["workspace"]));
    assert!(work.apply(&begin).is_err());
    let read = json!({"action":"messages","job":job});
    let mail = work.apply(&read)?;
    assert_eq!(mail[0]["text"], "before start");
    let ack = json!({"action":"ack","job":job,"message_ids":[mail[0]["message_id"],mail[0]["message_id"],"unknown"]});
    assert_eq!(work.apply(&ack)?["acknowledged"], 1);
    assert_eq!(work.apply(&ack)?["acknowledged"], 0);
    assert_eq!(work.apply(&read)?, json!([]));
    send["text"] = "next".into();
    work.apply(&send)?;
    let set_expiry = |delta: f64| {
        work.transaction(|db| {
            db.execute(
                "UPDATE work_job SET lease_expires_at=? WHERE job_id=?",
                params![now() + delta, job["job_id"].as_str()],
            )?;
            Ok(())
        })
    };
    set_expiry(-1.0)?;
    let output = json!({"status":"completed","result_text":"done","usage":{"work":3},"outcome":{"status":"ok","independently_verified":true}});
    assert!(work.apply(&read).is_err());
    assert!(work.apply(&ack).is_err());
    assert!(work.complete(&job, &output).is_err());
    set_expiry(60.0)?;
    let stale = work.transaction(|db| {
        db.execute(
            "UPDATE work_job SET lease_epoch=lease_epoch+1 WHERE job_id=?",
            [job["job_id"].as_str()],
        )?;
        crate::job(db, job["job_id"].as_str().unwrap())
    })?;
    assert!(work.complete(&job, &output).is_err());
    assert!(work.complete(&stale, &json!({"status":"running"})).is_err());
    let completion = work.complete(&stale, &output)?;
    assert_eq!(completion["status"], "succeeded");
    assert!(work.complete(&stale, &output).is_err());
    assert!(work.apply(&send).is_err());
    let result = work.apply(&target(&child, "inspect"))?;
    assert_eq!(result["reported_text"], "done");
    assert_eq!(result["outcome"]["independently_verified"], false);
    assert!(result["result_text"]
        .as_str()
        .unwrap()
        .contains("Self-reported"));
    assert_eq!(result["messages"].as_array().unwrap().len(), 3);
    assert_eq!(result["messages"][2]["direction"], "child_to_parent");
    assert_eq!(result["messages"][2]["text"], result["result_text"]);
    Ok(())
}

#[test]
fn queued_and_running_cancel_fence_messages_restart_and_former_worker() -> Result<()> {
    let work = Work::memory()?;
    let initial = work.apply(&submission(PARENT, "x"))?;
    assert!(work.apply(&target(&initial, "restart")).is_err());
    let cancelled = work.apply(&target(&initial, "cancel"))?;
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(work.apply(&target(&initial, "cancel"))?, cancelled);
    let second = work.apply(&target(&initial, "restart"))?;
    assert_eq!(second["run_generation"], 2);
    assert_ne!(second["work_job_id"], initial["work_job_id"]);
    assert_eq!(second["child_id"], initial["child_id"]);
    assert_eq!(work.apply(&target(&initial, "refresh"))?, second);
    for op in ["inspect", "handle_wait", "cancel", "restart", "send"] {
        let mut req = target(&initial, op);
        req["text"] = "stale".into();
        assert!(work.apply(&req).is_err(), "{op}");
    }
    let job = work.claim(&second)?;
    work.apply(&json!({"action":"begin","job":job}))?;
    let mut send = target(&second, "send");
    send["text"] = "generation two".into();
    work.apply(&send)?;
    assert_eq!(work.apply(&target(&second, "cancel"))?["status"], "running");
    assert!(work.apply(&send).is_err());
    assert!(work.apply(&target(&second, "restart")).is_err());
    assert!(work
        .complete(&job, &json!({"status":"completed","result_text":"late"}))
        .is_err());
    work.update_status(&job, "cancelled")?;
    assert_eq!(
        work.apply(&target(&second, "inspect"))?["status"],
        "cancelled"
    );
    let third = work.apply(&target(&second, "restart"))?;
    assert_eq!(third["run_generation"], 3);
    assert_eq!(
        work.apply(&target(&third, "inspect"))?["messages"],
        json!([])
    );
    assert!(work.apply(&json!({"action":"begin","job":job})).is_err());
    Ok(())
}

#[test]
fn wait_updates_are_chat_scoped_generation_specific_and_recovery_survives_reopen() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("work.sqlite3");
    let work = Work::open(&path)?;
    let child = work.apply(&submission(PARENT, "one"))?;
    let other = work.apply(&submission(PARENT, "two"))?;
    let mut wait = json!({"action":"wait","parent_chat_id":PARENT,"targets":[child["child_id"],handle(&child)]});
    let first = work.apply(&wait)?;
    assert_eq!(first["selected_count"], 1);
    assert_eq!(first["settled"], false);
    assert_eq!(first["updates"], json!([]));
    let job = work.claim(&child)?;
    work.apply(&json!({"action":"begin","job":job}))?;
    work.update_status(&job, "unknown_effect")?;
    drop(work);
    let work = Work::open(&path)?;
    wait["after_cursor"] = first["cursor"].clone();
    let recovered = work.apply(&wait)?;
    assert_eq!(recovered["settled"], true);
    assert_eq!(recovered["updates"][0]["status"], "interrupted");
    assert_eq!(recovered["items"][0]["attention"], true);
    assert_eq!(recovered["items"][0]["terminal"], false);
    assert!(recovered["revision"].as_u64() > first["revision"].as_u64());
    wait["after_cursor"] = recovered["cursor"].clone();
    assert_eq!(work.apply(&wait)?["updates"], json!([]));
    assert!(work
        .apply(
            &json!({"action":"wait","parent_chat_id":"other","after_cursor":recovered["cursor"]})
        )
        .is_err());
    let restarted = work.apply(&target(&child, "restart"))?;
    assert!(work.apply(&wait).is_err());
    wait["targets"] = json!([handle(&restarted), handle(&child)]);
    assert!(work.apply(&wait).is_err());
    wait["targets"] = json!([handle(&restarted)]);
    let next = work.claim(&restarted)?;
    work.apply(&json!({"action":"begin","job":next}))?;
    let report = "東京".repeat(1_100);
    work.complete(
        &next,
        &json!({"status":"completed","result_text":report,"usage":{"turns":1}}),
    )?;
    let updated = work.apply(&wait)?;
    assert_eq!(updated["updates"][0]["run_generation"], 2);
    assert_eq!(updated["updates"][0]["report_truncated"], true);
    assert_eq!(
        updated["updates"][0]["reported_text"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        2000
    );
    assert_eq!(updated["items"][0]["result_available"], true);
    let roster = work.apply(&json!({"action":"wait","parent_chat_id":PARENT,"limit":1}))?;
    assert_eq!(roster["items"][0]["child_id"], other["child_id"]);
    assert_eq!(roster["truncated"], true);
    assert_eq!(roster["roster_total"], 2);
    let tree = work.apply(&json!({"action":"tree","parent_chat_id":PARENT}))?;
    assert_eq!(tree["statuses"], json!({"completed":1,"queued":1}));
    Ok(())
}

#[test]
fn capacity_is_per_parent_and_success_without_completion_is_interrupted() -> Result<()> {
    let work = Work::memory()?;
    let mut children = vec![];
    for i in 0..16 {
        children.push(work.apply(&submission(PARENT, &i.to_string()))?);
    }
    assert!(work.apply(&submission(PARENT, "extra")).is_err());
    assert_eq!(
        work.apply(&submission(PARENT, "0"))?["child_id"],
        children[0]["child_id"]
    );
    work.apply(&submission("other", "extra"))?;
    let first = work.claim(&children[0])?;
    work.apply(&json!({"action":"begin","job":first}))?;
    work.update_status(&first, "succeeded")?;
    assert_eq!(
        work.apply(&target(&children[0], "inspect"))?["status"],
        "interrupted"
    );
    work.apply(&submission(PARENT, "extra"))?;
    Ok(())
}

async fn cell(
    manager: &KernelManager,
    tools: &ToolRuntime,
    cwd: &Path,
    chat: &str,
    id: &str,
    code: &str,
) -> Result<String> {
    let mut request = CellRequest {
        chat_id: chat.to_owned(),
        generation: manager.generation(chat)?,
        run_id: "run".into(),
        outer_tool_call_id: format!("outer-{id}"),
        execution_id: id.to_owned(),
        cwd: cwd.to_owned(),
        namespace: json!({"work_scope":{"goal_id":"test-goal"}}),
        code: code.to_owned(),
        timeout: Some(Duration::from_secs(12)),
    };
    let handler = tools.prepare(&mut request, "operate")?;
    let (_keep, rx) = watch::channel(false);
    let (progress, _events) = mpsc::channel(32);
    let result = tokio::time::timeout(
        Duration::from_secs(25),
        manager.execute(request, handler, rx, progress),
    )
    .await??;
    ensure!(result.status == "ok", "{}", result.text);
    Ok(result.text)
}

#[tokio::test]
async fn cpython_parent_round_trips_handles_messages_wait_cursors_and_restart() -> Result<()> {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    if !app
        .join(if cfg!(windows) {
            "backend/.venv/Scripts/python.exe"
        } else {
            "backend/.venv/bin/python"
        })
        .exists()
    {
        eprintln!("Skipping child handle test without checkout Python");
        return Ok(());
    }
    let root = tempfile::tempdir()?;
    let work = Work::open(&root.path().join("work.sqlite3"))?;
    let worker = work.clone();
    let mut registry = ToolRegistry::default();
    children::register(
        &mut registry,
        Arc::new(move |request| {
            let mut request = request.clone();
            if request["action"] == "spawn" {
                request["model_route"] =
                    json!({"provider":"fixture","model":"local","adapter":"local"});
            }
            worker.apply(&request)
        }),
    )?;
    let manager = KernelManager::open(KernelConfig::source(app, root.path(), "children")?)?;
    let tools = ToolRuntime::with_registry(root.path(), "children", &manager, registry)?;
    let test=async{
        let created=cell(&manager,&tools,root.path(),PARENT,"admit",r#"
task = children.spawn(task="Check fixture", name="reader", context="No remote calls")
assert task.metadata["status"] == "queued", task
sent = task.send(text="Look at the second fixture")
assert sent.id == task.id
assert task.inspect()["messages"][0]["text"] == "Look at the second fixture"
assert children.list()[0].id == task.id
assert children.tree()["statuses"] == {"queued": 1}
waiting = children.wait(targets=[task], timeout_s=0)
assert waiting["items"][0]["handle"].id == task.id
assert waiting["updates"] == [] and waiting["reason"] == "snapshot"
print(task.id)
"#).await?;
        let child=work.apply(&json!({"action":"list","parent_chat_id":PARENT}))?[0].clone();
        ensure!(child["child_id"]==created.trim());
        let job=work.claim(&child)?;
        let started=work.apply(&json!({"action":"begin","job":job}))?;
        ensure!(started["scope"]["chat_id"]==PARENT && started["work_scope"]["chat_id"]==child["child_chat_id"]);
        ensure!(started["work_scope"]["goal_id"]=="test-goal");
        let messages=work.apply(&json!({"action":"messages","job":job}))?;
        ensure!(messages[0]["text"]=="Look at the second fixture");
        work.apply(&json!({"action":"ack","job":job,"message_ids":[messages[0]["message_id"]]}))?;
        work.complete(&job,&json!({"status":"completed","result_text":"fixture checked","outcome":{"status":"ok","independently_verified":true}}))?;
        cell(&manager,&tools,root.path(),PARENT,"observe",r#"
done = task.wait(timeout_s=0)
assert done.metadata["terminal"] and done.metadata["reported_text"] == "fixture checked"
updates = children.wait(targets=[task], after_cursor=waiting["cursor"])
assert updates["reason"] == "update" and updates["updates"][0]["reported_text"] == "fixture checked"
assert not updates["updates"][0]["outcome"]["independently_verified"]
assert not children.wait(targets=[task], after_cursor=updates["cursor"])["updates"]
assert task.inspect()["messages"][0]["consumed_at"] is not None
next_task = done.restart()
assert next_task.generation == task.generation + 1
assert next_task.inspect()["messages"] == []
try:
    task.cancel()
except Exception as exc:
    assert "stale child handle" in str(exc), exc
else:
    raise AssertionError("obsolete handles cannot cancel a new generation")
assert task.refresh().generation == next_task.generation
assert next_task.cancel().metadata["status"] == "cancelled"
"#).await?;
        cell(&manager,&tools,root.path(),"other","other",r#"
assert children.list() == []
assert children.wait()["items"] == []
"#).await?;
        Ok::<(),anyhow::Error>(())
    }.await;
    manager.shutdown().await?;
    tools.shutdown()?;
    test
}

#[test]
fn child_failure_keeps_the_bound_outcome_and_parent_report() -> Result<()> {
    let work = Work::memory()?;
    let child = work.apply(&submission(PARENT, "failed-report"))?;
    let job = work.claim(&child)?;
    let assignment = work.apply(&json!({"action":"begin","job":job}))?;
    let run = "reporting-run";
    work.apply(&json!({"action":"bind_run","job":job,"run_id":run}))?;
    let saved = work.apply(&json!({
        "action":"report_outcome","child_chat_id":child["child_chat_id"],"run_id":run,
        "kernel_generation":4,"scope":assignment["work_scope"],"status":"blocked",
        "summary":"Needs input","evidence_refs":["fixture:receipt"]
    }))?;
    let text = "FAILED: missing fixture input Δ";
    let error = "The child reported that it could not complete the task.";
    let result = json!({"status":"failed","run_id":run,"error":error,"result_text":text,
        "outcome":{"status":"completed"}});
    let mut stale = result.clone();
    stale["run_id"] = "another".into();
    assert!(work.complete(&job, &stale).is_err());
    let settled = work.complete(&job, &result)?;
    assert_eq!(settled["status"], "failed");
    assert_eq!(settled["error"], error);
    assert_eq!(settled["progress"]["child_status"], "failed");
    assert!(!settled.to_string().contains(text));
    assert!(work.complete(&job, &result).is_err());
    let row = work.apply(&target(&child, "inspect"))?;
    assert_eq!(row["status"], "failed");
    assert_eq!(row["reported_text"], text);
    assert_eq!(row["outcome"], saved);
    assert_eq!(row["outcome"]["independently_verified"], false);
    let messages = row["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["direction"], "child_to_parent");
    assert_eq!(messages[0]["text"], row["result_text"]);
    let projected = row["result_text"].as_str().unwrap();
    assert!(projected.contains(text) && projected.contains("Self-reported"));
    Ok(())
}

#[test]
fn child_report_is_bound_to_a_live_lease_and_preserved_on_completion() -> Result<()> {
    let work = Work::memory()?;
    let child = work.apply(&submission(PARENT, "report"))?;
    let job = work.claim(&child)?;
    let assignment = work.apply(&json!({"action":"begin","job":job}))?;
    let run = "child-run";
    let bind = json!({"action":"bind_run","job":job,"run_id":run});
    let report = json!({"action":"report_outcome","child_chat_id":child["child_chat_id"],"run_id":run,
        "kernel_generation":4,"scope":assignment["work_scope"],"status":"blocked","summary":" stopped Δ ","evidence_refs":["fixture:receipt"]});
    assert!(work.apply(&report).is_err());
    assert_eq!(work.apply(&bind)?, work.apply(&bind)?);
    assert!(work
        .apply(&json!({"action":"bind_run","job":job,"run_id":"other"}))
        .is_err());
    for (path, value) in [
        ("/child_chat_id", json!(PARENT)),
        ("/run_id", json!("other")),
        ("/scope/goal_id", json!("changed")),
        ("/kernel_generation", json!(5)),
        ("/scope/workspace_id", json!("another")),
        ("/status", json!("done")),
        ("/summary", json!("  ")),
        ("/evidence_refs", json!([""])),
        ("/evidence_refs", json!(vec!["ref"; 33])),
        ("/evidence_refs", json!(vec!["😀".repeat(2000); 32])),
        ("/summary", json!("😀".repeat(4001))),
    ] {
        let mut invalid = report.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert!(work.apply(&invalid).is_err(), "{path}");
    }
    let saved = work.apply(&report)?;
    assert_eq!(saved["summary"], "stopped Δ");
    assert_eq!(saved["independently_verified"], false);
    assert_eq!(saved, work.apply(&report)?);
    let mut different = report.clone();
    different["status"] = "completed".into();
    assert!(work.apply(&different).is_err());
    assert!(work
        .complete(&job, &json!({"status":"completed","run_id":"another"}))
        .is_err());
    let completion = json!({"status":"completed","run_id":run,"result_text":"finished","outcome":{"status":"fabricated"}});
    work.complete(&job, &completion)?;
    assert_eq!(work.apply(&target(&child, "inspect"))?["outcome"], saved);
    assert!(work.apply(&report).is_err());
    let latest = work.apply(&target(&child, "restart"))?;
    let other = work.claim(&latest)?;
    work.apply(&json!({"action":"begin","job":other}))?;
    assert!(work
        .apply(&json!({"action":"bind_run","job":other,"run_id":run}))
        .is_err());
    work.apply(&json!({"action":"bind_run","job":other,"run_id":"next"}))?;
    assert!(work.apply(&report).is_err());
    let mut next = report.clone();
    next["run_id"] = "next".into();
    work.apply(&target(&latest, "cancel"))?;
    assert!(work.apply(&next).is_err());
    Ok(())
}

#[tokio::test]
async fn session_goals_and_child_reports_are_exposed_only_to_their_own_interpreters() -> Result<()>
{
    use variant1_runtime::goals;
    let app = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    if !app
        .join(if cfg!(windows) {
            "backend/.venv/Scripts/python.exe"
        } else {
            "backend/.venv/bin/python"
        })
        .is_file()
    {
        return Ok(());
    }
    let root = tempfile::tempdir()?;
    let work = Work::open(&root.path().join("work.sqlite3"))?;
    let mut registry = ToolRegistry::default();
    let children = work.clone();
    children::register(&mut registry, Arc::new(move |req| children.apply(req)))?;
    let goals = work.clone();
    let binding = Mutex::new(json!({"goal_id":"","objective_revision":0}));
    goals::register(
        &mut registry,
        Arc::new(move |request| {
            ensure!(
                request["chat_id"] == PARENT
                    && request["run_id"] == "interactive"
                    && request["generation"] == 1
            );
            ensure!(
                request["origin"]["nested_call_id"].is_string()
                    && request["origin"]["outer_tool_call_id"].is_string()
            );
            let mut active = binding.lock().unwrap();
            let mut req = request.clone();
            req["binding"] = active.clone();
            let result = goals.transaction(|db| goals::apply(db, &req))?;
            if req["action"] == "create_goal" {
                *active = json!({"goal_id":result["goal"]["goal_id"],"objective_revision":1});
            }
            Ok(result)
        }),
    )?;
    let manager = KernelManager::open(KernelConfig::source(&app, root.path(), "role-fixture")?)?;
    let tools = ToolRuntime::with_registry(root.path(), "role-fixture", &manager, registry)?;
    let task = work.apply(&submission(PARENT, "cell-child"))?;
    let job = work.claim(&task)?;
    let assignment = work.apply(&json!({"action":"begin","job":job}))?;
    let chat = task["child_chat_id"].as_str().unwrap();
    tools.worker_assignment("child", chat, assignment["scope"]["chat_id"].as_str())?;
    work.apply(&json!({"action":"bind_run","job":job,"run_id":"bound"}))?;
    let execute =
        async |id: &str, owner: &str, run: &str, role: &str, key: &str, code: &str| -> Result<()> {
            let mut ns = json!({});
            if role == "child" {
                ns["work_scope"] = assignment["work_scope"].clone();
                ns["work_scope"]["kernel_generation"] = 0.into();
                ns["work_scope"]["catalog_release_id"] = "".into();
            }
            let mut request = CellRequest {
                chat_id: owner.into(),
                run_id: run.into(),
                generation: manager.generation(owner)?,
                outer_tool_call_id: format!("outer-{id}"),
                execution_id: id.into(),
                code: code.into(),
                cwd: root.path().to_path_buf(),
                namespace: ns,
                timeout: Some(Duration::from_secs(10)),
            };
            let handler = if role.is_empty() {
                tools.prepare(&mut request, "build")?
            } else {
                tools.prepare_worker(&mut request, "build", role, key)?
            };
            let (_keep, rx) = watch::channel(false);
            let (progress, _events) = mpsc::channel(32);
            let result = tokio::time::timeout(
                Duration::from_secs(20),
                manager.execute(request, handler, rx, progress),
            )
            .await??;
            ensure!(result.status == "ok", "{}", result.to_dict());
            Ok(())
        };
    let trial = async {
        execute(
            "parent",
            PARENT,
            "interactive",
            "",
            "",
            r#"
assert not hasattr(session,'report_outcome')
state=session.status()
assert state['kernel']['generation']==state['kernel_generation']==1
assert state['kernel']['state']=='busy' and state['budget_limits']=={}
assert session.get_goal()=={'goal':None}
goal=session.create_goal(objective='check Δ',token_budget=20)['goal']
assert goal['objective']=='check Δ' and goal['token_budget']==20
assert session.get_goal()['remaining_tokens']==20
try:
    session.update_goal(status='active')
except Exception:
    pass
else:
    raise AssertionError('model changed its own authority')
assert session.update_goal(status='complete')['goal']['status']=='complete'
"#,
        )
        .await?;
        execute(
            "automation",
            "worker:automation:fixture",
            "auto",
            "automation",
            "fixture",
            r#"
assert not hasattr(session,'report_outcome') and not hasattr(session,'get_goal')
"#,
        )
        .await?;
        execute(
            "report",
            chat,
            "bound",
            "child",
            chat,
            r#"
assert not hasattr(session,'get_goal') and not hasattr(session,'create_goal')
assert 'children' not in globals()
outcome=session.report_outcome(status='completed',summary='child fixture',evidence_refs=['fixture'])
assert outcome['status']=='completed' and not outcome['independently_verified']
assert session.report_outcome('completed','child fixture',['fixture'])==outcome
"#,
        )
        .await?;
        execute(
            "stale",
            chat,
            "different",
            "child",
            chat,
            r#"
try:
    session.report_outcome(status='completed',summary='child fixture',evidence_refs=['fixture'])
except Exception:
    pass
else:
    raise AssertionError('unexpected report reuse')
"#,
        )
        .await?;
        work.complete(
            &job,
            &json!({"status":"completed","run_id":"bound","result_text":"ok"}),
        )?;
        let row = work.apply(&target(&task, "inspect"))?;
        assert_eq!(row["outcome"]["summary"], "child fixture");
        assert_eq!(row["outcome"]["independently_verified"], false);
        Ok::<_, anyhow::Error>(())
    }
    .await;
    manager.shutdown().await?;
    tools.shutdown()?;
    trial
}

#[tokio::test]
async fn child_context_keeps_prior_grants_and_unmounted_assignments_restricted() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let open = |enable_context: bool| -> Result<(KernelManager, ToolRuntime)> {
        let manager = KernelManager::open(KernelConfig::packaged(
            &std::env::current_exe()?,
            root,
            "context-fixture",
        )?)?;
        let mut registry = ToolRegistry::default();
        children::register(&mut registry, Arc::new(|_| bail!("unexpected child call")))?;
        if enable_context {
            SessionContext::open(
                &root.join("data"),
                &manager,
                Arc::new(|_| bail!("unexpected context call")),
            )?
            .register(&mut registry)?;
        }
        let tools = ToolRuntime::with_registry(root, "context-fixture", &manager, registry)?;
        Ok((manager, tools))
    };
    let mounted = "childchat_mounted";
    let pending = "childchat_assigned";
    let fresh = "childchat_new";
    let prior = {
        let (manager, tools) = open(false)?;
        let release =
            tools.worker_assignment("child", mounted, Some(PARENT))?["catalog_release_id"].clone();
        tools.select_worker(mounted, "build", "child", mounted)?;
        tools.worker_assignment("child", pending, Some(PARENT))?;
        manager.shutdown().await?;
        tools.shutdown()?;
        release
    };
    for _ in 0..2 {
        let (manager, tools) = open(true)?;
        for chat in [mounted, pending, fresh, "worker:automation:fixture"] {
            let (source, key, parent) = if chat.starts_with("worker:") {
                ("automation", "fixture", None)
            } else {
                ("child", chat, Some(PARENT))
            };
            let owner = tools.worker_assignment(source, key, parent)?;
            if chat == mounted || chat == pending {
                assert_eq!(owner["catalog_release_id"], prior);
            }
            if chat == fresh {
                assert_ne!(owner["catalog_release_id"], prior);
            }
            assert_eq!(tools.worker_status(source, key)?, Some(owner));
            let mut request = CellRequest {
                chat_id: chat.into(),
                run_id: "run".into(),
                generation: manager.generation(chat)?,
                outer_tool_call_id: "outer".into(),
                execution_id: "cell".into(),
                cwd: root.to_path_buf(),
                namespace: json!({}),
                code: "raise AssertionError('not executed')".into(),
                timeout: None,
            };
            let handler = tools.prepare_worker(&mut request, "", source, key)?;
            let methods = request.namespace["python_apis"]["session"]["methods"]
                .as_array()
                .unwrap();
            assert_eq!(
                methods.iter().any(|m| m["operation"] == "report_outcome"),
                source == "child"
            );
            let context = methods.iter().find(|m| m["operation"] == "context");
            assert_eq!(context.is_some(), chat == fresh);
            if let Some(context) = context {
                assert!(context["params"].get("child_id").is_none());
                continue;
            }
            let mut forged = methods[0].clone();
            forged["op"] = "invoke".into();
            forged["request_id"] = "nested".into();
            forged["execution_id"] = "cell".into();
            forged["outer_tool_call_id"] = "outer".into();
            forged["generation"] = request.generation.into();
            forged["args"] = json!({"operation":"context"});
            let denied = handler.invoke(forged, Cancellation::default()).await?;
            assert_eq!(denied["error"]["code"], "stale_category_mount", "{denied}");
        }
        manager.shutdown().await?;
        tools.shutdown()?;
    }
    let manager = KernelManager::open(KernelConfig::packaged(
        &std::env::current_exe()?,
        root,
        "context-fixture",
    )?)?;
    let tools = ToolRuntime::open(root, "context-fixture", &manager)?;
    assert!(tools
        .worker_assignment("child", fresh, Some(PARENT))
        .is_err());
    manager.shutdown().await?;
    tools.shutdown()
}

#[tokio::test]
async fn child_context_only_reopens_and_reads_its_own_committed_cells() -> Result<()> {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    if !app
        .join(if cfg!(windows) {
            "backend/.venv/Scripts/python.exe"
        } else {
            "backend/.venv/bin/python"
        })
        .is_file()
    {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let manager = KernelManager::open(KernelConfig::source(&app, root, "context-fixture")?)?;
    let mut registry = ToolRegistry::default();
    let work = Work::memory()?;
    let active = work.clone();
    children::register(&mut registry, Arc::new(move |req| active.apply(req)))?;
    let active = work.clone();
    let snapshot = Arc::new(move |req: &Value| -> Result<Value> {
        let chat = &req["chat_id"];
        if chat == PARENT {
            ensure!(req["surface"] == "kernel" && req["child_id"] == "");
        } else {
            ensure!(active.transaction(|db| children::authorize_context(db, req))? == PARENT);
        }
        Ok(
            json!({"chat_id":chat,"source_chat_id":chat,"child_id":"","cursor":null,
            "items":[],"has_more":false,"next_cursor":0}),
        )
    });
    SessionContext::open(&root.join("data"), &manager, snapshot)?.register(&mut registry)?;
    let tools = ToolRuntime::with_registry(root, "context-fixture", &manager, registry)?;
    let begin = |run: &str| -> Result<Value> {
        let child = work.apply(&submission(PARENT, run))?;
        let job = work.claim(&child)?;
        let assignment = work.apply(&json!({"action":"begin","job":job}))?;
        let chat = child["child_chat_id"].as_str().unwrap();
        tools.worker_assignment("child", chat, Some(PARENT))?;
        work.apply(&json!({"action":"bind_run","job":job,"run_id":run}))?;
        Ok(assignment)
    };
    let owner = begin("owner")?;
    let sibling = begin("sibling")?;
    let execute = async |assignment: &Value, run: &str, id: &str, code: &str| -> Result<String> {
        let chat = assignment["child_chat_id"].as_str().unwrap_or(PARENT);
        let mut ns = json!({});
        if chat != PARENT {
            ns["work_scope"] = assignment["work_scope"].clone();
            ns["work_scope"]["kernel_generation"] = 0.into();
            ns["work_scope"]["catalog_release_id"] = "".into();
        }
        let mut request = CellRequest {
            chat_id: chat.into(),
            run_id: run.into(),
            generation: manager.generation(chat)?,
            outer_tool_call_id: format!("outer-{id}"),
            execution_id: id.into(),
            cwd: root.to_path_buf(),
            namespace: ns,
            code: code.into(),
            timeout: Some(Duration::from_secs(10)),
        };
        let handler = if chat == PARENT {
            tools.prepare(&mut request, "build")?
        } else {
            tools.prepare_worker(&mut request, "build", "child", chat)?
        };
        let (_keep, cancel) = watch::channel(false);
        let (tx, _events) = mpsc::channel(32);
        let result = manager.execute(request, handler, cancel, tx).await?;
        ensure!(result.status == "ok", "{}", result.to_dict());
        Ok(result.text.trim().to_owned())
    };
    let trial = async {
        let parent_view = execute(&Value::Null,"parent","p","parent_marker = 1\nprint(session.context().status()['view_id'])").await?;
        let sibling_view = execute(&sibling,"sibling","s","sibling_marker = 1\nprint(session.context().status()['view_id'])").await?;
        execute(&owner,"owner","first","own_marker = 'retained λ'\nprint(own_marker)").await?;
        let code = format!(r#"
v = session.context()
frozen = v.status()
assert frozen['counts'] == dict(cell=1), frozen
assert frozen['watermarks']['canonical_available'] is False
assert v.read()['items'][0]['source_id'] == 'cell:first'
assert v.search(query='own_marker')['items'][0]['source_id'] == 'cell:first'
assert 'retained λ' in v.expand(source_id='cell:first', part='text')['text']
for marker in ('parent_marker', 'sibling_marker', 'current_marker'):
    assert not v.search(query=marker)['items']
def refused(call):
    try:
        call()
    except Exception:
        return
    raise AssertionError('foreign or stale view accepted')
for other in ('{parent_view}', '{sibling_view}'):
    refused(lambda: session.context(view_id=other))
refused(lambda: session.context(child_id='parent'))
refused(lambda: v.expand(source_id='cell:s'))
refused(lambda: v.expand(source_id='cell:p'))
"#);
        execute(&owner,"owner","current",&code).await?;
        execute(&owner,"owner","next",r#"
assert session.context(view_id=frozen['view_id']).status() == frozen
assert v.refresh().status()['counts']['cell'] == 2
assert v.status() == frozen
"#).await?;
        execute(&owner,"stale","wrong-run","refused(lambda: v.status())\nrefused(session.context)").await?;
        work.apply(&json!({"action":"cancel","parent_chat_id":PARENT,"child_id":owner["child_id"],"generation":owner["generation"]}))?;
        execute(&owner,"owner","cancelled","refused(lambda: v.refresh())\nrefused(lambda: v.read())\nrefused(session.context)").await?;
        Ok::<_,anyhow::Error>(())
    }.await;
    manager.shutdown().await?;
    tools.shutdown()?;
    trial
}

#[test]
fn parent_retirement_fences_runs_and_resumes_after_owned_jobs_settle() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let first = Work::open(&path)?;
    let child = first.apply(&submission(PARENT, "running"))?;
    let queued = first.apply(&submission(PARENT, "queued"))?;
    let other = first.apply(&submission("independent", "queued"))?;
    let job = first.claim(&child)?;
    let assign = first.apply(&json!({"action":"begin","job":job}))?;
    first.apply(&json!({"action":"bind_run","job":job,"run_id":"live"}))?;
    let mut send = target(&child, "send");
    send["text"] = "private body".into();
    first.apply(&send)?;
    let retire = json!({"action":"delete_chat","parent_chat_id":PARENT});
    let pending = first.apply(&retire)?;
    assert_eq!(pending["pending"], true);
    assert_eq!(pending["children"].as_array().unwrap().len(), 2);
    assert_eq!(first.apply(&retire)?, pending);
    first.transaction(|db| {
        assert_eq!(
            self::job(db, queued["work_job_id"].as_str().unwrap())?["status"],
            "cancelled"
        );
        assert_eq!(
            self::job(db, other["work_job_id"].as_str().unwrap())?["cancel_requested"],
            false
        );
        assert_eq!(
            self::job(db, child["work_job_id"].as_str().unwrap())?["cancel_requested"],
            true
        );
        Ok(())
    })?;
    for invalid in [
        send,
        target(&child, "refresh"),
        target(&queued, "restart"),
        target(&child, "inspect"),
        submission(PARENT, "denied"),
        json!({"action":"tree","parent_chat_id":PARENT}),
        json!({"action":"report_outcome","child_chat_id":child["child_chat_id"],"run_id":"live","scope":assign["work_scope"],
        "kernel_generation":4,"status":"completed","summary":"too late"}),
    ] {
        assert!(first.apply(&invalid).is_err(), "{invalid}");
    }
    assert!(first
        .complete(&job, &json!({"status":"completed","run_id":"live"}))
        .is_err());
    drop(first);
    let resumed = Work::open(&path)?;
    assert_eq!(resumed.apply(&retire)?, pending);
    resumed.update_status(&job, "unknown_effect")?;
    let done = resumed.apply(&retire)?;
    assert_eq!(done["pending"], false);
    assert_eq!(done["children"], pending["children"]);
    assert_eq!(done, resumed.apply(&retire)?);
    assert_eq!(
        resumed.apply(&target(&other, "inspect"))?["status"],
        "queued"
    );
    assert_eq!(resumed.apply(&json!({"action":"capacity"}))?["admitted"], 1);
    resumed.transaction(|db| {
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM runtime_child WHERE parent_chat_id=? AND assignment<>'{}'",
                [PARENT],
                |r| r.get::<_, u32>(0)
            )?,
            0
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM runtime_child_message", [], |r| r
                .get::<_, u32>(0))?,
            0
        );
        assert_eq!(
            self::job(db, child["work_job_id"].as_str().unwrap())?["status"],
            "unknown_effect"
        );
        Ok(())
    })?;
    assert!(Work::open(&path)?
        .apply(&submission(PARENT, "after-reopen"))
        .is_err());
    Ok(())
}

#[test]
fn deletion_rolls_back_wrong_job_receipts_and_remembers_even_an_empty_parent() -> Result<()> {
    let work = Work::memory()?;
    let child = work.apply(&submission(PARENT, "sole"))?;
    let retire = json!({"action":"delete_chat","parent_chat_id":PARENT});
    let failure = work.transaction(|db| {
        children::apply(db, &retire, &|_| bail!("unexpected enqueue"), &|request| {
            assert_eq!(request["child_id"], child["child_id"]);
            assert_eq!(request["generation"], 1);
            let mut receipt = cancel(db, request)?;
            receipt["owner"]["id"] = "another".into();
            Ok(receipt)
        })
    });
    assert!(failure.is_err());
    assert_eq!(work.apply(&target(&child, "inspect"))?["status"], "queued");
    let done = work.apply(&retire)?;
    assert_eq!(done["pending"], false);
    assert_eq!(done, work.apply(&retire)?);
    assert_eq!(
        work.apply(&json!({"action":"delete_chat","parent_chat_id":"unused"}))?,
        json!({"children":[],"pending":false})
    );
    assert!(work.apply(&submission("unused", "post-delete")).is_err());
    Ok(())
}
