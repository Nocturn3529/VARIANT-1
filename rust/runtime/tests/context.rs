use anyhow::{ensure, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, watch};
use variant1_runtime::{
    bridge::Cancellation,
    broker::{ToolRegistry, ToolRuntime},
    context::{SessionContext, Snapshot},
    kernel::{CellRequest, KernelConfig, KernelManager},
};

const CHAT: &str = "fixture";
const SOURCE: &str = "🌏 Straße Δelta repeated";
fn app() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}
fn setup(root: &Path) -> Result<KernelManager> {
    KernelManager::open(KernelConfig::packaged(
        &std::env::current_exe()?,
        root,
        "view-fixture",
    )?)
}

#[derive(Clone)]
struct State {
    count: usize,
    changed: bool,
    invalid: bool,
    revoked: bool,
    fail_publish: bool,
    auth: usize,
}
fn snapshot(count: usize) -> (Arc<Mutex<State>>, Snapshot) {
    let state = Arc::new(Mutex::new(State {
        count,
        changed: false,
        invalid: false,
        revoked: false,
        fail_publish: false,
        auth: 0,
    }));
    let other = state.clone();
    let reader: Snapshot = Arc::new(move |req| {
        let mut state = other.lock().unwrap();
        let chat = req["chat_id"].as_str().unwrap();
        let child = req["child_id"].as_str().unwrap();
        let owner = if child.is_empty() {
            chat
        } else {
            ensure!(
                chat == CHAT && child == "one" && !state.revoked,
                "revoked child"
            );
            "childchat_1"
        };
        if req["surface"] == "kernel" {
            ensure!(
                req["generation"] == 1
                    && req["scope"]["chat_id"] == chat
                    && req["origin"]["nested_call_id"].is_string()
                    && req["run_id"] == "turn"
            );
        } else {
            ensure!(req["surface"] == "websocket" && req["request_id"] == "request")
        }
        ensure!(req.get("source_chat_id").is_none_or(|v| v == owner));
        let mut cursor = json!({"conversation_id":format!("conversation-{owner}"),"branch_id":"branch","node_count":state.count,
            "head_node_id":format!("node-{}",state.count.saturating_sub(1)),"prefix_sha256":"1".repeat(64)});
        if req["action"] == "authorize" {
            state.auth += 1;
            ensure!(
                !state.fail_publish || state.auth < 2,
                "authority lost before publication"
            );
        } else if !req["head"].is_null() {
            cursor = req["head"].clone();
        }
        let mut result =
            json!({"chat_id":chat,"source_chat_id":owner,"child_id":child,"cursor":cursor});
        let content = |i: usize| match i {
            0 => json!(if state.changed { "updated" } else { SOURCE }),
            1 => {
                json!([{"type":"text","text":"visible Δelta"},{"type":"image","text":"hidden binary"}])
            }
            _ => json!(format!("entry-{owner}-{i}")),
        };
        if req["action"] == "source" {
            let node = req["node_id"].as_str().unwrap();
            result["content_json"] = content(node[5..].parse()?).to_string().into();
            result["node_id"] = node.into();
        } else if req["action"] == "capture" {
            let after = req["after"].as_u64().unwrap() as usize;
            if after > 0 && state.invalid {
                result["cursor"]["prefix_sha256"] = "2".repeat(64).into();
            }
            let next = (after + req["limit"].as_u64().unwrap() as usize).min(state.count);
            result["items"]=Value::Array((after..next).map(|i|json!({"node_id":format!("node-{i}"),"role":"user","run_id":"r","turn_id":"t","created_at":1.0,"content_json":content(i).to_string()})).collect());
            result["has_more"] = (next < state.count).into();
            result["next_cursor"] = next.into();
        }
        Ok(result)
    });
    (state, reader)
}
fn op(
    ctx: &SessionContext,
    chat: &str,
    action: &str,
    view: &str,
    mut params: Value,
) -> Result<Value> {
    params["operation"] = action.into();
    params["chat_id"] = chat.into();
    params["request_id"] = "request".into();
    params["view_id"] = view.into();
    ctx.operate(chat, &params, &Cancellation::default())
}

#[tokio::test]
async fn immutable_scoped_prefix_unicode_paging_dedup_and_integrity() -> Result<()> {
    let root = tempfile::tempdir()?;
    let manager = setup(root.path())?;
    let data = root.path().join("data");
    let (state, callback) = snapshot(102);
    let ctx = SessionContext::open(&data, &manager, callback.clone())?;
    assert!(SessionContext::open(root.path(), &manager, callback.clone()).is_err());
    let capture = op(&ctx, CHAT, "capture", "", json!({}))?;
    assert_eq!(capture["status"]["counts"], json!({"message":102}));
    let view = capture["view_id"].as_str().unwrap();
    let read = |args| op(&ctx, CHAT, "read", view, args);
    assert_eq!(read(json!({"limit":1}))?["next_cursor"], 1);
    assert_eq!(read(json!({"cursor":101}))?["items"][0]["ordinal"], 101);
    assert_eq!(
        read(json!({"around":"message:node-101","before":1}))?["items"][0]["ordinal"],
        100
    );
    for invalid in [
        json!({"cursor":0,"after":0}),
        json!({"cursor":null}),
        json!({"after":false}),
        json!({"limit":201}),
        json!({"around":"message:node-102"}),
    ] {
        assert!(read(invalid).is_err())
    }
    let search = |args| op(&ctx, CHAT, "search", view, args);
    assert_eq!(
        search(json!({"query":"STRASSE"}))?["items"][0]["match_offset"],
        2
    );
    let hits = search(json!({"query":"δELTA","limit":1}))?;
    assert_eq!(hits["items"][0]["match_offset"], 9);
    assert_eq!(hits["next_cursor"], 1);
    assert_eq!(
        search(json!({"cursor":1,"query":"ΔELTA"}))?["items"][0]["ordinal"],
        1
    );
    assert_eq!(search(json!({"query":"hidden"}))?["items"], json!([]));
    assert!(search(json!({"query":"  "})).is_err());
    let expanded = op(
        &ctx,
        CHAT,
        "expand",
        view,
        json!({"source_id":"message:node-0","offset":2,"max_chars":6}),
    )?;
    assert_eq!(expanded["text"], "Straße");
    assert_eq!(expanded["next_offset"], 8);
    assert!(op(&ctx, "other", "read", view, json!({})).is_err());
    state.lock().unwrap().count = 103;
    let next = op(&ctx, CHAT, "refresh", view, json!({}))?;
    assert_eq!(next["status"]["counts"]["message"], 103);
    assert_eq!(read(json!({"after":102}))?["items"], json!([]));
    let db = Connection::open(data.join("session-context.sqlite3"))?;
    for (table, n) in [
        ("context_view", 2),
        ("context_record", 103),
        ("context_text", 103),
        ("context_stream", 1),
        ("context_member", 103),
    ] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                .get::<_, usize>(0))?,
            n
        );
    }
    let first = op(&ctx, CHAT, "views", "", json!({"limit":1}))?;
    assert_eq!(first["items"][0]["view_id"], next["view_id"]);
    let cursor = &first["next_cursor"];
    assert_eq!(
        op(&ctx, CHAT, "views", "", json!({"after":cursor}))?["items"][0]["view_id"],
        view
    );
    assert!(op(&ctx, "other", "views", "", json!({"after":cursor})).is_err());
    state.lock().unwrap().changed = true;
    assert!(op(
        &ctx,
        CHAT,
        "expand",
        view,
        json!({"source_id":"message:node-0"})
    )
    .is_err());
    let fork = op(&ctx, CHAT, "capture", "", json!({}))?;
    assert_eq!(
        op(
            &ctx,
            CHAT,
            "read",
            fork["view_id"].as_str().unwrap(),
            json!({"limit":1})
        )?["items"][0]["preview"],
        "updated"
    );
    assert_eq!(read(json!({"limit":1}))?["items"][0]["preview"], SOURCE);
    assert_eq!(
        db.query_row("SELECT count(*) FROM context_stream", [], |row| row
            .get::<_, usize>(0))?,
        2
    );
    manager.shutdown().await?;
    assert!(read(json!({})).is_err());
    let reopened = setup(root.path())?;
    let ctx = SessionContext::open(&data, &reopened, callback)?;
    assert_eq!(
        op(&ctx, CHAT, "status", view, json!({}))?["counts"]["message"],
        102
    );
    ctx.delete_chat(CHAT)?;
    ctx.delete_chat(CHAT)?;
    assert!(op(&ctx, CHAT, "capture", "", json!({})).is_err());
    assert!(op(&ctx, CHAT, "read", view, json!({})).is_err());
    assert_eq!(
        db.query_row("SELECT count(*) FROM context_text", [], |row| row
            .get::<_, usize>(0))?,
        0
    );
    reopened.shutdown().await
}

#[tokio::test]
async fn capture_is_atomic_and_cannot_cross_child_or_owner_boundaries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let manager = setup(root.path())?;
    let data = root.path().join("data");
    let (state, callback) = snapshot(101);
    let ctx = SessionContext::open(&data, &manager, callback)?;
    for caller in ["worker:automation:task", "childchat_1"] {
        assert!(op(&ctx, caller, "capture", "", json!({})).is_err())
    }
    state.lock().unwrap().invalid = true;
    assert!(op(&ctx, CHAT, "capture", "", json!({})).is_err());
    {
        let mut guard = state.lock().unwrap();
        guard.invalid = false;
        guard.fail_publish = true;
    }
    assert!(op(&ctx, CHAT, "capture", "", json!({})).is_err());
    state.lock().unwrap().fail_publish = false;
    let cancel = Cancellation::default();
    cancel.cancel();
    assert!(ctx
        .operate(
            CHAT,
            &json!({"chat_id":CHAT,"request_id":"request","operation":"capture"}),
            &cancel
        )
        .is_err());
    let db = Connection::open(data.join("session-context.sqlite3"))?;
    for table in [
        "context_view",
        "context_text",
        "context_member",
        "context_record",
    ] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, usize>(0))?,
            0
        );
    }
    let child = op(&ctx, CHAT, "capture", "", json!({"child_id":"one"}))?;
    let key = child["view_id"].as_str().unwrap();
    assert_eq!(
        child["status"]["watermarks"]["source_chat_id"],
        "childchat_1"
    );
    assert_eq!(op(&ctx, CHAT, "views", "", json!({}))?["items"], json!([]));
    assert!(op(&ctx, CHAT, "read", key, json!({"child_id":"two"})).is_err());
    assert!(op(&ctx, "other", "capture", "", json!({"child_id":"one"})).is_err());
    state.lock().unwrap().revoked = true;
    assert!(op(&ctx, CHAT, "refresh", key, json!({})).is_err());
    assert!(op(&ctx, CHAT, "read", key, json!({})).is_err());
    ctx.delete_chat("childchat_1")?;
    state.lock().unwrap().revoked = false;
    assert!(op(&ctx, CHAT, "capture", "", json!({"child_id":"one"})).is_err());
    assert!(op(&ctx, CHAT, "status", key, json!({})).is_err());
    manager.shutdown().await
}

async fn interpret(root: &Path, config: KernelConfig) -> Result<()> {
    let manager = KernelManager::open(config)?;
    let (_, snapshot) = snapshot(3);
    let ctx = SessionContext::open(&root.join("data"), &manager, snapshot)?;
    let mut registry = ToolRegistry::default();
    ctx.register(&mut registry)?;
    let tools = ToolRuntime::with_registry(root, "view-fixture", &manager, registry)?;
    let execute = async |key: &str, code: &str| -> Result<()> {
        let mut request = CellRequest {
            chat_id: CHAT.into(),
            run_id: "turn".into(),
            generation: manager.generation(CHAT)?,
            outer_tool_call_id: format!("outer-{key}"),
            execution_id: key.into(),
            code: code.into(),
            cwd: root.to_path_buf(),
            namespace: json!({}),
            timeout: Some(Duration::from_secs(15)),
        };
        let handle = tools.prepare(&mut request, "build")?;
        let (_keep, rx) = watch::channel(false);
        let (progress, _events) = mpsc::channel(32);
        let reply = manager.execute(request, handle, rx, progress).await?;
        ensure!(reply.status == "ok", "{}", reply.to_dict());
        Ok(())
    };
    let trial = async {
        execute(
            "first",
            "history_marker='retained 🌐'\nprint(history_marker)",
        )
        .await?;
        execute(
            "second",
            r#"
v=session.context()
bound=v.status()
assert bound['counts']=={'message':3,'cell':1},bound
assert v.read(limit=1)['items'][0]['preview']=='🌏 Straße Δelta repeated'
assert v.read(cursor=2)['items'][0]['ordinal']==2
assert v.search(query='STRASSE')['items'][0]['match_offset']==2
hit=v.search(query='history_marker',kind='cell')['items'][0]
assert hit['source_id']=='cell:first'
assert "history_marker" in v.expand(source_id=hit['source_id'],part='source')['text']
assert 'retained 🌐' in v.expand(source_id=hit['source_id'],part='text')['text']
assert v.expand(source_id='message:node-0',offset=2,max_chars=6)['text']=='Straße'
"#,
        )
        .await?;
        execute(
            "third",
            r#"
view_id=bound['view_id']
assert session.context(view_id=view_id).status()==bound
assert v.refresh().status()['counts']['cell']==2
assert v.status()==bound
try:
    v.expand(source_id="cell:second")
except Exception:
    pass
else:
    raise AssertionError("frozen view included a later result")
"#,
        )
        .await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    manager.shutdown().await?;
    tools.shutdown()?;
    trial
}

#[tokio::test]
async fn real_session_context_handle_reads_only_committed_cells() -> Result<()> {
    let root = tempfile::tempdir()?;
    let app = app();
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
    interpret(
        root.path(),
        KernelConfig::source(&app, root.path(), "view-fixture")?,
    )
    .await
}

#[tokio::test]
#[ignore = "requires an explicitly supplied relocated frozen CPython worker"]
async fn packaged_context_fixture_uses_the_same_boundary() -> Result<()> {
    let root = tempfile::tempdir()?;
    let worker = std::env::var_os("VARIANT1_RUST_TEST_WORKER").unwrap();
    interpret(
        root.path(),
        KernelConfig::packaged(Path::new(&worker), root.path(), "view-fixture")?,
    )
    .await
}

fn python_context(profile: &Path, script: &str, id: &str) -> Result<Value> {
    let backend = app().join("backend");
    let python = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    let result=std::process::Command::new(python)
        .args(["-I","-B","-c"]).arg(format!(r#"
import sys, json
from pathlib import Path
from types import SimpleNamespace as NS
sys.path.insert(0,sys.argv[1])
from external_context import SessionContextService
chat='fixture'
text='🌏 Straße Δelta repeated'
content=json.dumps(text,ensure_ascii=False)
class Sessions:
    def has_session(self, sid):
        return sid==chat
    def context_head(self,sid):
        return dict(conversation_id='conversation-fixture',branch_id='branch',head_node_id='node-0')
    def context_nodes(self,sid,conversation,ids):
        return [dict(role='user',parents=[],content_json=content,created_at=1.0,metadata_json='{{}}')]
    def context_source_record(self,sid,conversation,node):
        return dict(content_json=content)
ledger=NS(tail=lambda *a,**k:[])
ctx=SessionContextService(database_path=str(Path('data/session-context.sqlite3').resolve()),
    sessions=Sessions(),kernel=NS(cell_ledger=ledger),artifacts=None,runtimes=NS())
key=sys.argv[2]
{script}
"#)).arg(backend).arg(id).env("VARIANT1_DATA_DIR",profile).current_dir(profile).output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(serde_json::from_slice(&result.stdout)?)
}

#[tokio::test]
#[ignore = "requires backend Python virtual environment"]
async fn python_and_rust_cross_open_with_existing_search_triggers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let legacy = python_context(root.path(), "print(json.dumps(ctx.capture(chat)))", "")?;
    let manager = setup(root.path())?;
    let data = root.path().join("data");
    let (_, reader) = snapshot(4);
    let ctx = SessionContext::open(&data, &manager, reader)?;
    let legacy = legacy.as_str().unwrap();
    assert_eq!(
        op(&ctx, CHAT, "read", legacy, json!({}))?["items"][0]["preview"],
        SOURCE
    );
    assert_eq!(
        op(
            &ctx,
            CHAT,
            "expand",
            legacy,
            json!({"source_id":"message:node-0"})
        )?["text"],
        SOURCE
    );
    let fresh = op(&ctx, CHAT, "capture", "", json!({}))?;
    let view = fresh["view_id"].as_str().unwrap();
    let reply = python_context(
        root.path(),
        r#"
assert ctx.expand(chat,key,source_id='message:node-0')['text']==text
assert ctx.search(chat,key,query='entry-fixture-2')['items'][0]['ordinal']==2
assert ctx.search(chat,key,query='straße')['items'][0]['match_offset']==2
assert ctx.search(chat,key,query='δELTA')['items'][1]['ordinal']==1
assert len(ctx.list_views(chat)['items'])==2
print(json.dumps(ctx.status(chat,key)['counts']))
"#,
        view,
    )?;
    assert_eq!(reply, json!({"message":4}));
    ctx.delete_chat(CHAT)?;
    assert_eq!(
        python_context(
            root.path(),
            "print(json.dumps(ctx.list_views(chat)['items']))",
            ""
        )?,
        json!([])
    );
    manager.shutdown().await
}

#[tokio::test]
async fn pre_index_rows_upgrade_without_rewriting_source_or_reopening_live_context() -> Result<()> {
    let root = tempfile::tempdir()?;
    let manager = setup(root.path())?;
    let data = root.path().join("data");
    let db = Connection::open(data.join("session-context.sqlite3"))?;
    db.execute_batch("CREATE TABLE context_view(view_id TEXT PRIMARY KEY,chat_id TEXT NOT NULL,watermarks_json TEXT NOT NULL,created_at REAL NOT NULL);")?;
    db.execute_batch(include_str!("../src/context/base.sql"))?;
    db.execute_batch("INSERT INTO context_view VALUES('v','fixture','{}',1.0);
    INSERT INTO context_text VALUES('k','retained','retained');
    INSERT INTO context_source VALUES('v',0,'message:old','message','{\"kind\":\"message\",\"source_id\":\"message:old\"}','k')")?;
    let (_, reader) = snapshot(0);
    let ctx = SessionContext::open(&data, &manager, reader)?;
    assert_eq!(
        op(&ctx, CHAT, "read", "v", json!({}))?["items"][0]["preview"],
        "retained"
    );
    assert!(op(
        &ctx,
        CHAT,
        "expand",
        "v",
        json!({"source_id":"message:old"})
    )
    .is_err());
    assert_eq!(
        db.query_row("SELECT count(*) FROM context_source", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    manager.shutdown().await
}

#[cfg(unix)]
#[tokio::test]
async fn linked_context_storage_never_opens() -> Result<()> {
    let root = tempfile::tempdir()?;
    let manager = setup(root.path())?;
    let data = root.path().join("data");
    let target = root.path().join("external");
    std::fs::write(&target, b"untouched")?;
    let (_, reader) = snapshot(0);
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let alias = data.join(format!("session-context.sqlite3{suffix}"));
        std::os::unix::fs::symlink(&target, &alias)?;
        assert!(SessionContext::open(&data, &manager, reader.clone()).is_err());
        std::fs::remove_file(&alias)?;
        std::fs::hard_link(&target, &alias)?;
        assert!(SessionContext::open(&data, &manager, reader.clone()).is_err());
        std::fs::remove_file(&alias)?;
    }
    assert_eq!(std::fs::read(target)?, b"untouched");
    manager.shutdown().await
}

#[tokio::test]
async fn operator_exports_are_owner_checked_atomically_published_and_digest_verified() -> Result<()>
{
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir()?;
    let manager = setup(root.path())?;
    let data = root.path().join("data");
    let export = tempfile::tempdir()?;
    let (state, reader) = snapshot(4);
    let ctx = SessionContext::open(&data, &manager, reader)?;
    let saved = op(&ctx, CHAT, "capture", "", json!({}))?;
    let view = saved["view_id"].as_str().unwrap();
    let path = export.path().join("saved Δ.jsonl");
    let write = |params| op(&ctx, CHAT, "export", view, params);
    let receipt = write(json!({"path":path}))?;
    let raw = std::fs::read(&path)?;
    assert_eq!(receipt["sha256"], format!("{:x}", Sha256::digest(&raw)));
    assert_eq!(receipt["bytes"], raw.len());
    assert_eq!(receipt["source_count"], 4);
    let lines = std::str::from_utf8(&raw)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    assert_eq!(lines[0]["type"], "view");
    assert_eq!(lines[2]["text"], SOURCE);
    assert_eq!(lines.last().unwrap()["type"], "complete");
    for args in [
        json!({"path":path}),
        json!({"path":path,"overwrite":"false"}),
        json!({"path":"relative"}),
        json!({"path":path,"format":"exe","overwrite":true}),
        json!({"path":data.join("session-context.sqlite3"),"overwrite":true}),
    ] {
        assert!(write(args).is_err());
    }
    let replace = json!({"path":path,"format":"markdown","overwrite":true});
    assert!(op(&ctx, "other", "export", view, replace.clone()).is_err());
    state.lock().unwrap().changed = true;
    assert!(write(replace.clone()).is_err());
    assert_eq!(std::fs::read(&path)?, raw);
    assert_eq!(std::fs::read_dir(export.path())?.count(), 1);
    state.lock().unwrap().changed = false;
    let receipt = write(replace)?;
    let md = std::fs::read_to_string(&path)?;
    assert_eq!(
        receipt["sha256"],
        format!("{:x}", Sha256::digest(md.as_bytes()))
    );
    assert_eq!(receipt["bytes"], md.len());
    assert!(md.starts_with("# External session context") && md.contains(SOURCE));
    manager.shutdown().await
}

#[tokio::test]
async fn operator_export_cancellation_during_source_read_leaves_destination_intact() -> Result<()> {
    let root = tempfile::tempdir()?;
    let manager = setup(root.path())?;
    let data = root.path().join("data");
    let export = tempfile::tempdir()?;
    let path = export.path().join("original");
    std::fs::write(&path, "original")?;
    let (_, reader) = snapshot(4);
    let cancel = Cancellation::default();
    let signal = cancel.clone();
    let ctx = SessionContext::open(
        &data,
        &manager,
        Arc::new(move |req| {
            let page = reader(req)?;
            if req["action"] == "source" {
                signal.cancel()
            }
            Ok(page)
        }),
    )?;
    let saved = op(&ctx, CHAT, "capture", "", json!({}))?;
    let request = json!({"chat_id":CHAT,"request_id":"request","operation":"export","path":path,"overwrite":true,"view_id":saved["view_id"]});
    assert!(ctx.operate(CHAT, &request, &cancel).is_err());
    assert!(cancel.is_cancelled());
    assert_eq!(std::fs::read_to_string(&path)?, "original");
    assert_eq!(std::fs::read_dir(export.path())?.count(), 1);
    manager.shutdown().await
}

#[tokio::test]
async fn operator_export_requires_an_exact_path_outside_the_profile() -> Result<()> {
    let root = tempfile::tempdir()?;
    let profile = root.path();
    let data = profile.join("data");
    let manager = setup(profile)?;
    let (state, reader) = snapshot(2);
    let ctx = SessionContext::open(&data, &manager, reader)?;
    let view = op(&ctx, CHAT, "capture", "", json!({}))?;
    let export = tempfile::tempdir()?;
    let chosen = export.path();
    let write = |path: &Path| {
        op(
            &ctx,
            CHAT,
            "export",
            view["view_id"].as_str().unwrap(),
            json!({"path":path}),
        )
    };
    for relative in [
        "invalid/",
        "invalid/.",
        "invalid/..",
        "./invalid",
        " ",
        "invalid ",
        "x\ny",
        "x\u{202e}y",
        "\u{200b}",
    ] {
        assert!(write(&chosen.join(relative)).is_err(), "{relative:?}");
    }
    assert!(write(&PathBuf::from(format!("{}//invalid", chosen.display()))).is_err());
    std::fs::create_dir_all(profile.join("config/deep"))?;
    for relative in [
        "reserved",
        "config/report",
        "config/deep/report",
        "data/report",
        "DATA/report",
    ] {
        let path = profile.join(relative);
        assert!(write(&path).is_err(), "{relative}");
        assert!(!path.exists());
    }
    assert_eq!(std::fs::read_dir(chosen)?.count(), 0);
    let target = chosen.join("valid.jsonl");
    {
        let mut guard = state.lock().unwrap();
        guard.auth = 0;
        guard.fail_publish = true;
    }
    assert!(write(&target).is_err());
    assert!(!target.exists());
    assert_eq!(std::fs::read_dir(chosen)?.count(), 0);
    manager.shutdown().await
}

async fn export_during_source_read<F>(path: &Path, action: F) -> Result<anyhow::Error>
where
    F: FnOnce() -> Result<()> + Send + 'static,
{
    let root = tempfile::tempdir()?;
    let manager = setup(root.path())?;
    let (_, reader) = snapshot(2);
    let pending = Arc::new(Mutex::new(None::<F>));
    let trigger = pending.clone();
    let ctx = SessionContext::open(
        &root.path().join("data"),
        &manager,
        Arc::new(move |req| {
            let result = reader(req)?;
            if req["action"] == "source" {
                if let Some(change) = trigger.lock().unwrap().take() {
                    change()?;
                }
            }
            Ok(result)
        }),
    )?;
    let view = op(&ctx, CHAT, "capture", "", json!({}))?;
    *pending.lock().unwrap() = Some(action);
    let error = op(
        &ctx,
        CHAT,
        "export",
        view["view_id"].as_str().unwrap(),
        json!({"path":path}),
    )
    .unwrap_err();
    assert!(pending.lock().unwrap().is_none());
    manager.shutdown().await?;
    Ok(error)
}

#[tokio::test]
async fn operator_export_keeps_a_file_created_during_the_read() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("report");
    let other = file.clone();
    let error = export_during_source_read(&file, move || {
        std::fs::write(other, "other writer")?;
        Ok(())
    })
    .await?;
    assert!(SessionContext::export_conflict(&error));
    assert!(!variant1_runtime::broker::is_unknown_effect(&error));
    assert_eq!(std::fs::read_to_string(file)?, "other writer");
    assert_eq!(std::fs::read_dir(root.path())?.count(), 1);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn operator_export_refuses_a_replaced_parent_before_publication() -> Result<()> {
    let root = tempfile::tempdir()?;
    let selected = root.path().join("selected");
    let prior = root.path().join("prior");
    std::fs::create_dir(&selected)?;
    let (from, to) = (selected.clone(), prior.clone());
    let error = export_during_source_read(&selected.join("report"), move || {
        std::fs::rename(&from, to)?;
        std::fs::create_dir(from)?;
        Ok(())
    })
    .await?;
    assert!(!variant1_runtime::broker::is_unknown_effect(&error));
    for dir in [selected, prior] {
        assert_eq!(std::fs::read_dir(dir)?.count(), 0);
    }
    Ok(())
}
