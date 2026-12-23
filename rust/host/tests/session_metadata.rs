use rusqlite::Connection;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;
use variant1_host::sessions::SessionStore;

struct Profile(TempDir);

impl Profile {
    fn new() -> Self {
        assert!(
            std::env::var_os("VARIANT1_CONVERSATION_DB").is_none(),
            "unset VARIANT1_CONVERSATION_DB before running the disposable-store tests"
        );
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
    fn project(&self) -> PathBuf {
        let path = self.0.path().join("project 東京 $UNCHANGED");
        fs::create_dir_all(&path).unwrap();
        path.canonicalize().unwrap()
    }
}

#[test]
fn metadata_is_shared_by_siblings_while_projects_models_and_annotations_are_local() {
    let profile = Profile::new();
    let project = profile.project();
    let store = profile.open();
    let head = store.active().unwrap();
    let head = store
        .append(
            &head,
            &[json!({"role":"assistant","text":"common","run_id":"base"})],
        )
        .unwrap();
    let sid = &head.session_id;
    store
        .set_model_route(sid, &json!({"mode":"cloud","provider":"p","model":"m"}))
        .unwrap();
    drop(store);
    let db = profile.db();
    db.execute("INSERT INTO conversation_branch(branch_id,conversation_id,name,head_node_id,parent_branch_id,
               runtime_chat_id,created_at,updated_at)
               SELECT 'sibling',conversation_id,'Sibling',head_node_id,branch_id,'other',1,1
               FROM conversation_branch WHERE runtime_chat_id=?", [sid]).unwrap();
    drop(db);
    let store = profile.open();
    let other = store.select("other").unwrap();
    store.rename("other", "   Shared  \n title ").unwrap();
    store.set_flag(sid, Some(true), Some(true)).unwrap();
    store.set_project_snapshot(sid, project.to_str()).unwrap();
    assert_eq!(store.list_session_metadata().unwrap().len(), 2);
    assert_eq!(
        store.get_session_metadata("other").unwrap().unwrap(),
        json!({"id":"other","title":"Shared title","archived":true,"project":null})
    );
    assert!(store
        .list()
        .unwrap()
        .iter()
        .all(|row| row["pinned"] == true && row["archived"] == true));
    assert_eq!(store.model_route("other").unwrap(), None);
    assert_eq!(store.get_project("other").unwrap(), None);
    assert!(store
        .save_last_assistant_annotation(
            "other",
            "base",
            Some(&json!([{"label":"branch only"}])),
            None
        )
        .unwrap());
    assert_eq!(
        store.get("other").unwrap().unwrap()["messages"][0]["steps"][0]["label"],
        "branch only"
    );
    assert!(store.get(sid).unwrap().unwrap()["messages"][0]
        .get("steps")
        .is_none());
    let changed = store
        .append(
            &other,
            &[json!({"role":"assistant","text":"after fork","run_id":"side"})],
        )
        .unwrap();
    assert!(!store
        .save_last_assistant_annotation(sid, "side", Some(&json!([{"label":"wrong"}])), None)
        .unwrap());
    assert_eq!(store.head(sid).unwrap(), head);
    assert_eq!(store.active().unwrap(), changed);
    store.set_flag("other", Some(false), None).unwrap();
    store.set_flag(sid, None, Some(false)).unwrap();
    assert!(store
        .list()
        .unwrap()
        .iter()
        .all(|row| row.get("pinned").is_none() && row.get("archived").is_none()));
    store.rename(sid, &"🌊".repeat(100)).unwrap();
    assert_eq!(store.list().unwrap()[0]["title"], "🌊".repeat(80));
    store.rename(sid, "  ").unwrap();
    assert_eq!(store.list().unwrap()[0]["title"], "New chat");
    assert!(store.rename("missing", "no").is_err());
    assert!(store.set_flag("missing", Some(true), None).is_err());
    assert_eq!(store.get_session_metadata("missing").unwrap(), None);
}

#[test]
fn project_revisions_survive_restart_stale_directories_and_explicit_clear() {
    let profile = Profile::new();
    let project = profile.project();
    let store = profile.open();
    let sid = store.active().unwrap().session_id;
    assert!(store.project_snapshot("missing").is_err());
    assert_eq!(SessionStore::validate_project(None).unwrap(), None);
    assert_eq!(
        store.project_snapshot(&sid).unwrap(),
        json!({"project":null,"project_revision":0})
    );
    assert_eq!(
        store.set_project_snapshot(&sid, None).unwrap(),
        json!({"project":null,"project_revision":0})
    );
    assert_eq!(
        store
            .set_project_snapshot(&sid, Some("relative"))
            .unwrap_err()
            .to_string(),
        "project_root_not_absolute"
    );
    let absent = project.join("missing");
    assert_eq!(
        store
            .set_project_snapshot(&sid, absent.to_str())
            .unwrap_err()
            .to_string(),
        "project_root_not_directory"
    );
    let first = store.set_project_snapshot(&sid, project.to_str()).unwrap();
    assert_eq!(
        SessionStore::validate_project(project.to_str())
            .unwrap()
            .unwrap(),
        first["project"]
    );
    assert_eq!(store.project_snapshot(&sid).unwrap(), first);
    assert_eq!(
        first,
        json!({"project":{"name":"project 東京 $UNCHANGED","root":project},"project_revision":1})
    );
    #[cfg(unix)]
    {
        let symlink = profile.0.path().join("project-link");
        std::os::unix::fs::symlink(&project, &symlink).unwrap();
        assert_eq!(
            store.set_project_snapshot(&sid, symlink.to_str()).unwrap(),
            first
        );
    }
    assert_eq!(
        store.set_project_snapshot(&sid, project.to_str()).unwrap(),
        first
    );
    store
        .set_model_route(&sid, &json!({"mode":"local","model":"existing"}))
        .unwrap();
    drop(store);
    fs::remove_dir(&project).unwrap();
    let store = profile.open();
    assert_eq!(
        store.project_snapshot(&sid).unwrap_err().to_string(),
        "project_root_unavailable"
    );
    assert_eq!(store.get_project(&sid).unwrap().unwrap(), first["project"]);
    assert_eq!(
        store.get_session_metadata(&sid).unwrap().unwrap()["project"],
        first["project"]
    );
    assert!(store.set_project_snapshot(&sid, project.to_str()).is_err());
    let cleared = json!({"project":null,"project_revision":2});
    assert_eq!(store.set_project_snapshot(&sid, None).unwrap(), cleared);
    assert_eq!(store.project_snapshot(&sid).unwrap(), cleared);
    assert_eq!(store.set_project_snapshot(&sid, Some("")).unwrap(), cleared);
    assert_eq!(store.list().unwrap()[0]["project_revision"], 2);
    assert_eq!(
        store.model_route(&sid).unwrap().unwrap()["model"],
        "existing"
    );
    assert!(store.get_project(&sid).unwrap().is_none());
    drop(store);
    let db = profile.db();
    assert_eq!(
        db.query_row("SELECT version FROM conversation_session_state", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap(),
        3
    );
}

#[test]
fn damaged_state_never_gets_overwritten_by_a_project_or_annotation() {
    let profile = Profile::new();
    let store = profile.open();
    let head = store.active().unwrap();
    store
        .append(
            &head,
            &[json!({"role":"assistant","text":"ok","run_id":"r"})],
        )
        .unwrap();
    let sid = &head.session_id;
    store
        .set_project_snapshot(sid, profile.project().to_str())
        .unwrap();
    drop(store);
    let db = profile.db();
    db.execute(
        "UPDATE conversation_session_state SET state_json='{\"project\":\"invalid\"}'",
        [],
    )
    .unwrap();
    drop(db);
    let store = profile.open();
    assert_eq!(
        store.get_project(sid).unwrap_err().to_string(),
        "project_binding_corrupt"
    );
    assert_eq!(
        store.project_snapshot(sid).unwrap_err().to_string(),
        "project_binding_corrupt"
    );
    assert_eq!(
        store.get_session_metadata(sid).unwrap().unwrap()["project"],
        Value::Null
    );
    drop(store);
    let db = profile.db();
    db.execute("UPDATE conversation_session_state SET state_json='{'", [])
        .unwrap();
    drop(db);
    let store = profile.open();
    assert_eq!(store.get_project(sid).unwrap(), None);
    assert!(store.project_snapshot(sid).is_err());
    assert!(store.set_project_snapshot(sid, None).is_err());
    assert!(store
        .save_last_assistant_annotation(sid, "r", Some(&json!([])), None)
        .is_err());
    drop(store);
    assert_eq!(
        profile
            .db()
            .query_row(
                "SELECT state_json FROM conversation_session_state",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "{"
    );
}

#[test]
fn correlated_annotations_are_bounded_filter_display_fields_and_leave_history_immutable() {
    let profile = Profile::new();
    let store = profile.open();
    let head = store.active().unwrap();
    let head = store
        .append(
            &head,
            &[
                json!({"role":"assistant","text":"first","run_id":"early"}),
                json!({"role":"assistant","text":"last","run_id":"latest"}),
            ],
        )
        .unwrap();
    let sid = &head.session_id;
    let history = store.provider_history(&head).unwrap();
    let marker = "synthetic_private_marker";
    let mut rows: Vec<_> = (0..51)
        .map(|i| json!({"id":i.to_string(),"label":"read"}))
        .collect();
    rows.push(
        json!({"id":"end","kind":"tool","label":"Inspect","status":"running","callId":"c-one",
        "argsPreview":format!(r#"{{"password":"{marker}"}}"#),"durationMs":125,"admissionMs":4,
        "resultPreview":format!("Bearer {marker}"), "detail":"🌿".repeat(700), "private":marker,
        "evidence":[{"kind":"file","value":"safe.txt"},{"kind":"invalid","value":marker}]}),
    );
    let receipt = json!({"model":"m","route":"cloud","prompt_tokens":50,"private":marker});
    assert!(store
        .save_last_assistant_annotation(sid, "early", Some(&json!(rows)), Some(&receipt))
        .unwrap());
    assert!(!store
        .save_last_assistant_annotation(sid, "missing", Some(&json!([])), None)
        .unwrap());
    let session = store.get(sid).unwrap().unwrap();
    let first = &session["messages"][0];
    let steps = first["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 48);
    assert_eq!(steps[0]["omitted_before"], 4);
    let last = steps.last().unwrap();
    assert_eq!(last["status"], "interrupted");
    assert_eq!(last["call_id"], "c-one");
    assert_eq!(last["duration_ms"], 125);
    assert_eq!(last["admission_ms"], 4);
    assert_eq!(last["evidence"].as_array().unwrap().len(), 1);
    assert_eq!(last["detail"].as_str().unwrap().chars().count(), 400);
    assert_eq!(first["receipt"]["promptTokens"], 50);
    assert!(session["messages"][1].get("steps").is_none());
    assert!(!session.to_string().contains(marker));
    assert_eq!(store.provider_history(&head).unwrap(), history);
    drop(store);
    let db = profile.db();
    let state: String = db
        .query_row(
            "SELECT state_json FROM conversation_session_state",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!state.contains(marker));
    drop(db);
    let store = profile.open();
    assert!(store
        .save_last_assistant_annotation(sid, "early", Some(&json!([])), Some(&json!({})))
        .unwrap());
    let cleared = store.get(sid).unwrap().unwrap();
    assert!(cleared["messages"][0].get("receipt").is_none());
    assert!(cleared["messages"][0].get("steps").is_none());
}

#[test]
fn provider_summaries_pair_only_identical_dual_source_echoes_on_the_same_segment() {
    let profile = Profile::new();
    let store = profile.open();
    let head = store.active().unwrap();
    let thought = |id: &str, source: &str, segment: i64, detail: &str| {
        json!({"id":id,"label":"Inspecting",
        "kind":"thinking","status":"done","source":source,"segment":segment,"detail":detail})
    };
    let message = json!({"role":"assistant","text":"answer","run_id":"r","provider_summaries":[
        thought("a","provider_reasoning",1,"same"),
        thought("b","provider_summary",1,"same"),
        thought("c","provider_summary",1,"distinct"),
        thought("d","provider_summary",2,"same"),
    ]});
    store.append(&head, &[message]).unwrap();
    let session = store.get(&head.session_id).unwrap().unwrap();
    let ids: Vec<_> = session["messages"][0]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| &s["id"])
        .collect();
    assert_eq!(ids, ["a", "c", "d"]);
}
