use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::{tempdir, TempDir};
use variant1_host::sessions::{interactive::Ledger, SessionStore};

fn profile() -> Result<TempDir> {
    for key in [
        "VARIANT1_CONVERSATION_DB",
        "VARIANT1_AGENT_SNAPSHOT_DB",
        "VARIANT1_AGENT_SNAPSHOT_DIR",
    ] {
        assert!(
            std::env::var_os(key).is_none(),
            "unset {key} before running"
        );
    }
    Ok(tempdir()?)
}

fn capture(sid: &str) -> Value {
    json!({"action":"capture","chat_id":sid,"child_id":"","run_id":"run","generation":9,
        "origin":"test","scope":{},"head":null,"after":0,"limit":1,"view_id":"view"})
}

#[test]
fn capture_pins_a_committed_prefix_and_source_ignores_later_appends() -> Result<()> {
    let dir = profile()?;
    let store = SessionStore::open(dir.path())?;
    let first = store.create("Session", "one")?;
    let sid = &first.session_id;
    let mut req = capture(sid);
    let empty = store.capture_context(sid, &req)?;
    assert_eq!(empty["items"], json!([]));
    assert_eq!(empty["cursor"], store.canonical_context(&first)?["cursor"]);
    let head=store.append(&first,&[
        json!({"role":"user","text":"line\n一","ticket_id":"ticket"}),
        json!({"role":"assistant","text":"answer","run_id":"one","steps":[{"private":"metadata"}]})
    ])?;
    let other = store.create("Unrelated", "other")?;
    let initial = store.capture_context(sid, &req)?;
    assert_eq!(initial["cursor"], store.canonical_context(&head)?["cursor"]);
    assert_eq!(initial["cursor"]["node_count"], 2);
    assert_eq!(initial["has_more"], true);
    assert_eq!(initial["next_cursor"], 1);
    assert_eq!(
        initial["items"][0]["content_json"],
        serde_json::to_string("line\n一")?
    );
    let next = store.append(
        &head,
        &[json!({"role":"user","text":"later","ticket_id":"third"})],
    )?;
    req["head"] = initial["cursor"].clone();
    req["after"] = 1.into();
    let second = store.capture_context(sid, &req)?;
    assert_eq!(second["cursor"], initial["cursor"]);
    assert_eq!(second["has_more"], false);
    assert_eq!(second["next_cursor"], 2);
    assert_eq!(second["items"][0]["role"], "assistant");
    assert_eq!(second["items"][0]["run_id"], "one");
    assert!(!second.to_string().contains("metadata"));
    req["action"] = "source".into();
    req["node_id"] = second["items"][0]["node_id"].clone();
    let source = store.capture_context(sid, &req)?;
    assert_eq!(source["cursor"], initial["cursor"]);
    assert_eq!(source["content_json"], second["items"][0]["content_json"]);
    req["node_id"] = next.head_node_id.clone().into();
    assert!(store.capture_context(sid, &req).is_err());
    req["action"] = "authorize".into();
    let authorized = store.capture_context(sid, &req)?;
    assert_eq!(
        authorized["cursor"],
        store.canonical_context(&next)?["cursor"]
    );
    assert!(authorized.get("items").is_none());
    assert!(authorized.get("content_json").is_none());
    assert!(store.capture_context(&other.session_id, &req).is_err());
    let mut mismatch = req.clone();
    mismatch["chat_id"] = other.session_id.clone().into();
    assert!(store.capture_context(sid, &mismatch).is_err());
    mismatch["child_id"] = "owned-child".into();
    let child = store.capture_context(sid, &mismatch)?;
    assert_eq!(child["source_chat_id"], *sid);
    assert_eq!(child["chat_id"], other.session_id);
    assert_eq!(store.active()?, other);
    req["head"] = empty["cursor"].clone();
    assert_eq!(
        store.capture_context(sid, &req)?["cursor"],
        authorized["cursor"]
    );
    Ok(())
}

#[test]
fn forged_cursor_missing_bindings_and_corrupt_prefix_are_refused() -> Result<()> {
    let dir = profile()?;
    let store = SessionStore::open(dir.path())?;
    let first = store.create("Session", "one")?;
    let sid = &first.session_id;
    let mut query = capture(sid);
    let original = store.append(&first, &[json!({"role":"user","text":"original"})])?;
    let initial = store.capture_context(sid, &query)?;
    query["after"] = 1.into();
    assert!(store.capture_context(sid, &query).is_err());
    query["head"] = initial["cursor"].clone();
    for field in [
        "conversation_id",
        "branch_id",
        "head_node_id",
        "node_count",
        "prefix_sha256",
    ] {
        let mut invalid = query.clone();
        invalid["head"][field] = if field == "node_count" {
            99.into()
        } else {
            "invalid".into()
        };
        assert!(store.capture_context(sid, &invalid).is_err(), "{field}");
    }
    let later = store.append(
        &original,
        &[json!({"role":"assistant","text":"new answer","run_id":"done"})],
    )?;
    assert_eq!(store.capture_context(sid, &query)?["items"], json!([]));
    drop(store);
    let db = Connection::open(dir.path().join("data/conversations/conversations.sqlite3"))?;
    db.execute_batch("DROP TRIGGER trg_conversation_node_no_update;")?;
    db.execute(
        "UPDATE conversation_node SET content_json=? WHERE node_id=?",
        ["\"replaced\"", &original.head_node_id],
    )?;
    drop(db);
    let reopened = SessionStore::open(dir.path())?;
    assert_eq!(reopened.head(sid)?, later);
    for action in ["capture", "authorize", "source"] {
        query["action"] = action.into();
        query["node_id"] = original.head_node_id.clone().into();
        assert!(reopened.capture_context(sid, &query).is_err(), "{action}");
    }
    Ok(())
}

#[test]
fn only_the_host_can_admit_goals_and_drain_steering_then_follow_up() -> Result<()> {
    let dir = profile()?;
    let ledger = Ledger::open(dir.path())?;
    let sid = "chat:branch_test";
    let goal = json!({"ticket_id":"goal","text":"work","source":"goal:submit"});
    let ordinary = json!({"ticket_id":"other","text":"normal"});
    assert_eq!(
        ledger.admit(sid, &goal, "run", "adm")?.unwrap()["error"],
        "invalid_submission_source"
    );
    assert!(ledger.admit_goal(sid, &ordinary, "run", "adm").is_err());
    assert_eq!(ledger.admit_goal(sid, &goal, "run", "adm")?, None);
    ledger.committed(sid, "goal", "run", "adm")?;
    let active = json!({"active_run_id":"run","active_admission_id":"adm","ticket_id":"goal"});
    assert_eq!(
        ledger.enqueue(sid, &goal, "origin", &active)?["error"],
        "invalid_submission_source"
    );
    let stale = json!({"run_id":"older","ticket_id":"late","text":"late"});
    assert_eq!(
        ledger.enqueue(sid, &stale, "origin", &active)?["error"],
        "stale_run"
    );
    let blocked = json!({"ticket_id":"bad","text":"attach","references":[{}]});
    assert_eq!(
        ledger.enqueue(sid, &blocked, "origin", &active)?["error"],
        "active_input_attachments_not_supported"
    );
    let mut first = ordinary;
    first["delivery"] = "follow_up".into();
    ledger.enqueue(sid, &first, "origin", &active)?;
    ledger.enqueue(
        sid,
        &json!({"ticket_id":"second","text":"steer","delivery":"steer"}),
        "origin",
        &active,
    )?;
    let steer = ledger.claim(sid, "steer", "run", "adm")?.unwrap();
    assert_eq!(steer["id"], "second");
    ledger.committed(sid, "second", "run", "adm")?;
    let follow = ledger.claim(sid, "follow_up", "run", "adm")?.unwrap();
    assert_eq!(follow["id"], "other");
    ledger.committed(sid, "other", "run", "adm")?;
    assert!(ledger.claim(sid, "follow_up", "run", "adm")?.is_none());
    let saved = ledger.settle(
        sid,
        "run",
        "adm",
        &json!({"run_id":"run","settled":true,"status":"ok"}),
        "ok",
    )?;
    for ticket in ["goal", "second", "other"] {
        let response = ledger.execution(
            sid,
            &json!({"request_id":"reconnect","ticket_id":ticket}),
            &Value::Null,
        )?;
        assert_eq!(response["submission"]["settlement"], saved);
    }
    let continuation = json!({"ticket_id":"goal2","text":"resume","source":"goal:continue"});
    assert!(ledger.admit_goal(sid, &continuation, "r2", "a2")?.is_none());
    Ok(())
}

#[test]
fn legacy_context_reader_accepts_only_the_exact_python_causal_format() -> Result<()> {
    let dir = profile()?;
    let store = SessionStore::open(dir.path())?;
    let root = store.create("Session", "legacy")?;
    let sid = &root.session_id;
    let first = store.append(&root, &[json!({"role":"user","text":"original"})])?;
    let mut req = capture(sid);
    let captured = store.capture_context(sid, &req)?;
    let next = store.append(
        &first,
        &[json!({"role":"assistant","text":"later","run_id":"next"})],
    )?;
    req["action"] = "authorize".into();
    let listed = store.capture_context(sid, &req)?;
    assert_eq!(listed["cursor"], store.canonical_context(&next)?["cursor"]);
    assert!(listed.get("items").is_none() && listed.get("content_json").is_none());
    req["head"] = captured["cursor"].clone();
    req["head"].as_object_mut().unwrap().remove("prefix_sha256");
    assert!(store.capture_context(sid, &req).is_err());
    req["head"]["index_order"] = "stable causal prefix".into();
    assert!(store.capture_context(sid, &req).is_err());
    req["source_chat_id"] = sid.clone().into();
    assert_eq!(
        store.capture_context(sid, &req)?["cursor"],
        listed["cursor"]
    );
    req["action"] = "source".into();
    req["node_id"] = first.head_node_id.clone().into();
    let item = store.capture_context(sid, &req)?;
    assert_eq!(item["content_json"], "\"original\"");
    req["node_id"] = next.head_node_id.clone().into();
    assert!(store.capture_context(sid, &req).is_err());
    req["node_id"] = first.head_node_id.into();
    for (key, val) in [
        ("prefix_sha256", Value::Null),
        ("prefix_sha256", "".into()),
        ("node_count", 2.into()),
        ("branch_id", "other".into()),
        ("conversation_id", "other".into()),
        ("head_node_id", "missing".into()),
        ("index_order", "untrusted".into()),
    ] {
        let mut wrong = req.clone();
        wrong["head"][key] = val;
        assert!(store.capture_context(sid, &wrong).is_err(), "{key}");
    }
    req["action"] = "capture".into();
    assert!(store.capture_context(sid, &req).is_err());
    Ok(())
}
