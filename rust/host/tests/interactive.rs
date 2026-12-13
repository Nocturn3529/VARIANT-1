use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::{Arc, Barrier};
use tempfile::tempdir;
use variant1_host::sessions::interactive::{Ledger, Pause};

const SID: &str = "chat:branch_one";
const OTHER: &str = "chat:branch_two";

fn msg(ticket: &str) -> Value {
    json!({"type":"chat","ticket_id":ticket,"client_id":"client","request_id":"submit","text":"hello 世界"})
}

fn active() -> Value {
    json!({"active_run_id":"r","active_admission_id":"a","ticket_id":"t","busy":true})
}

fn running(ledger: &Ledger) -> Result<()> {
    assert_eq!(ledger.admit(SID, &msg("t"), "r", "a")?, None);
    ledger.committed(SID, "t", "r", "a")?;
    Ok(())
}

fn receipt(run: &str) -> Value {
    json!({"run_id":run,"status":"ok","settled":true,"settled_at":5.25})
}

fn observe(ticket: &str) -> Value {
    json!({"type":"chat:execution:get","ticket_id":ticket,"request_id":"read","run_id":"r","admission_id":"a",
        "call_ids":["c","c","missing"]})
}

#[test]
fn lookup_never_creates_runtime_and_late_or_spoofed_submissions_never_admit() -> Result<()> {
    let dir = tempdir()?;
    let ledger = Ledger::open(dir.path())?;
    ledger.startup()?;
    assert!(ledger.lookup(SID, &msg("t"), &Value::Null)?.is_none());
    assert_eq!(
        ledger.execution(SID, &observe("t"), &Value::Null)?["submission"]["status"],
        "unknown"
    );
    assert_eq!(
        ledger.snapshot(SID)?,
        json!({"type":"chat:queue_snapshot","schema":"variant1.input-queue.v1",
        "session_id":SID,"revision":0,"items":[]})
    );
    for key in ["run_id", "admission_id"] {
        let mut message = msg("stale");
        message[key] = "gone".into();
        assert_eq!(
            ledger.admit(SID, &message, "r", "a")?,
            Some(json!({"type":"chat:queue_rejected","session_id":SID,
            "client_id":"client","request_id":"submit","ticket_id":"stale","accepted":false,"error":"stale_run"}))
        );
    }
    for (key, val) in [
        ("source", "peer:chat:other"),
        ("source", "goal:submit"),
        ("client_id", "peer-message:other"),
    ] {
        let mut message = msg("forged");
        message[key] = val.into();
        assert_eq!(
            ledger.admit(SID, &message, "r", "a")?.unwrap()["error"],
            "invalid_submission_source"
        );
    }
    let db = Connection::open(dir.path().join("data/astb/astb.sqlite3"))?;
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM astb_chat_runtime", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn one_winner_for_duplicate_admission_and_one_immutable_settlement() -> Result<()> {
    let dir = tempdir()?;
    let ledger = Ledger::open(dir.path())?;
    let start = Arc::new(Barrier::new(8));
    let entrants = (0..8)
        .map(|_| {
            let start = start.clone();
            let copy = ledger.clone();
            std::thread::spawn(move || {
                start.wait();
                copy.admit(SID, &msg("t"), "r", "a").unwrap()
            })
        })
        .collect::<Vec<_>>();
    let attempts = entrants
        .into_iter()
        .map(|t| t.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(attempts.iter().filter(|v| v.is_none()).count(), 1);
    for response in attempts.iter().flatten() {
        assert_eq!(response["type"], "chat:execution");
    }
    assert_eq!(
        ledger.lookup(SID, &msg("t"), &active())?.unwrap()["submission"]["status"],
        "admitted"
    );
    assert!(ledger.admit(SID, &msg("another"), "r2", "a2").is_err());
    assert!(ledger.committed(SID, "t", "wrong", "a").is_err());
    assert!(ledger.committed(OTHER, "t", "r", "a").is_err());
    assert!(ledger
        .settle(SID, "r", "a", &receipt("r"), "premature")
        .is_err());
    assert!(ledger
        .reserve_call(SID, "r", "a", "c", "ipython", &json!({}))
        .is_err());
    ledger.committed(SID, "t", "r", "a")?;
    assert!(ledger.committed(SID, "t", "r", "a").is_err());
    assert!(ledger.reject(SID, "t", "r", "a", "launch_failed").is_err());
    let answer = "⚙".repeat(16_001);
    let saved = ledger.settle(SID, "r", "a", &receipt("r"), &answer)?;
    assert_eq!(saved["reply_truncated"], true);
    assert_eq!(
        saved["final_reply"].as_str().unwrap().chars().count(),
        16_000
    );
    assert_eq!(ledger.settle(SID, "r", "a", &receipt("r"), &answer)?, saved);
    assert!(ledger
        .settle(SID, "r", "a", &receipt("r"), "other")
        .is_err());
    assert!(ledger
        .settle(SID, "foreign", "a", &receipt("r"), "other")
        .is_err());
    let mut changed = msg("t");
    changed["request_id"] = "new correlation".into();
    changed["client_id"] = "new client".into();
    let replay = ledger.admit(SID, &changed, "r2", "a2")?.unwrap();
    assert_eq!(replay["request_id"], "new correlation");
    assert_eq!(replay["submission"]["status"], "settled");
    assert_eq!(replay["submission"]["settlement"], saved);
    assert_eq!(
        ledger.lookup(OTHER, &msg("t"), &Value::Null)?.unwrap()["error"],
        "submission_ticket_conflict"
    );
    assert_eq!(
        ledger.execution(OTHER, &observe("t"), &Value::Null)?["submission"],
        json!({"ticket_id":"t","status":"unknown"})
    );
    for field in [
        "text",
        "attachments",
        "references",
        "image",
        "delivery",
        "source",
        "resume",
    ] {
        let mut changed = msg("t");
        changed[field] = json!(true);
        assert_eq!(
            ledger.admit(SID, &changed, "r3", "a3")?.unwrap()["error"],
            "submission_ticket_conflict"
        );
    }
    assert_eq!(ledger.snapshot(SID)?["revision"], 0);
    Ok(())
}

#[test]
fn origin_must_be_unique_and_drained_before_certifying_absence() -> Result<()> {
    let dir = tempdir()?;
    let ledger = Ledger::open(dir.path())?;
    let first = ledger.open_origin()?;
    let token = format!("{first}.12345678-abCD-4567-8901-23456789abcd");
    let status = |connection: &str, key: &str| -> Result<Value> {
        Ok(
            ledger.execution(SID, &observe(key), &json!({"connection_id":connection}))?
                ["submission"]["status"]
                .clone(),
        )
    };
    assert_eq!(status(&first, &token)?, "absent");
    assert_eq!(status(&first, &format!("{token}a"))?, "unknown");
    assert_eq!(
        status(&first, &format!("{}.unrecognized", first))?,
        "unknown"
    );
    let second = ledger.open_origin()?;
    assert_eq!(status(&first, &token)?, "unknown");
    ledger.retire_origin(&first)?;
    assert_eq!(status(&first, &token)?, "unknown");
    assert_eq!(status(&second, &token)?, "absent");
    ledger.admit(OTHER, &msg(&token), "r", "a")?;
    assert_eq!(status(&second, &token)?, "unknown");
    let fresh = Ledger::open(dir.path())?;
    let connection = fresh.open_origin()?;
    assert_eq!(
        fresh.execution(
            SID,
            &observe(&format!("{first}.12345678-abcd-4567-8901-23456789abcd")),
            &json!({"connection_id":connection})
        )?["submission"]["status"],
        "unknown"
    );
    Ok(())
}

#[test]
fn queue_revision_fences_and_cross_chat_isolation() -> Result<()> {
    let dir = tempdir()?;
    let ledger = Ledger::open(dir.path())?;
    running(&ledger)?;
    let queue = |ticket: &str, kind: &str| -> Result<Value> {
        let mut payload = msg(ticket);
        payload["delivery"] = kind.into();
        payload["run_id"] = "r".into();
        payload["admission_id"] = "a".into();
        ledger.enqueue(SID, &payload, "attachment", &active())
    };
    let first = queue("q", "follow_up")?;
    assert_eq!(first["queue"]["revision"], 1);
    assert_eq!(first["delivery"], "follow_up");
    assert_eq!(first["queue_size"], 1);
    assert_eq!(queue("q", "follow_up")?["submission"]["status"], "queued");
    let second = queue("s", "steer")?;
    assert_eq!(second["queue"]["revision"], 2);
    assert_eq!(second["queue"]["items"][1]["ticket_id"], "s");
    assert_eq!(
        ledger.remove(SID, "q", 1).unwrap_err().to_string(),
        "stale_queue_revision"
    );
    assert!(ledger.remove(OTHER, "q", 2).is_err());
    assert!(ledger.claim(SID, "steer", "r", "wrong").is_err());
    let claimed = ledger.claim(SID, "steer", "r", "a")?.unwrap();
    assert_eq!(claimed["id"], "s");
    assert!(ledger.claim(SID, "steer", "r", "a")?.is_none());
    assert!(ledger
        .settle(SID, "r", "a", &receipt("r"), "premature")
        .is_err());
    ledger.committed(SID, "s", "r", "a")?;
    assert!(ledger.committed(SID, "s", "r", "a").is_err());
    ledger.settle(SID, "r", "a", &receipt("r"), "reply")?;
    let observed = ledger.execution(SID, &observe("s"), &Value::Null)?;
    assert_eq!(observed["submission"]["status"], "settled");
    assert_eq!(observed["submission"]["settlement"], observed["settlement"]);
    assert_eq!(observed["queue"]["items"][0]["state"], "parked");
    assert_eq!(queue("late", "steer")?["error"], "stale_run");
    let revision = observed["queue"]["revision"].as_u64().unwrap();
    assert!(ledger
        .continue_ticket(SID, "q", revision - 1, "next", "nextadm")
        .is_err());
    let resumed = ledger.continue_ticket(SID, "q", revision, "next", "nextadm")?;
    assert_eq!(resumed["text"], "hello 世界");
    assert!(ledger
        .continue_ticket(SID, "q", revision, "even", "later")
        .is_err());
    ledger.committed(SID, "q", "next", "nextadm")?;
    ledger.settle(SID, "next", "nextadm", &receipt("next"), "done")?;
    let view = ledger.execution(SID, &observe("q"), &Value::Null)?;
    assert_eq!(view["submission"]["run_id"], "next");
    assert_eq!(view["settlement"]["final_reply"], "reply");
    assert_eq!(view["submission"]["settlement"]["final_reply"], "done");
    assert_eq!(view["queue"]["items"], json!([]));
    Ok(())
}

#[test]
fn dropped_dispatch_is_retained_once_and_undelivered_input_is_parked_at_restart() -> Result<()> {
    let dir = tempdir()?;
    let args = json!({"category":"build","code":"print('private fragment')"});
    let permit = {
        let ledger = Ledger::open(dir.path())?;
        running(&ledger)?;
        let mut payload = msg("keep");
        payload["delivery"] = "follow_up".into();
        ledger.enqueue(SID, &payload, "origin", &active())?;
        ledger.enqueue(SID, &msg("uncertain"), "origin", &active())?;
        ledger.claim(SID, "steer", "r", "a")?.unwrap();
        let first = ledger.reserve_call(SID, "r", "a", "c", "ipython", &args)?;
        assert!(ledger
            .reserve_call(SID, "r", "a", "c", "ipython", &args)
            .is_err());
        assert!(ledger
            .reserve_call(SID, "r", "a", "c", "ipython", &json!({}))
            .is_err());
        first
    };
    let ledger = Ledger::open(dir.path())?;
    ledger.startup()?;
    let response = ledger.execution(SID, &observe("t"), &Value::Null)?;
    assert_eq!(response["calls"].as_array().unwrap().len(), 1);
    assert_eq!(response["calls"][0]["state"], "unknown_effect");
    assert_eq!(response["calls"][0]["status"], "needs_reconciliation");
    assert_eq!(response["submission"]["status"], "unknown");
    assert_eq!(response["queue"]["items"][0]["ticket_id"], "keep");
    assert_eq!(response["queue"]["items"][0]["state"], "parked");
    assert!(!response.to_string().contains("private fragment"));
    assert_eq!(
        ledger.execution(SID, &observe("uncertain"), &Value::Null)?["submission"]["status"],
        "unknown"
    );
    assert!(ledger.finish_call(permit, "succeeded", "ok", 50).is_err());
    assert!(ledger.claim(SID, "follow_up", "r", "a").is_err());
    assert!(ledger
        .settle(SID, "r", "a", &receipt("r"), "stale")
        .is_err());
    assert_eq!(
        ledger.admit(SID, &msg("t"), "r2", "a2")?.unwrap()["submission"]["status"],
        "unknown"
    );
    ledger.startup()?;
    assert_eq!(
        response,
        ledger.execution(SID, &observe("t"), &Value::Null)?
    );
    let revision = response["queue"]["revision"].as_u64().unwrap();
    assert!(ledger
        .continue_ticket(SID, "uncertain", revision, "r2", "a2")
        .is_err());
    assert_eq!(ledger.remove(SID, "keep", revision)?["items"], json!([]));
    assert_eq!(
        ledger.execution(SID, &observe("keep"), &Value::Null)?["submission"]["reason"],
        "removed_by_user"
    );
    ledger.admit(SID, &msg("distinct"), "r2", "a2")?;
    ledger.committed(SID, "distinct", "r2", "a2")?;
    ledger.interrupt(SID, "r2", "a2")?;
    assert_eq!(ledger.snapshot(SID)?["items"], json!([]));
    assert_eq!(
        ledger.execution(SID, &observe("t"), &Value::Null)?["calls"],
        response["calls"]
    );
    Ok(())
}

#[test]
fn tool_guard_and_cancellation_are_bound_to_owner_and_terminal_receipts_are_redacted() -> Result<()>
{
    let dir = tempdir()?;
    let ledger = Ledger::open(dir.path())?;
    running(&ledger)?;
    let stamp = json!({"category":"operate","code":"synthetic"});
    let permit = ledger.reserve_call(SID, "r", "a", "c", "ipython", &stamp)?;
    assert!(ledger
        .reserve_call(OTHER, "r", "a", "c", "ipython", &stamp)
        .is_err());
    assert!(ledger
        .reserve_call(SID, "r", "wrong", "c", "ipython", &stamp)
        .is_err());
    ledger.finish_call(permit, "succeeded", "ok", 27)?;
    assert!(ledger
        .reserve_call(SID, "r", "a", "c", "ipython", &stamp)
        .is_err());
    assert!(ledger
        .settle(
            SID,
            "r",
            "a",
            &json!({"run_id":"r","settled":true,"chat_id":OTHER}),
            "reply"
        )
        .is_err());
    assert!(ledger
        .settle(
            SID,
            "r",
            "a",
            &json!({"run_id":"r","settled":true,"data":"f".repeat(256*1024)}),
            "reply"
        )
        .is_err());
    let view = ledger.settle(SID, "r", "a", &receipt("r"), "password=fake_private_value")?;
    assert_eq!(view["final_reply"], "[credential redacted]");
    let observed = ledger.execution(SID, &observe("t"), &Value::Null)?;
    assert_eq!(observed["calls"][0]["duration_ms"], 27);
    assert_eq!(observed["calls"][0]["state"], "succeeded");
    assert_eq!(observed["calls"][0]["status"], "ok");
    assert_eq!(
        ledger.execution(OTHER, &observe("t"), &Value::Null)?["calls"],
        json!([])
    );
    let mut wrong = observe("absent");
    wrong["admission_id"] = "other".into();
    assert_eq!(
        ledger.execution(SID, &wrong, &Value::Null)?["settlement"],
        Value::Null
    );
    ledger.admit(SID, &msg("cancelled"), "later", "other")?;
    ledger.reject(SID, "cancelled", "later", "other", "cancelled_before_start")?;
    let cancelled = ledger.execution(SID, &observe("cancelled"), &Value::Null)?;
    assert_eq!(cancelled["submission"]["status"], "rejected");
    assert_eq!(cancelled["submission"]["reason"], "cancelled_before_start");
    Ok(())
}

#[tokio::test]
async fn pause_is_idempotent_at_canonical_boundaries_and_a_resume_cannot_be_lost() {
    use tokio::time::{timeout, Duration};
    let pause = Pause::default();
    let request = json!({"type":"chat:pause","request_id":"p","admission_id":"a","run_id":"r"});
    assert_eq!(
        pause.request(SID, "another", "a", &request, false)["error"],
        "stale_run"
    );
    assert_eq!(
        pause.request(SID, "r", "a", &request, true)["error"],
        "active_turn_finalizing"
    );
    let result = pause.request(SID, "r", "a", &request, false);
    assert_eq!(result["state"], "pausing");
    assert_eq!(result["request_id"], "p");
    assert_eq!(result["pause_revision"], 1);
    assert_eq!(pause.request(SID, "r", "a", &request, false), result);
    let boundary = pause.boundary(SID, "r", "a").unwrap();
    assert_eq!(boundary["state"], "paused");
    assert_eq!(boundary["pause_revision"], 2);
    assert!(pause.boundary(SID, "r", "a").is_none());
    assert!(timeout(Duration::from_millis(5), pause.wait())
        .await
        .is_err());
    let release = json!({"type":"chat:resume","admission_id":"a","run_id":"r"});
    let response = pause.clone().request(SID, "r", "a", &release, false);
    assert_eq!(response["state"], "running");
    assert_eq!(response["pause_revision"], 3);
    timeout(Duration::from_secs(1), pause.wait()).await.unwrap();
    assert_eq!(pause.snapshot(SID, "", "")["state"], "idle");
}

#[test]
fn a_permit_cannot_cross_profiles_or_hide_an_unconfirmed_effect() -> Result<()> {
    let a = tempdir()?;
    let b = tempdir()?;
    let owner = Ledger::open(a.path())?;
    let other = Ledger::open(b.path())?;
    running(&owner)?;
    running(&other)?;
    let permit = owner.reserve_call(SID, "r", "a", "c", "ipython", &json!({}))?;
    let second = other.reserve_call(SID, "r", "a", "c", "ipython", &json!({}))?;
    assert!(other.finish_call(permit, "succeeded", "ok", 3).is_err());
    assert_eq!(
        owner
            .settle(SID, "r", "a", &receipt("r"), "unsafe")
            .unwrap_err()
            .to_string(),
        "unconfirmed_tool_effect"
    );
    other.finish_call(second, "unknown_effect", "unknown_effect", 3)?;
    assert!(other
        .settle(SID, "r", "a", &receipt("r"), "unsafe")
        .is_err());
    owner.interrupt(SID, "r", "a")?;
    let receipt =
        json!({"status":"error","terminal_reason":"unknown_effect","settled":true,"run_id":"r"});
    let reply = other.settle(SID, "r", "a", &receipt, "  verify  \n")?;
    assert_eq!(reply["final_reply"], "  verify  \n");
    assert_eq!(reply["receipt"]["terminal_reason"], "unknown_effect");
    Ok(())
}

#[test]
fn execution_aliases_are_single_scope_single_effect_and_survive_process_loss() -> Result<()> {
    let dir = tempdir()?;
    let ledger = Ledger::open(dir.path())?;
    running(&ledger)?;
    let call =
        |id: &str, cell: &str| ledger.reserve_cell(SID, "r", "a", id, "ipython", &json!({}), cell);
    let done = call("provider", "cell")?;
    for (id, cell) in [
        ("provider", "new"),
        ("new", "provider"),
        ("cell", "new"),
        ("new", "cell"),
        ("same", "same"),
        ("id", ""),
    ] {
        assert!(call(id, cell).is_err(), "{id}/{cell}");
    }
    assert!(ledger
        .reserve_call(SID, "r", "a", "cell", "ipython", &json!({}))
        .is_err());
    let pending = call("lost", "interrupted")?;
    let mut query = observe("t");
    query["call_ids"] = json!(["cell", "provider", "interrupted", "lost", "cell"]);
    let started = ledger.execution(SID, &query, &active())?;
    assert_eq!(started["calls"].as_array().unwrap().len(), 4);
    for receipt in started["calls"].as_array().unwrap() {
        assert_eq!(receipt["state"], "dispatched");
    }
    ledger.finish_call(done, "succeeded", "ok", 23)?;
    assert!(call("different", "cell").is_err());
    assert_eq!(
        ledger.execution(OTHER, &query, &active())?["calls"],
        json!([])
    );
    let mut foreign = query.clone();
    foreign["run_id"] = "wrong".into();
    assert_eq!(
        ledger.execution(SID, &foreign, &active())?["calls"],
        json!([])
    );
    drop(pending);
    drop(ledger);
    let reopened = Ledger::open(dir.path())?;
    reopened.startup()?;
    let observed = reopened.execution(SID, &query, &Value::Null)?;
    let calls = observed["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 4);
    for key in ["provider", "cell", "lost", "interrupted"] {
        let row = calls.iter().find(|item| item["call_id"] == key).unwrap();
        if matches!(key, "provider" | "cell") {
            assert_eq!(row["state"], "succeeded");
            assert_eq!(row["duration_ms"], 23);
        } else {
            assert_eq!(row["state"], "unknown_effect");
            assert_eq!(row["status"], "needs_reconciliation");
        }
    }
    let db = Connection::open(dir.path().join("data/astb/astb.sqlite3"))?;
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM astb_outer_tool_call", [], |r| r
            .get::<_, u64>(0))?,
        2
    );
    Ok(())
}

#[test]
fn a_second_handle_cannot_start_a_concurrent_turn_or_resurrect_a_deleted_runtime() -> Result<()> {
    let dir = tempdir()?;
    let first = Ledger::open(dir.path())?;
    running(&first)?;
    let second = Ledger::open(dir.path())?;
    assert!(second.admit(SID, &msg("another"), "new", "adm").is_err());
    assert!(second
        .reserve_call(SID, "r", "a", "foreign", "ipython", &json!({}))
        .is_err());
    first.settle(SID, "r", "a", &receipt("r"), "accepted")?;
    let db = Connection::open(dir.path().join("data/astb/astb.sqlite3"))?;
    db.execute("UPDATE astb_chat_runtime SET lifecycle_state='deleted',deletion_saga_state='complete',tombstoned_at=10 WHERE chat_id=?",[SID])?;
    assert!(second.admit(SID, &msg("another"), "new", "adm").is_err());
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM astb_input_ticket", [], |r| r
            .get::<_, u64>(0))?,
        1
    );
    assert_eq!(
        db.query_row("SELECT lifecycle_state FROM astb_chat_runtime", [], |r| {
            r.get::<_, String>(0)
        })?,
        "deleted"
    );
    Ok(())
}
