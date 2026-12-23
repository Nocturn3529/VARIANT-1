use rusqlite::Connection;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::tempdir;
use variant1_host::sessions::{SessionReader, SessionStore};

fn fixture(profile: &Path) -> (SessionReader, PathBuf) {
    assert!(
        std::env::var_os("VARIANT1_CONVERSATION_DB").is_none(),
        "unset VARIANT1_CONVERSATION_DB before running the disposable-store tests"
    );
    (
        SessionReader::from_profile(profile),
        profile.join("data/conversations/conversations.sqlite3"),
    )
}

#[tokio::test]
async fn claims_only_its_routes_and_never_creates_or_upgrades_a_database() {
    let temp = tempdir().unwrap();
    let (reader, file) = fixture(temp.path());
    let search = json!({"type":"chat:search","query":"abc","request_id":"search","chat_id":"one"});
    assert_eq!(
        reader
            .handle(&json!({"type":"chat:session:new"}), None)
            .await,
        None
    );
    assert_eq!(
        reader.handle(&search, Some("two")).await.unwrap(),
        json!({"type":"error","error":"detached_chat_owner_mismatch"})
    );
    let rejected = json!({"type":"error","error":"handler_failed:chat:search",
        "request_id":"search","session_id":"one"});
    assert_eq!(reader.handle(&search, Some("one")).await.unwrap(), rejected);
    assert!(!file.exists());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let writer = Connection::open(&file).unwrap();
    writer
        .execute_batch(
            "CREATE TABLE conversation_schema_migration(version INTEGER PRIMARY KEY);
        INSERT INTO conversation_schema_migration VALUES(1);",
        )
        .unwrap();
    for version in [1, 3] {
        writer
            .execute(
                "UPDATE conversation_schema_migration SET version=?1",
                [version],
            )
            .unwrap();
        let before = std::fs::read(&file).unwrap();
        assert_eq!(reader.handle(&search, None).await.unwrap(), rejected);
        assert_eq!(std::fs::read(&file).unwrap(), before);
    }
    assert_eq!(
        reader
            .handle(&json!({"type":"chat:search","query":"  "}), None)
            .await
            .unwrap(),
        json!({"type":"chat:search:results","query":"  ","items":[]})
    );
}

#[tokio::test]
async fn graph_order_precedes_timestamps_and_a_read_sees_only_committed_heads() {
    let temp = tempdir().unwrap();
    let (reader, file) = fixture(temp.path());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let writer = Connection::open(file).unwrap();
    writer.execute_batch("
        PRAGMA journal_mode=WAL;
        CREATE TABLE conversation_schema_migration(version INTEGER PRIMARY KEY);
        INSERT INTO conversation_schema_migration VALUES(2);
        CREATE TABLE conversation(conversation_id,title,updated_at,default_branch_id,tombstoned_at,archived);
        INSERT INTO conversation VALUES('cid','title',100.0,'branch',NULL,0);
        CREATE TABLE conversation_branch(branch_id,conversation_id,head_node_id,runtime_chat_id,tombstoned_at);
        INSERT INTO conversation_branch VALUES('branch','cid','final','sid',NULL);
        CREATE TABLE conversation_node(node_id,conversation_id,role,created_at,content_text,metadata_json,turn_id,preview);
        INSERT INTO conversation_node VALUES
            ('final','cid','assistant',10.0,'merged','{}','',''),
            ('root','cid','user',20.0,'root','{}','',''),
            ('b','cid','assistant',20.0,'right','{}','',''),
            ('a','cid','assistant',20.0,'left','{}','',''),
            ('hidden','cid','tool',15.0,'never','{}','',''),
            ('stale','cid','user',15.0,'never','{}','','');
        CREATE TABLE conversation_edge(conversation_id,from_node_id,to_node_id);
        INSERT INTO conversation_edge VALUES
            ('cid','root','a'),('cid','root','a'),('cid','root','hidden'),
            ('cid','hidden','b'),('cid','b','final'),('cid','a','final');
        CREATE TABLE conversation_turn(turn_id,branch_id);
        INSERT INTO conversation_schema_migration VALUES(3);").unwrap();
    let around =
        json!({"type":"chat:history:around","session_id":"sid","node_id":"final","request_id":"r"});
    assert_eq!(
        reader.handle(&around, None).await.unwrap()["error"],
        "handler_failed:chat:history:around"
    );
    writer
        .execute_batch(
            "DELETE FROM conversation_schema_migration WHERE version=3;
        BEGIN IMMEDIATE;
        UPDATE conversation_branch SET head_node_id='root';",
        )
        .unwrap();
    let reply = reader.handle(&around, Some("sid")).await.unwrap();
    let order: Vec<_> = reply["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| &v["node_id"])
        .collect();
    assert_eq!(order, ["a", "b", "final"]);
    assert_eq!(reply["has_before"], true);
    let search = json!({"type":"chat:search","query":"never"});
    assert_eq!(
        reader.handle(&search, None).await.unwrap()["items"],
        json!([])
    );
    writer.execute_batch("COMMIT;").unwrap();
    assert_eq!(
        reader.handle(&around, None).await.unwrap()["error"],
        "history_node_unavailable"
    );
    writer
        .execute_batch(
            "UPDATE conversation_branch SET head_node_id='final';
        INSERT INTO conversation_edge VALUES('cid','final','root');",
        )
        .unwrap();
    assert_eq!(
        reader.handle(&around, None).await.unwrap(),
        json!({"type":"error",
        "error":"handler_failed:chat:history:around","request_id":"r","session_id":"sid"})
    );
}

#[test]
fn round_trip_existing_and_fresh_stores_across_restart() {
    for existing in [false, true] {
        let profile = tempdir().unwrap();
        let root = profile.path();
        fixture(root);
        if existing {
            drop(SessionStore::open(root).unwrap());
            let db =
                Connection::open(root.join("data/conversations/conversations.sqlite3")).unwrap();
            db.execute_batch(include_str!("fixtures/legacy_forks.sql"))
                .unwrap();
        }
        let store = SessionStore::open(root).unwrap();
        if existing {
            let side = store.select("chat:child").unwrap();
            assert!(!store.has_ticket("chat:child", "first").unwrap());
            store
                .append(
                    &side,
                    &[json!({"role":"user","text":"from fork","ticket_id":"first"})],
                )
                .unwrap();
        }
        let owner = store.create("", "stable Ω").unwrap();
        let sid = &owner.session_id;
        store.set_model_route(sid,&json!({"mode":"cloud","model":"abc","provider":"router","reasoning_effort":"high"})).unwrap();
        let question = json!({"role":"user","text":"Rust request 東京","ticket_id":"native","transcript_id":"native-transcript"});
        let answer = json!({"role":"assistant","text":"Rust answer 🌿","run_id":"rust-run"});
        let latest = if existing {
            let pending = store.append(&owner, &[question]).unwrap();
            let result = store.complete_reply(&pending, "native", &answer).unwrap();
            assert!(store.complete_reply(&pending, "native", &answer).is_err());
            result
        } else {
            store.append(&owner, &[question, answer]).unwrap()
        };
        store.rename(sid, "  Paired  transcript  ").unwrap();
        store.set_flag(sid, Some(true), Some(false)).unwrap();
        let project = store.set_project_snapshot(sid, root.to_str()).unwrap();
        assert_eq!(project["project_revision"], 1);
        let steps = json!([{"label":"Inspect","kind":"tool","callId":"stable","durationMs":50,"startedAt":1.5,
            "status":"running","evidence":[{"kind":"file","value":"project.txt"}]}]);
        let receipt = json!({"model":"abc","provider":"router","route":"cloud","duration_ms":2,"prompt_tokens":12});
        assert!(store
            .save_last_assistant_annotation(sid, "rust-run", Some(&steps), Some(&receipt))
            .unwrap());
        assert_eq!(store.active().unwrap(), latest);
        drop(store);
        let resumed = SessionStore::open(root).unwrap();
        let head = resumed.create("", "stable Ω").unwrap();
        assert_eq!(&head.session_id, sid);
        assert_eq!(
            resumed.get(sid).unwrap().unwrap()["messages"][1]["text"],
            "Rust answer 🌿"
        );
        resumed
            .append(
                &head,
                &[json!({"role":"user","text":"next","ticket_id":"handoff"})],
            )
            .unwrap();
        drop(resumed);
        let store = SessionStore::open(root).unwrap();
        assert!(store.has_ticket(sid, "handoff").unwrap());
        assert!(store.provider_history(&latest).is_err());
        let live = store.head(sid).unwrap();
        assert!(store
            .append(
                &live,
                &[json!({"role":"user","text":"no","transcript_id":"native-transcript"})]
            )
            .is_err());
    }
}

#[test]
fn interrupted_owner_keeps_the_reserved_ticket_without_synthesizing_a_reply() {
    const CHILD: &str = "VARIANT1_TEST_SESSION_INTERRUPTION";
    if let Some(path) = std::env::var_os(CHILD) {
        let root = PathBuf::from(path);
        fixture(&root);
        assert_eq!(
            std::fs::read(root.join("disposable.marker")).unwrap(),
            b"interrupted owner"
        );
        let store = SessionStore::open(&root).unwrap();
        let head = store.create("", "stable Ω").unwrap();
        store
            .append(
                &head,
                &[json!({"role":"user","text":"committed","ticket_id":"reserved"})],
            )
            .unwrap();
        std::process::exit(23);
    }
    let dir = tempdir().unwrap();
    let root = dir.path();
    fixture(root);
    std::fs::write(root.join("disposable.marker"), b"interrupted owner").unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .env(CHILD, root)
        .args([
            "--exact",
            "interrupted_owner_keeps_the_reserved_ticket_without_synthesizing_a_reply",
        ])
        .output()
        .unwrap();
    assert_eq!(
        child.status.code(),
        Some(23),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    let store = SessionStore::open(root).unwrap();
    let head = store.active().unwrap();
    assert!(store.has_ticket(&head.session_id, "reserved").unwrap());
    assert!(store
        .append(
            &head,
            &[json!({"role":"user","text":"duplicate","ticket_id":"reserved"})]
        )
        .is_err());
    assert_eq!(store.provider_history(&head).unwrap().len(), 1);
}

#[test]
fn settled_usage_tool_observations_and_cancellation_cursors_survive_reopen() {
    let profile = tempdir().unwrap();
    let root = profile.path();
    fixture(root);
    let store = SessionStore::open(root).unwrap();
    let owner = store.create("", "receipt").unwrap();
    let sid = &owner.session_id;
    let pending = store
        .append(
            &owner,
            &[json!({"role":"user","text":"please stop","ticket_id":"q"})],
        )
        .unwrap();
    let raw = json!({
        "run_id":"interrupted","status":"cancelled","terminal_reason":"user_cancelled","cause_class":"user",
        "tool_sequence":["ipython","ipython"],"tool_results_by_status":{"OK ":1,"error":1},
        "tool_error_codes":{"  field   missing  ":1},"tool_result_count":3,"tool_result_observations_truncated":1,
        "llm_calls_by_category":{"agent":2,"memory":1,"bogus":80},"prompt_tokens":21,"completion_tokens":7,
        "cached_input_tokens":17,"total_tokens":28,"inference_time_s":1.123486,"wall_time_s":2.14,
        "routes":["b","a","b"],"models":["test"],"cost_usd":0.123456789,"cost_known":true,
        "direct_usage":{"prompt_tokens":21,"completion_tokens":7,"total_tokens":28,"llm_calls":2},
        "descendant_usage":{"total_tokens":10},"descendants":{"ids":["child"],"total":1,"terminal":1},
        "settled":true,"settled_at":15.833201,"private":"never saved"
    });
    let answer = json!({"role":"assistant","text":"Task stopped.","run_id":"interrupted"});
    store
        .complete_reply_with_receipt(&pending, "q", &answer, &raw)
        .unwrap();
    assert!(!store
        .get(sid)
        .unwrap()
        .unwrap()
        .to_string()
        .contains("never saved"));
    let checked = store.get_last_run_receipt(sid).unwrap();
    assert_eq!(checked["run_id"], "interrupted");
    assert_eq!(checked["total_tokens"], 28);
    let coverage = store
        .get_stopped_context_coverage(sid, "interrupted")
        .unwrap()
        .unwrap();
    drop(store);
    let store = SessionStore::open(root).unwrap();
    assert_eq!(
        store
            .get_stopped_context_coverage(sid, "interrupted")
            .unwrap()
            .unwrap(),
        coverage
    );
    assert_eq!(store.get_last_run_receipt(sid).unwrap(), checked);
    assert_eq!(
        store.get(sid).unwrap().unwrap()["last_run_receipt"],
        checked
    );
}

#[test]
fn terminal_checkpoints_resume_by_exact_cursor() {
    for mode in ["plain", "compacted", "stopped"] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fixture(root);
        for key in ["VARIANT1_AGENT_SNAPSHOT_DIR", "VARIANT1_AGENT_SNAPSHOT_DB"] {
            assert!(std::env::var_os(key).is_none());
        }
        let wire = [
            ("", "gguf", "http://localhost:5111/", "ignored", "ignored"),
            (
                "openai",
                "openai.*",
                "https://test.invalid/東京🌱",
                "複数\"\u{7f}\n",
                "",
            ),
            (
                "anthropic",
                "anthropic.messages",
                "https://test.invalid",
                "abc",
                "stream",
            ),
        ]
        .map(|(a, b, c, d, e)| json!([a, b, c, d, e, SessionStore::wire_identity(a, b, c, d, e)]));
        let route = json!({"mode":"cloud","provider":"p","model":"m","wire_identity":wire[1][5]});
        let store = SessionStore::open(root).unwrap();
        let mut head = store.create("", "checkpoint").unwrap();
        let sid = head.session_id.clone();
        store.set_model_route(&sid, &route).unwrap();
        if mode == "compacted" {
            head = store
                .append(
                    &head,
                    &[
                        json!({"role":"user","text":"old request"}),
                        json!({"role":"assistant","text":"long first reply"}),
                    ],
                )
                .unwrap();
            let canonical = store.canonical_context(&head).unwrap();
            assert!(store.set_context_projection(&head,&[
                json!({"role":"user","content":"old request"}),
                json!({"role":"assistant","content":"[Earlier steps in this task, summarized]\nAccepted summary.",
                       "variant1_compaction":true,"variant1_compaction_revision":2})
            ],&canonical["cursor"],32000).unwrap());
        }
        head=store.append(&head,&[json!({"role":"user","text":"Unicode ☁\n手順","ticket_id":"q","transcript_id":"turn:run-a"})]).unwrap();
        let mut history = store.provider_projection(&head, &route).unwrap()["messages"]
            .as_array()
            .unwrap()
            .clone();
        history.push(json!({"role":"assistant","content":"","tool_calls":[
            {"id":"abc","type":"function","function":{"name":"ipython","arguments":"{\"code\":\"1+1\"}"},
             "provider_replay":{"gemini":{"thought_signature":"ephemeral"}}}
        ]}));
        history.push(json!({"role":"tool","tool_call_id":"abc","content":json!({
            "schema":"variant1.kernel-execution.v1","status":"ok","chat_id":sid,"execution_id":"exec","text":"2"
        }).to_string()}));
        let receipt = json!({"run_id":"run-a","status":if mode=="stopped"{"cancelled"}else{"ok"},"settled":true,
            "models":["m"],"routes":["p"],"tool_calls":1,"wall_time_s":1.234,"prompt_tokens":123,
            "cached_input_tokens":19,"tool_results_by_status":{"ok":1},"extra":"private-marker"});
        let reply = json!({"role":"assistant","run_id":"run-a","text":if mode=="stopped"{"Task stopped."}else{"完成 🌱"},
            "steps":[{"kind":"tool","tool":"ipython","status":"ok","call_id":"exec","label":"Python",
                "result_preview":"2","extra":"private-marker"}],"receipt":receipt});
        let head = store
            .complete_reply_with_receipt(&head, "q", &reply, &receipt)
            .unwrap();
        let result = store.checkpoint_turn(&head, &route, &history).unwrap();
        assert_eq!(result["projected"], mode != "plain");
        let view = store.provider_projection(&head, &route).unwrap();
        assert_eq!(
            view["projection"],
            match mode {
                "plain" => "canonical",
                "stopped" => "stopped_evidence",
                _ => "native_snapshot",
            }
        );
        let session = store.get(&sid).unwrap().unwrap();
        let assistant = session["messages"].as_array().unwrap().last().unwrap();
        assert!(!session.to_string().contains("private-marker"));
        assert_eq!(
            assistant["receipt"],
            json!({"model":"m","provider":"p","route":"cloud","measurement":"run_receipt",
            "durationMs":1234,"toolCount":1,"promptTokens":123,"cachedInputTokens":19})
        );
        assert_ne!(wire[0][5], wire[1][5]);
        assert_ne!(wire[1][5], wire[2][5]);
        drop(store);
        let store = SessionStore::open(root).unwrap();
        let current = store.head(&sid).unwrap();
        assert_eq!(store.provider_projection(&current, &route).unwrap(), view);
        store
            .append(
                &current,
                &[
                    json!({"role":"user","text":"one suffix"}),
                    json!({"role":"assistant","text":"suffix answer"}),
                ],
            )
            .unwrap();
        drop(store);
        let store = SessionStore::open(root).unwrap();
        let current = store.head(&sid).unwrap();
        let actual = store.provider_projection(&current, &route).unwrap();
        let mut expected = view["messages"].as_array().unwrap().clone();
        expected.extend([
            json!({"role":"user","content":"one suffix"}),
            json!({"role":"assistant","content":"suffix answer"}),
        ]);
        assert_eq!(actual["messages"], json!(expected));
        assert_eq!(actual["projection"], view["projection"]);
    }
}

#[test]
fn mutation_preflight_does_not_initialize_a_missing_or_busy_checkpoint_store() {
    let temp = tempdir().unwrap();
    let path = temp.path();
    fixture(path);
    for key in ["VARIANT1_AGENT_SNAPSHOT_DIR", "VARIANT1_AGENT_SNAPSHOT_DB"] {
        assert!(std::env::var_os(key).is_none(), "unset {key}");
    }
    let store = SessionStore::open(path).unwrap();
    let linked = store.create("Existing", "").unwrap().session_id;
    let fresh = store.create("New", "").unwrap().session_id;
    let runtime_path = path.join("data/astb/astb.sqlite3");
    let snapshot_path = path.join("data/agent/snapshots.sqlite3");
    store.mutation_preflight(&fresh).unwrap();
    assert!(!runtime_path.exists());
    std::fs::create_dir_all(runtime_path.parent().unwrap()).unwrap();
    let runtime = Connection::open(&runtime_path).unwrap();
    runtime
        .execute_batch("CREATE TABLE chat_thread_ref(chat_id,thread_id,created_at,deleted_at);")
        .unwrap();
    runtime
        .execute(
            "INSERT INTO chat_thread_ref VALUES(?1,'thread:one',0,NULL)",
            [&linked],
        )
        .unwrap();
    assert!(store.mutation_preflight(&linked).is_err());
    store.mutation_preflight(&fresh).unwrap();
    runtime.execute_batch("BEGIN EXCLUSIVE").unwrap();
    assert!(store.mutation_preflight(&fresh).is_err());
    runtime
        .execute_batch("ROLLBACK; UPDATE chat_thread_ref SET deleted_at=1")
        .unwrap();
    store.mutation_preflight(&linked).unwrap();
    assert!(!snapshot_path.exists());
    assert_eq!(store.active().unwrap().session_id, fresh);
}
