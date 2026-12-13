use super::*;
use std::{fs, process::Command};

const PYTHON: &str = r#"
import json, pathlib, sys
sys.path.insert(0,sys.argv[1])
from agent_engine.sqlite_snapshot_store import SQLiteRunSnapshotStore
from agent_engine.state import new_run_state
from external_context import _visible_messages
root=pathlib.Path.cwd()
store=SQLiteRunSnapshotStore(str(root / 'agent' / 'snapshots.sqlite3'))
owner='reader'
state=new_run_state(source='chat',title='private title',goal='private intent',thread_id='first',run_id='run',
                    work_scope={'chat_id':owner})
state['chat_id']=owner
state['messages']=[
  {'role':'system','content':'private system'},
  {'role':'user','content':[{'type':'input_text','text':'🌱 once'},{'type':'input_image','image_url':'private image'}]},
  {'role':'assistant','reasoning':'private thoughts','content':[
    {'type':'text','text':'visible'},{'type':'reasoning','text':'private reasoning'},{'type':'output_text','text':'twice'}],
   'tool_calls':[{'id':'c1','function':{'name':'ipython','arguments':'{"code":"1+1"}'},'private':'private key'}]},
  {'role':'tool','tool_call_id':'c1','is_error':False,'content':{'type':'text','text':'2'}},
  {'role':'assistant','content':{'type':'thinking','thinking':'private signature'}},
]
def commit(state,seq=None):
    return store.commit_boundary_sync(state,completed_node='init',next_node='prepare',expected_head_sequence=seq)
first=commit(state)
result={'expanded':json.dumps(_visible_messages(store.load_cursor_sync(first).state['messages']),ensure_ascii=False)}
other=new_run_state(source='chat',title='other',goal='other',thread_id='unrelated',run_id='other')
other['chat_id']='not-reader'
other['messages']=[{'role':'user','content':'foreign content'}]
commit(other)
state['messages']=[{'role':'user','content':'later replacement'}]
second=commit(state,first.sequence)
child=new_run_state(source='subagent',title='worker',goal='projection',thread_id='second',run_id='worker')
child['chat_id']=owner
child['messages']=[{'role':'assistant','content':'worker evidence'}]
commit(child)
if sys.argv[2]=='indexed':
    bound=store.context_boundary_sync(owner)
    page=store.context_commit_page_sync(owner,through_ordinal=bound['through_ordinal'])
else:
    page=store.context_cursors_sync(owner)
    bound=dict(through_ordinal=len(page),epoch=0)
result['boundary']=bound
result['metadata']=[json.dumps({k:v for k,v in row.items() if k not in ('ordinal','is_head')},ensure_ascii=False) for row in page]
result['latest']=second.snapshot_id
print(json.dumps(result,ensure_ascii=False))
"#;

fn python_store(root: &Path, indexed: bool) -> Result<Option<Value>> {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let backend = app.join("backend");
    let python = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    if !python.is_file() {
        eprintln!(
            "Skipping native snapshot differential without the configured Python environment"
        );
        return Ok(None);
    }
    fs::create_dir_all(root.join("agent"))?;
    let mut cmd = Command::new(python);
    cmd.env_clear()
        .current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("VARIANT1_DATA_DIR", root)
        .env("VARIANT1_AGENT_SNAPSHOT_DIR", root.join("agent"))
        .args(["-I", "-B", "-X", "utf8", "-c", PYTHON])
        .arg(backend)
        .arg(if indexed { "indexed" } else { "fallback" });
    for name in ["SystemRoot", "PATH", "TMPDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    let output = cmd.output()?;
    ensure!(
        output.status.success(),
        "Python test fixture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(Some(serde_json::from_slice(&output.stdout)?))
}

fn stage() -> Result<Connection> {
    let db = Connection::open_in_memory()?;
    store::prepare(&db)?;
    Ok(db)
}

fn records(db: &Connection) -> Result<Vec<(Value, String)>> {
    let mut query = db.prepare(
        "SELECT descriptor,search_text FROM staged JOIN staged_text USING(text_key)
        WHERE kind='snapshot' ORDER BY ordinal",
    )?;
    let mut rows = query.query([])?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        records.push((
            serde_json::from_str(row.get_ref(0)?.as_str()?)?,
            row.get(1)?,
        ));
    }
    Ok(records)
}

#[test]
fn missing_or_cancelled_snapshots_create_no_files() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = stage()?;
    let cancel = Cancellation::default();
    let watermarks = capture(root.path(), "reader", &db, &cancel)?;
    assert!(watermarks["native_commits"].is_null());
    assert_eq!(watermarks["snapshot_head_count"], 0);
    assert!(records(&db)?.is_empty());
    assert_eq!(fs::read_dir(root.path())?.count(), 0);
    cancel.cancel();
    assert!(capture(root.path(), "reader", &db, &cancel).is_err());
    assert_eq!(fs::read_dir(root.path())?.count(), 0);
    Ok(())
}

#[test]
fn python_snapshot_history_matches_metadata_and_visible_expansion_without_writes() -> Result<()> {
    for indexed in [false, true] {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("snapshot fixture # 100%");
        let Some(expected) = python_store(&root, indexed)? else {
            return Ok(());
        };
        let file = root.join("agent").join(NAME);
        let bytes = fs::read(&file)?;
        let entries = fs::read_dir(root.join("agent"))?.count();
        let db = stage()?;
        let watermarks = capture(&root, "reader", &db, &Cancellation::default())?;
        assert_eq!(watermarks["native_commits"], expected["boundary"]);
        assert_eq!(
            watermarks["snapshot_heads"]["first"]["snapshot_id"],
            expected["latest"]
        );
        assert_eq!(watermarks["snapshot_heads"]["first"]["sequence"], 2);
        assert_eq!(watermarks["snapshot_head_count"], 2);
        assert_eq!(watermarks["snapshot_heads_complete"], true);
        let rows = records(&db)?;
        assert_eq!(rows.len(), 3);
        for (index, (descriptor, text)) in rows.iter().enumerate() {
            assert_eq!(text, expected["metadata"][index].as_str().unwrap());
            assert!(!text.contains("visible") && !text.contains("private"));
            assert_eq!(descriptor["source_chat_id"], "reader");
        }
        let first = &rows[0].0;
        let result = expand(&root, "reader", first)?;
        assert_eq!(result, expected["expanded"]);
        assert!(!result.contains("private"));
        let mut legacy = first.clone();
        legacy.as_object_mut().unwrap().remove("sha256");
        assert_eq!(expand(&root, "reader", &legacy)?, result);
        assert!(expand(&root, "not-reader", first).is_err());
        for key in [
            "source_id",
            "snapshot_id",
            "thread_id",
            "run_id",
            "sha256",
            "source_chat_id",
        ] {
            let mut altered = first.clone();
            altered[key] = "other".into();
            assert!(expand(&root, "reader", &altered).is_err());
        }
        assert!(expand(&root, "reader", &rows[2].0)?.contains("worker evidence"));
        assert_eq!(fs::read(&file)?, bytes);
        assert_eq!(fs::read_dir(root.join("agent"))?.count(), entries);
    }
    Ok(())
}

#[test]
fn live_wal_changes_and_captured_owner_cursor_and_blob_corruption_fail_closed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let Some(_) = python_store(root, true)? else {
        return Ok(());
    };
    let path = root.join("agent").join(NAME);
    let staged = stage()?;
    capture(root, "reader", &staged, &Cancellation::default())?;
    let descriptor = &records(&staged)?[0].0;
    let db = Connection::open(path)?;
    db.execute_batch("PRAGMA journal_mode=WAL; UPDATE agent_threads SET chat_id='other' WHERE thread_id='first';")?;
    assert!(expand(root, "reader", descriptor).is_err());
    let moved = stage()?;
    let watermarks = capture(root, "reader", &moved, &Cancellation::default())?;
    assert_eq!(watermarks["snapshot_head_count"], 1);
    assert_eq!(records(&moved)?[0].0["thread_id"], "second");
    db.execute_batch("UPDATE agent_threads SET chat_id='reader' WHERE thread_id='first'")?;
    assert!(expand(root, "reader", descriptor)?.contains("visible"));
    for clause in [
        "codec_version='unknown'",
        "privacy_revision=2",
        "payload_sha256='changed'",
        "state_blob=CAST(state_blob||x'00' AS BLOB)",
        "state_blob=substr(state_blob,1,length(state_blob)-1)",
    ] {
        let original:(String,i64,String,Vec<u8>)=db.query_row("SELECT codec_version,privacy_revision,payload_sha256,state_blob FROM agent_snapshots WHERE thread_id='first' AND seq=1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
        db.execute(
            &format!("UPDATE agent_snapshots SET {clause} WHERE thread_id='first' AND seq=1"),
            [],
        )?;
        assert!(expand(root, "reader", descriptor).is_err(), "{clause}");
        db.execute("UPDATE agent_snapshots SET codec_version=?,privacy_revision=?,payload_sha256=?,state_blob=? WHERE thread_id='first' AND seq=1",
            params![original.0,original.1,original.2,original.3])?;
    }
    db.execute_batch("UPDATE agent_threads SET tombstoned_at=1 WHERE thread_id='first';")?;
    assert!(expand(root, "reader", descriptor).is_err());
    Ok(())
}
