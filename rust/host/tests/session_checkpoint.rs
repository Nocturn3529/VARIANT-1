use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use variant1_host::models::{
    AssistantTurn, ChatOptions, ChatProfile, Disposition, ToolCall, Usage,
};
use variant1_host::sessions::{SessionHead, SessionStore};

struct Case {
    folder: TempDir,
    store: SessionStore,
    head: SessionHead,
    history: Vec<Value>,
    route: Value,
}

fn profile() -> ChatProfile {
    ChatProfile::gemini("https://test.invalid/", "m").unwrap()
}

fn route() -> Value {
    profile().projection_route("test", "account")
}

fn open(root: &Path) -> SessionStore {
    for key in [
        "VARIANT1_CONVERSATION_DB",
        "VARIANT1_AGENT_SNAPSHOT_DIR",
        "VARIANT1_AGENT_SNAPSHOT_DB",
    ] {
        assert!(std::env::var_os(key).is_none(), "unset {key}");
    }
    SessionStore::open(root).unwrap()
}

fn append(
    store: &SessionStore,
    head: &SessionHead,
    run: &str,
    cancelled: bool,
) -> (SessionHead, Vec<Value>) {
    let ticket = format!("ticket-{run}");
    let user = json!({"role":"user","text":"日本語","ticket_id":ticket,"transcript_id":format!("turn:{run}")});
    let owner = store.append(head, &[user]).unwrap();
    let mut history = store.provider_projection(&owner, &route()).unwrap()["messages"]
        .as_array()
        .unwrap()
        .clone();
    let id = format!("call-{run}");
    let execution = format!("execution-{run}");
    let assistant = AssistantTurn {
        text: String::new(),
        thinking: "private-reasoning".into(),
        tool_calls: vec![ToolCall {
            id,
            tool: "ipython".into(),
            args: serde_json::from_value(json!({"code":"print('ok')"})).unwrap(),
            argument_error: None,
            provider_replay: serde_json::from_value(
                json!({"gemini":{"thought_signature":"kept-only-for-this-endpoint"}}),
            )
            .unwrap(),
        }],
        disposition: Disposition::Tools,
        usage: Usage::default(),
    };
    history.push(assistant.assistant_message());
    assert_eq!(history.last().unwrap()["content"], "");
    let result = json!({
        "schema":"variant1.kernel-execution.v1","status":"ok","execution_id":execution,
        "chat_id":head.session_id,"text":"ok"})
    .to_string();
    history.push(
        assistant
            .executable_calls()
            .next()
            .unwrap()
            .result_message(&result),
    );
    profile()
        .prepare(
            &history,
            &ChatOptions {
                ipython: true,
                ..ChatOptions::default()
            },
        )
        .unwrap();
    let reply = json!({"role":"assistant","run_id":run,"text":if cancelled {"Task stopped."} else {"done"},
        "steps":[{"kind":"tool","tool":"ipython","status":"ok","call_id":execution,
            "label":"Python","result_preview":"password=sample_secret"}]});
    let receipt = json!({"run_id":run,"settled":true,"status":if cancelled {"cancelled"} else {"ok"},
        "routes":["test"],"models":["m"],"tool_calls":1,"wall_time_s":0.125,"tool_results_by_status":{"ok":1}});
    let committed = store
        .complete_reply_with_receipt(&owner, &ticket, &reply, &receipt)
        .unwrap();
    (committed, history)
}

impl Case {
    fn new(cancelled: bool, compact: bool) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let store = open(folder.path());
        let mut head = store.active().unwrap();
        let route = route();
        store.set_model_route(&head.session_id, &route).unwrap();
        if compact {
            head = store
                .append(
                    &head,
                    &[
                        json!({"role":"user","text":"prior question"}),
                        json!({"role":"assistant","text":"previous full reply"}),
                    ],
                )
                .unwrap();
            let cursor = store.canonical_context(&head).unwrap()["cursor"].clone();
            assert!(store.set_context_projection(&head,&[
                json!({"role":"user","content":"prior question"}),
                json!({"role":"assistant","content":"[Earlier steps in this task, summarized]\nprior answer",
                    "variant1_compaction":true,"variant1_compaction_revision":2})
            ],&cursor,8000).unwrap());
        }
        let (head, history) = append(&store, &head, "run-a", cancelled);
        Self {
            folder,
            store,
            head,
            history,
            route,
        }
    }

    fn file(&self) -> PathBuf {
        self.folder.path().join("data/agent/snapshots.sqlite3")
    }

    fn save(&self) -> Value {
        self.store
            .checkpoint_turn(&self.head, &self.route, &self.history)
            .unwrap()
    }

    fn projection(&self) -> Value {
        self.store
            .get_context_projection(&self.head.session_id)
            .unwrap()
    }
}

#[test]
fn normal_completion_uses_canonical_history_and_receipts_survive_further_turns() {
    let case = Case::new(false, false);
    let reference = case.save();
    assert_eq!(reference["projected"], false);
    assert_eq!(reference["snapshot"]["sequence"], 1);
    assert_eq!(case.projection(), json!({}));
    let sid = &case.head.session_id;
    assert!(case
        .store
        .checkpoint_turn(&case.head, &case.route, &case.history)
        .is_err());
    let (next, next_history) = append(&case.store, &case.head, "run-b", true);
    assert_eq!(next_history.len(), 5);
    case.store
        .checkpoint_turn(&next, &case.route, &next_history)
        .unwrap();
    let view = case.store.get(sid).unwrap().unwrap();
    for index in [1, 3] {
        let msg = &view["messages"][index];
        assert_eq!(msg["receipt"]["toolCount"], 1);
        assert_eq!(msg["receipt"]["durationMs"], 125);
        assert_eq!(msg["steps"][0]["result_preview"], "[credential redacted]");
    }
    assert!(!view.to_string().contains("sample_secret"));
    assert!(case
        .store
        .save_last_assistant_annotation(sid, "run-a", Some(&json!([])), Some(&json!({})))
        .unwrap());
    let view = case.store.get(sid).unwrap().unwrap();
    assert!(view["messages"][1].get("receipt").is_none());
    assert!(view["messages"][1].get("steps").is_none());
    assert_eq!(view["messages"][3]["receipt"]["measurement"], "run_receipt");
    let db = Connection::open(case.file()).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM agent_snapshots", [], |r| r
            .get::<_, usize>(0))
            .unwrap(),
        3
    );
}

#[test]
fn unpaired_result_missing_run_wrong_execution_and_unsettled_work_cannot_publish() {
    let case = Case::new(true, false);
    let save = |history: &[Value]| {
        assert!(case
            .store
            .checkpoint_turn(&case.head, &case.route, history)
            .is_err());
        assert_eq!(case.projection(), json!({}));
        assert!(!case.file().exists());
    };
    save(&case.history[..2]);
    save(&case.history[..1]);
    for (index, field, bad) in [
        (0, "content", json!("forged prompt")),
        (1, "tool_calls", json!([])),
        (1, "variant1_compaction", json!(true)),
        (2, "tool_call_id", json!("other")),
        (2, "tool_call_id", json!("")),
        (2, "role", json!("user")),
        (2, "content", json!("data:image/png;base64,AAAA")),
    ] {
        let mut history = case.history.clone();
        history[index][field] = bad;
        save(&history);
    }
    for (key, value) in [
        ("status", json!("unknown_effect")),
        ("chat_id", json!("another")),
        ("run_id", json!("other")),
        ("execution_id", json!("changed")),
        ("hard_restarted", json!(true)),
        ("image_b64", json!("AAAA")),
        ("outer_tool_call_id", json!("stale")),
    ] {
        let mut history = case.history.clone();
        let mut body: Value =
            serde_json::from_str(history[2]["content"].as_str().unwrap()).unwrap();
        body[key] = value;
        history[2]["content"] = body.to_string().into();
        save(&history);
    }
    let mut history = case.history.clone();
    history.extend_from_slice(&case.history[1..]);
    save(&history);
    let sid = &case.head.session_id;
    let receipt = case.store.get_last_run_receipt(sid).unwrap();
    for (key, bad) in [
        ("run_id", json!("unknown")),
        ("settled", json!(false)),
        ("status", json!("error")),
        ("models", json!(["other"])),
        ("tool_calls", json!(2)),
        ("tool_results_by_status", json!({"unknown_effect":1})),
    ] {
        let mut changed = receipt.clone();
        changed[key] = bad;
        assert!(case.store.set_last_run_receipt(sid, &changed, "").unwrap());
        save(&case.history);
    }
    assert!(case.store.set_last_run_receipt(sid, &receipt, "").unwrap());
    let mut wrong = case.route.clone();
    wrong["model"] = "changed".into();
    case.store.set_model_route(sid, &wrong).unwrap();
    save(&case.history);
    case.store.set_model_route(sid, &case.route).unwrap();
    let mut wrong = case.route.clone();
    wrong["wire_identity"] = "not a digest".into();
    assert!(case
        .store
        .checkpoint_turn(&case.head, &wrong, &case.history)
        .is_err());
    case.store
        .append(&case.head, &[json!({"role":"user","text":"next"})])
        .unwrap();
    save(&case.history);
}

#[test]
fn compacted_history_is_bound_to_the_selected_endpoint_and_immutable_coverage() {
    let case = Case::new(false, true);
    assert_eq!(case.save()["projected"], true);
    let mut other = case.route.clone();
    other["wire_identity"] = SessionStore::wire_identity(
        "openai",
        "openai.*",
        "https://other.invalid/",
        "account",
        "",
    )
    .into();
    let projected = case
        .store
        .provider_projection(&case.head, &case.route)
        .unwrap();
    assert_eq!(projected["projection"], "native_snapshot");
    assert!(projected
        .to_string()
        .contains("kept-only-for-this-endpoint"));
    let canonical = case.store.provider_projection(&case.head, &other).unwrap();
    assert_eq!(canonical["projection"], "canonical");
    assert!(!canonical
        .to_string()
        .contains("kept-only-for-this-endpoint"));
    assert_eq!(
        case.store
            .provider_projection(&case.head, &case.route)
            .unwrap(),
        projected
    );
    drop(case.store);
    let db = Connection::open(
        case.folder
            .path()
            .join("data/conversations/conversations.sqlite3"),
    )
    .unwrap();
    db.execute(
        "UPDATE conversation_session_state SET state_json=json_set(state_json,
        '$.context_projection.model_route.wire_identity',?) WHERE runtime_chat_id=?",
        params![other["wire_identity"].as_str(), case.head.session_id],
    )
    .unwrap();
    drop(db);
    let reopened = open(case.folder.path());
    assert_eq!(
        reopened.provider_projection(&case.head, &other).unwrap(),
        canonical
    );
    assert_eq!(
        reopened
            .get_context_projection(&case.head.session_id)
            .unwrap(),
        json!({})
    );
}

#[test]
fn cancelled_evidence_crosses_provider_boundaries_without_opaque_data_and_loses_invalid_lineage() {
    let case = Case::new(true, false);
    let saved = case.save();
    assert_eq!(saved["snapshot"]["sequence"], 2);
    let view = case
        .store
        .provider_projection(&case.head, &json!({}))
        .unwrap();
    assert_eq!(view["projection"], "stopped_evidence");
    assert_eq!(view["messages"].as_array().unwrap().len(), 4);
    assert!(!view.to_string().contains("provider_replay"));
    let db = Connection::open(case.file()).unwrap();
    db.execute("DELETE FROM agent_snapshots WHERE seq=1", [])
        .unwrap();
    let canonical = case
        .store
        .provider_projection(&case.head, &case.route)
        .unwrap();
    assert_eq!(canonical["projection"], "canonical");
    assert_eq!(canonical["messages"].as_array().unwrap().len(), 2);
    assert_eq!(case.projection(), json!({}));
    assert!(case
        .store
        .has_ticket(&case.head.session_id, "ticket-run-a")
        .unwrap());
}

#[test]
fn late_failure_rolls_back_both_rows_and_never_replaces_the_last_accepted_projection() {
    let case = Case::new(true, false);
    case.save();
    let first = case.projection();
    let (head, history) = append(&case.store, &case.head, "run-b", true);
    let db = Connection::open(case.file()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_derived BEFORE INSERT ON agent_snapshots
        WHEN new.seq=2 BEGIN SELECT RAISE(ABORT,'second insert failed'); END;",
    )
    .unwrap();
    assert!(case
        .store
        .checkpoint_turn(&head, &case.route, &history)
        .is_err());
    assert_eq!(case.projection(), first);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM agent_snapshots WHERE run_id='run-b'",
            [],
            |r| r.get::<_, u64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM agent_threads WHERE run_id='run-b'",
            [],
            |r| r.get::<_, u64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(case.store.head(&head.session_id).unwrap(), head);
    assert!(case
        .store
        .has_ticket(&head.session_id, "ticket-run-b")
        .unwrap());
    assert_eq!(
        case.store.get_last_run_receipt(&head.session_id).unwrap()["run_id"],
        "run-b"
    );
    db.execute_batch("DROP TRIGGER fail_derived; BEGIN IMMEDIATE;")
        .unwrap();
    assert!(case
        .store
        .checkpoint_turn(&head, &case.route, &history)
        .is_err());
    assert_eq!(case.projection(), first);
    db.execute_batch("ROLLBACK;").unwrap();
    case.store
        .checkpoint_turn(&head, &case.route, &history)
        .unwrap();
    let next = case.store.provider_projection(&head, &case.route).unwrap();
    assert_eq!(next["messages"].as_array().unwrap().len(), 8);
}

#[test]
fn foreign_database_and_tombstoned_run_are_not_adopted_or_replaced() {
    let case = Case::new(false, false);
    std::fs::create_dir_all(case.file().parent().unwrap()).unwrap();
    let db = Connection::open(case.file()).unwrap();
    db.execute_batch("CREATE TABLE unrelated(v INTEGER); INSERT INTO unrelated VALUES(5);")
        .unwrap();
    let before = std::fs::read(case.file()).unwrap();
    assert!(case
        .store
        .checkpoint_turn(&case.head, &case.route, &case.history)
        .is_err());
    assert_eq!(std::fs::read(case.file()).unwrap(), before);
    drop(db);
    let case = Case::new(false, false);
    case.save();
    let db = Connection::open(case.file()).unwrap();
    db.execute_batch("UPDATE agent_threads SET tombstoned_at=123,head_seq=NULL,head_snapshot_id=NULL; DELETE FROM agent_snapshots;").unwrap();
    assert!(case
        .store
        .checkpoint_turn(&case.head, &case.route, &case.history)
        .is_err());
    assert_eq!(
        db.query_row("SELECT count(*) FROM agent_snapshots", [], |r| r
            .get::<_, u64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn configured_budget_rejects_a_full_envelope_while_preserving_the_answer() {
    const FLAG: &str = "CHECK_SMALL_NATIVE_CHECKPOINT";
    if std::env::var_os(FLAG).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "configured_budget_rejects_a_full_envelope_while_preserving_the_answer",
            ])
            .env("VARIANT1_MAX_SNAPSHOT_STATE_BYTES", "1024")
            .env(FLAG, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let case = Case::new(true, false);
    assert!(serde_json::to_vec(&case.history).unwrap().len() < 1024);
    assert!(case
        .store
        .checkpoint_turn(&case.head, &case.route, &case.history)
        .is_err());
    assert!(!case.file().exists());
    assert_eq!(case.projection(), json!({}));
    assert_eq!(
        case.store.provider_history(&case.head).unwrap()[1]["content"],
        "Task stopped."
    );
}

#[test]
fn text_only_success_is_terminal_while_an_empty_cancellation_never_publishes_evidence() {
    let folder = tempfile::tempdir().unwrap();
    let store = open(folder.path());
    for (i, status) in ["ok", "cancelled"].iter().enumerate() {
        let owner = store.create("", "").unwrap();
        store.set_model_route(&owner.session_id, &route()).unwrap();
        let head = store
            .append(
                &owner,
                &[json!({"role":"user","ticket_id":"q","text":"text"})],
            )
            .unwrap();
        let run = format!("run-{i}");
        let reply = json!({"role":"assistant","run_id":run,"text":"answer"});
        let receipt = json!({"run_id":run,"settled":true,"status":status,"routes":["test"],"models":["m"],
            "tool_calls":0,"tool_results_by_status":{},"tool_result_count":0});
        let head = store
            .complete_reply_with_receipt(&head, "q", &reply, &receipt)
            .unwrap();
        let saved =
            store.checkpoint_turn(&head, &route(), &[json!({"role":"user","content":"text"})]);
        if *status == "ok" {
            let snapshot = saved.unwrap();
            assert_eq!(snapshot["projected"], false);
            assert_eq!(snapshot["snapshot"]["run_id"], run);
        } else {
            assert!(saved.is_err());
        }
        assert_eq!(
            store.get_context_projection(&head.session_id).unwrap(),
            json!({})
        );
    }
    let db = Connection::open(folder.path().join("data/agent/snapshots.sqlite3")).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM agent_threads WHERE status='completed' AND resumable=0",
            [],
            |r| r.get::<_, u64>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM agent_snapshots", [], |r| r
            .get::<_, u64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn losing_the_projection_after_snapshot_commit_preserves_the_original_transcript() {
    let case = Case::new(true, false);
    let file = case.file();
    let Case {
        store,
        folder,
        head,
        history,
        route,
    } = case;
    let before = store.provider_history(&head).unwrap();
    drop(store);
    let db = Connection::open(
        folder
            .path()
            .join("data/conversations/conversations.sqlite3"),
    )
    .unwrap();
    db.execute_batch("CREATE TRIGGER reject_pointer BEFORE UPDATE ON conversation_session_state
        WHEN json_type(new.state_json,'$.context_projection')='object' BEGIN SELECT RAISE(ABORT,'unavailable'); END;").unwrap();
    drop(db);
    let store = open(folder.path());
    assert!(store.checkpoint_turn(&head, &route, &history).is_err());
    drop(store);
    let store = open(folder.path());
    assert_eq!(
        store.get_context_projection(&head.session_id).unwrap(),
        json!({})
    );
    assert_eq!(
        store.provider_projection(&head, &route).unwrap()["messages"],
        json!(before)
    );
    assert!(store.checkpoint_turn(&head, &route, &history).is_err());
    assert!(store.has_ticket(&head.session_id, "ticket-run-a").unwrap());
    let snapshots = Connection::open(file).unwrap();
    assert_eq!(
        snapshots
            .query_row("SELECT count(*) FROM agent_snapshots", [], |r| r
                .get::<_, u64>(0))
            .unwrap(),
        2
    );
    assert_eq!(
        snapshots
            .query_row(
                "SELECT count(*) FROM agent_threads WHERE resumable=1",
                [],
                |r| r.get::<_, u64>(0)
            )
            .unwrap(),
        0
    );
}
