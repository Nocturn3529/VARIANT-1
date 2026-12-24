use rusqlite::{params, Connection};
use serde_json::{json, Value};
use tempfile::TempDir;
use variant1_host::sessions::SessionStore;

struct Profile(TempDir);

impl Profile {
    fn new() -> Self {
        assert!(std::env::var_os("VARIANT1_CONVERSATION_DB").is_none());
        Self(tempfile::tempdir().unwrap())
    }

    fn open(&self) -> SessionStore {
        SessionStore::open(self.0.path()).unwrap()
    }

    fn db(&self) -> Connection {
        Connection::open(
            self.0
                .path()
                .join("data/conversations/conversations.sqlite3"),
        )
        .unwrap()
    }
}

fn user(text: &str, ticket: &str) -> Value {
    json!({"role":"user","text":text,"ticket_id":ticket})
}

fn answer(run: &str) -> Value {
    json!({"role":"assistant","text":"response","run_id":run})
}

fn recap() -> Value {
    json!({"role":"assistant","content":"accepted summary","variant1_compaction":true,"variant1_compaction_revision":2})
}

#[test]
fn fresh_and_stale_context_cursors_protect_every_user_across_restart() {
    let profile = Profile::new();
    let store = profile.open();
    let empty = store.active().unwrap();
    let sid = &empty.session_id;
    let blank = store.provider_projection(&empty, &json!({})).unwrap();
    assert_eq!(blank["messages"], json!([]));
    assert_eq!(blank["source_message_count"], 0);
    assert_eq!(
        blank["cursor"]["prefix_sha256"],
        "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945"
    );
    let head = store
        .append(
            &empty,
            &[
                user("first task", "one"),
                answer("a"),
                user("second task", "two"),
                answer("b"),
            ],
        )
        .unwrap();
    let original = store.canonical_context(&head).unwrap();
    let cursor = &original["cursor"];
    let messages = vec![
        original["messages"][0].clone(),
        recap(),
        original["messages"][2].clone(),
    ];
    assert!(!store
        .set_context_projection(&empty, &messages, &blank["cursor"], 8000)
        .unwrap());
    assert!(!store
        .set_context_projection(&head, &messages, &blank["cursor"], 8000)
        .unwrap());
    assert!(!store
        .set_context_projection(&head, &messages[..2], cursor, 8000)
        .unwrap());
    let mut swapped = messages.clone();
    swapped.swap(0, 2);
    assert!(!store
        .set_context_projection(&head, &swapped, cursor, 8000)
        .unwrap());
    assert!(store
        .set_context_projection(&head, &messages, cursor, 8000)
        .unwrap());
    let appended = store
        .append(&head, &[user("third task", "three"), answer("c")])
        .unwrap();
    assert!(store.provider_projection(&head, &json!({})).is_err());
    drop(store);
    let store = profile.open();
    let selected = store.provider_projection(&appended, &json!({})).unwrap();
    assert_eq!(selected["projection"], "text");
    assert_eq!(selected["source_message_count"], 6);
    assert_eq!(
        selected["cursor"],
        store.canonical_context(&appended).unwrap()["cursor"]
    );
    let rows = selected["messages"].as_array().unwrap();
    assert_eq!(rows[..3], messages);
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[3]["content"], "third task");
    assert_eq!(rows[4]["content"], "response");
    let saved = store.get_context_projection(sid).unwrap();
    assert_eq!(saved["coverage"], *cursor);
    assert!(store.clear_context_projection(sid, &saved).unwrap());
    assert!(!store.clear_context_projection(sid, &saved).unwrap());
    let fallback = store.provider_projection(&appended, &json!({})).unwrap();
    assert_eq!(fallback["projection"], "canonical");
    assert_eq!(
        fallback["messages"],
        Value::Array(store.provider_history(&appended).unwrap())
    );
}

#[test]
fn damaged_prefix_identity_digest_or_overlay_is_discarded_without_affecting_other_settings() {
    let profile = Profile::new();
    let store = profile.open();
    let head = store
        .append(
            &store.active().unwrap(),
            &[user("first", "one"), answer("a")],
        )
        .unwrap();
    let sid = &head.session_id;
    let route = json!({"mode":"cloud","provider":"p","model":"m"});
    store.set_model_route(sid, &route).unwrap();
    let canonical = store.canonical_context(&head).unwrap();
    let messages = [canonical["messages"][0].clone(), recap()];
    assert!(store
        .set_context_projection(&head, &messages, &canonical["cursor"], 8000)
        .unwrap());
    let saved = store.get_context_projection(sid).unwrap();
    drop(store);
    for key in [
        "branch_id",
        "conversation_id",
        "node_count",
        "prefix_sha256",
        "head_node_id",
        "overlay",
        "legacy",
    ] {
        let mut broken = saved.clone();
        match key {
            "node_count" => broken["coverage"][key] = true.into(),
            "overlay" => broken["messages"][0]["content"] = "wrong user".into(),
            "legacy" => broken["messages"][1]["variant1_compaction_revision"] = 1.into(),
            key => broken["coverage"][key] = "other".into(),
        }
        profile.db().execute("UPDATE conversation_session_state SET state_json=json_set(state_json,'$.context_projection',json(?))",
            [broken.to_string()]).unwrap();
        let store = profile.open();
        let selected = store.provider_projection(&head, &route).unwrap();
        assert_eq!(selected["projection"], "canonical", "{key}");
        assert_eq!(selected["messages"], canonical["messages"]);
        assert_eq!(store.get_context_projection(sid).unwrap(), json!({}));
        assert_eq!(store.model_route(sid).unwrap().unwrap(), route);
    }
}

#[test]
fn receipts_commit_with_the_answer_and_stop_coverage_never_drifts() {
    let profile = Profile::new();
    let store = profile.open();
    let waiting = store
        .append(&store.active().unwrap(), &[user("task", "one")])
        .unwrap();
    let sid = &waiting.session_id;
    let receipt = json!({"run_id":"first","status":"cancelled","settled":true,
        "wall_time_s":1.12399,"tool_sequence":["ipython","ipython"],"tool_results_by_status":{"OK":1},
        "tool_result_count":2,"llm_calls_by_category":{"agent":1,"private":10},
        "routes":["zed","abc","abc"],"prompt_tokens":15,"direct_usage":{"llm_calls":1,"private":"no"},
        "private":"not allowed"});
    assert!(store
        .complete_reply_with_receipt(&waiting, "one", &answer("wrong"), &receipt)
        .is_err());
    assert_eq!(store.head(sid).unwrap(), waiting);
    assert_eq!(store.get_last_run_receipt(sid).unwrap(), json!({}));
    drop(store);
    profile
        .db()
        .execute_batch(
            "CREATE TRIGGER rollback_receipt BEFORE INSERT ON conversation_session_state
         WHEN json_type(NEW.state_json,'$.last_run_receipt')='object'
         BEGIN SELECT RAISE(ABORT,'late receipt failure'); END;",
        )
        .unwrap();
    let store = profile.open();
    let rejected = store
        .complete_reply_with_receipt(&waiting, "one", &answer("first"), &receipt)
        .unwrap_err();
    assert!(
        rejected.to_string().contains("late receipt failure"),
        "{rejected}"
    );
    assert_eq!(store.head(sid).unwrap(), waiting);
    assert!(store
        .get_stopped_context_coverage(sid, "first")
        .unwrap()
        .is_none());
    assert_eq!(store.get_last_run_receipt(sid).unwrap(), json!({}));
    drop(store);
    profile
        .db()
        .execute_batch("DROP TRIGGER rollback_receipt")
        .unwrap();
    let store = profile.open();
    let delivered = store
        .complete_reply_with_receipt(&waiting, "one", &answer("first"), &receipt)
        .unwrap();
    let stopped = store.canonical_context(&delivered).unwrap()["cursor"].clone();
    assert_eq!(
        store.get_stopped_context_coverage(sid, "first").unwrap(),
        Some(stopped.clone())
    );
    assert_eq!(
        store.get_stopped_context_coverage(sid, "other").unwrap(),
        None
    );
    let saved = store.get_last_run_receipt(sid).unwrap();
    assert_eq!(saved["wall_time_s"], 1.124);
    assert_eq!(saved["routes"], json!(["abc", "zed"]));
    assert_eq!(saved["tool_calls_by_name"]["ipython"], 2);
    assert_eq!(saved["llm_calls"], 1);
    assert_eq!(saved["tool_results_by_status"]["ok"], 1);
    assert_eq!(saved["tool_result_status_distribution_truncated"], true);
    assert!(!saved.to_string().contains("private"));
    assert_eq!(store.get(sid).unwrap().unwrap()["last_run_receipt"], saved);
    let next = store
        .append(&delivered, &[user("continue", "two")])
        .unwrap();
    assert!(store.set_last_run_receipt(sid, &receipt, "first").unwrap());
    assert_eq!(
        store.get_stopped_context_coverage(sid, "first").unwrap(),
        Some(stopped.clone())
    );
    let final_head = store
        .complete_reply_with_receipt(
            &next,
            "two",
            &answer("second"),
            &json!({"run_id":"second","status":"ok","settled":true}),
        )
        .unwrap();
    drop(store);
    let store = profile.open();
    assert_eq!(store.head(sid).unwrap(), final_head);
    assert!(!store.set_last_run_receipt(sid, &receipt, "first").unwrap());
    assert_eq!(store.get_last_run_receipt(sid).unwrap()["run_id"], "second");
    assert_eq!(
        store.get_stopped_context_coverage(sid, "first").unwrap(),
        Some(stopped)
    );
    assert!(store
        .set_last_run_receipt(sid, &Value::Null, "second")
        .unwrap());
    assert_eq!(store.get_last_run_receipt(sid).unwrap(), json!({}));
    drop(store);
    let count = profile
        .db()
        .query_row(
            "SELECT count(*) FROM conversation_turn WHERE branch_id=? AND assistant_node_id<>''",
            params![waiting.branch_id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(count, 2);
}

#[test]
fn same_chat_context_can_read_pre_summary_sources_twice_without_expanding_the_projection() {
    let profile = Profile::new();
    let store = profile.open();
    let head = store
        .append(
            &store.active().unwrap(),
            &[
                user("first task", "u1"),
                json!({"role":"assistant","text":"canonical marker 17","run_id":"r1"}),
                user("next task", "u2"),
                answer("r2"),
            ],
        )
        .unwrap();
    let sid = &head.session_id;
    let original = store.canonical_context(&head).unwrap();
    let projection = vec![
        original["messages"][0].clone(),
        recap(),
        original["messages"][2].clone(),
    ];
    assert!(store
        .set_context_projection(&head, &projection, &original["cursor"], 8192)
        .unwrap());
    drop(store);
    for _ in 0..2 {
        let store = profile.open();
        let selected = store.provider_projection(&head, &Value::Null).unwrap();
        assert_eq!(selected["messages"], json!(projection));
        let capture = store
            .capture_context(sid, &json!({"action":"capture","chat_id":sid}))
            .unwrap();
        assert_eq!(capture["cursor"], original["cursor"]);
        let mut source = json!({"action":"source","chat_id":sid,"head":capture["cursor"],"node_id":capture["items"][1]["node_id"]});
        let raw = store.capture_context(sid, &source).unwrap();
        assert!(raw["content_json"]
            .as_str()
            .unwrap()
            .contains("canonical marker 17"));
        source["chat_id"] = "foreign".into();
        assert!(store.capture_context(sid, &source).is_err());
        assert_eq!(
            store.provider_projection(&head, &Value::Null).unwrap(),
            selected
        );
    }
}
