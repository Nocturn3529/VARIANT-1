use rusqlite::Connection;
use serde_json::{json, Value};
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

const PYTHON_ORACLE: &str = r#"
import asyncio, json, os, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock
import ws_dispatch
from chat_sessions import build_chat_sessions
from peers.repository import PeerRepository
from peers.service import PeerCommunicationService

root = Path.cwd()
store = build_chat_sessions()
repo = store.repository
assert Path(repo.path).resolve() == (root / 'data/conversations/conversations.sqlite3').resolve()
peers = PeerRepository(root / 'data/astb/astb.sqlite3')
main = store.create_session("Shared")
def append(sid, role, text, **fields):
    store.append_messages(sid, [dict(role=role, text=text, **fields)])
    return store.context_head(sid)["head_node_id"]

shared = append(main, 'user', 'Shared ancestor 東京')
owner = store.context_head(main)
fork = 'chat:side'
with repo._write() as db:
    db.execute('INSERT INTO conversation_branch(branch_id,conversation_id,name,base_node_id,head_node_id,'
               'parent_branch_id,runtime_chat_id,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?)',
               ('side',owner['conversation_id'],'side',shared,shared,owner['branch_id'],fork,1,1))
goal = append(fork,'user','privategoalwire',origin=dict(kind='goal',event='continuation',goal_id='g'))
legacy = append(fork,'user','privatepeerwire Cedar',origin=dict(kind='peer',peer_id='sender',message_id='m'))
peers.persist_message(dict(message_id='m', sender_peer_id='sender', target_peer_id=fork,
                           content='Cedar public', evidence={'sender_display_name':'Cedar'}))
wrong = append(fork,'user','privatepeerwire Cedar',origin=dict(kind='peer',peer_id='other',message_id='m'))
peers.persist_message(dict(message_id='outside', sender_peer_id='sender', target_peer_id='external:other',
                           content='outside only', evidence={'sender_display_name':'Cedar'}))
outside = append(fork,'user','privatepeerwire outside',origin=dict(kind='peer',peer_id='sender',message_id='outside'))
store.bind_peer_display(lambda _: {}, lambda *_: None)
empty = append(fork,'user','privatepeerwire Cedar',origin=dict(kind='peer',peer_id='sender',message_id='m'))
store.bind_peer_display(lambda _: dict(content='🙂 ß '*1600 + 'amber word cobalt'), lambda *_: None)
public = append(fork,'user','privatepeerwire amber cobalt',
                origin=dict(kind='peer',peer_id='recorded',message_id='recorded'))
store.bind_peer_display(lambda origin: PeerCommunicationService.message_display(
    SimpleNamespace(repository=peers), origin), lambda *_: None)
long = append(fork,'assistant','🌿 word '*1400 + 'Café words before 東京駅' + ' after'*1000)
append(fork, 'user', '100%_real\\path')
append(fork, 'assistant', 'later')
append(fork, 'user', 'last')
other = append(main, 'assistant', 'main only')
store.rename(main,'Capybara archive')
for title, action in [('Matching Cedar',None), ('Deleted','delete'), ('Archived','archive')]:
    sid = store.create_session(title)
    node = append(sid,'assistant','Cedar') if action else None
    if action == 'archive':
        store.set_flag(sid, archived=True)
        archived = (sid,node)
    elif action == 'delete':
        store.delete(sid)
        deleted = (sid,node)
if sys.argv[1] == 'like':
    if repo.fts_enabled:
        with repo._write() as db:
            db.execute('DROP TABLE conversation_node_fts')
    repo.fts_enabled = False
else:
    assert repo.fts_enabled

srv = SimpleNamespace(require_runtime=lambda:SimpleNamespace(sessions=store))
cases = []
async def capture(msg, pinned=None):
    ws = AsyncMock()
    view = SimpleNamespace(view_role='main' if pinned is None else 'detached_chat', viewed_session_id=pinned)
    assert await ws_dispatch.dispatch(srv,ws,view,msg)
    ws.send_json.assert_awaited_once()
    frame = ws.send_json.await_args.args[0]
    public_frame = json.dumps(frame.get('messages',frame.get('items',[])))
    assert not any(marker in public_frame for marker in ('privategoalwire','privatepeerwire','outside only'))
    cases.append([msg,pinned,frame])
def around(sid,node,query='',request='read'):
    return dict(type='chat:history:around',session_id=sid,node_id=node,query=query,request_id=request)

async def main_cases():
    for term in ['  ', '  Shared  ', 'Cedar', 'capybara', 'privategoalwire','privatepeerwire',
                 'amber cobal','Café words','cafe 東京','%', '_', '\\', '100%_real\\path', 'main only',
                 'word','deleted','archived','-', '\x00','x'*1001]:
        await capture(dict(type='chat:search',query=term))
    for limit in (0,1,2,100,'bad','1',-1):
        await capture(dict(type='chat:search',query='Cedar',limit=limit))
    for sid,node in [archived,deleted,(fork,goal),(fork,legacy),(fork,wrong),(fork,outside),(fork,empty),(fork,shared),(main,shared),
                     (main,public),(fork,other),(main,other),(main,'不存在'),(main,'😎'*513)]:
        await capture(around(sid,node))
    for term in ('Café words','cafe 東京','☆',''):
        await capture(around(fork,long,term))
    await capture(around(fork,public,'amber cobal','🙂'*550), fork)
    await capture(around(fork,public,'amber cobal'), main)
    await capture(around(fork,public,'amber cobal',''))
    await capture(dict(type='chat:search',query='Shared',chat_id=main),fork)
    await capture(dict(type='chat:search',query='Shared'),fork)

asyncio.run(main_cases())
(root/'frames.json').write_text(json.dumps(cases,ensure_ascii=False),encoding='utf-8')
"#;

fn run_python(root: &Path, code: &str, mode: &str) {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()
        .unwrap();
    let python = std::env::var_os("VARIANT1_TEST_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            backend.join(if cfg!(windows) {
                ".venv/Scripts/python.exe"
            } else {
                ".venv/bin/python"
            })
        });
    let mut child = Command::new(&python);
    child.current_dir(root).env_clear();
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TMPDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            child.env(key, value);
        }
    }
    let output = child
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("VARIANT1_DATA_DIR", root)
        .env("VARIANT1_CONFIG", root.join("config"))
        .env("VARIANT1_SECRETSTORE_KEY", root.join("secretstore.key"))
        .env("PYTHONPATH", &backend)
        .args(["-B", "-X", "utf8", "-c", code, mode])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
#[tokio::test]
#[ignore = "requires the backend Python environment, with FTS5"]
async fn matches_python_websocket_frames_for_real_chat_and_peer_stores() {
    for mode in ["fts", "like"] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let (reader, file) = fixture(root);
        run_python(root, PYTHON_ORACLE, mode);
        let cases: Vec<(Value, Option<String>, Value)> =
            serde_json::from_slice(&std::fs::read(root.join("frames.json")).unwrap()).unwrap();
        let before = std::fs::read(&file).unwrap();
        for (msg, owner, expected) in cases {
            let actual = reader.handle(&msg, owner.as_deref()).await.unwrap();
            assert_eq!(actual, expected, "{mode} for {msg}");
        }
        assert_eq!(before, std::fs::read(&file).unwrap());
    }
}

const PYTHON_HANDOFF: &str = r#"
from pathlib import Path
import json, sqlite3, sys
root = Path.cwd()
phase = sys.argv[1]
file = root / 'data/conversations/conversations.sqlite3'
if phase == 'occupied':
    db = sqlite3.connect(file, timeout=0, isolation_level=None)
    try:
        db.execute('BEGIN IMMEDIATE')
    except sqlite3.OperationalError as error:
        assert 'locked' in str(error), error
    else:
        raise AssertionError('another writer reached the native store')
    finally:
        db.close()
    sys.exit(0)

from chat_sessions import build_chat_sessions
sessions = build_chat_sessions()
assert Path(sessions.repository.path).resolve() == file.resolve()
sid = sessions.create_session(request_id='stable Ω')
if phase == 'interrupted':
    assert sessions.has_message_ticket(sid,'reserved')
    assert sessions.reply_for_message_ticket(sid,'reserved') == ''
    assert len(sessions.search('committed')) == 1
    assert sessions.canonical_context(sid)['messages'] == [dict(role='user', content='committed')]
    sys.exit(0)
if phase == 'initialize':
    sessions.append_messages(sid,[
        dict(role='user',text='from Python',ticket_id='first'),
        dict(role='assistant',text='Python answer',run_id='python-run'),
    ])
    sessions.set_project(sid,str(root))
    sessions.set_model_route(sid,dict(mode='cloud',provider='go',model='first'))
    archived = sessions.create_session('Hidden')
    sessions.set_flag(archived,pinned=True,archived=True)
    owner = sessions.context_head(sid)
    with sessions.repository._write() as db:
        db.execute('INSERT INTO conversation_branch(branch_id,conversation_id,name,base_node_id,head_node_id,'
                   'parent_branch_id,runtime_chat_id,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?)',
                   ('side',owner['conversation_id'],'side',owner['head_node_id'],owner['head_node_id'],
                    owner['branch_id'],'chat:side',1,1))
if phase in ('verify','fresh'):
    assert sessions.has_message_ticket(sid,'native')
    assert sessions.reply_for_message_ticket(sid,'native') == 'Rust answer 🌿'
    assert sessions.get_model_route(sid) == dict(mode='cloud',provider='router',model='abc',reasoning_effort='high')
    assert len(sessions.search('Rust answer')) == 1
    saved = sessions.get_session(sid)
    assert saved['messages'][-1]['run_chat_id'] == sid
    assert saved['title'] == 'Paired transcript' and saved['pinned'] is True
    assert sessions.get_project(sid)['root'] == str(root)
    assert sessions.set_project_snapshot(sid,str(root))['project_revision'] == 1
    from chat_sessions.service import _compact_steps, _compact_receipt
    raw = dict(label='Inspect',kind='tool',callId='stable',durationMs=50,startedAt=1.5,status='running',
               evidence=[dict(kind='file',value='project.txt')])
    receipt = dict(model='abc',provider='router',route='cloud',duration_ms=2,prompt_tokens=12)
    assert saved['messages'][-1]['steps'] == _compact_steps([raw])
    assert saved['messages'][-1]['receipt'] == _compact_receipt(receipt)
    assert sessions.save_last_assistant_annotation(sid,run_id='rust-run',steps=[dict(label='Updated in Python')])
    if phase == 'verify':
        assert sessions.get_project(sid)['root'] == str(root)
        assert sessions.get_model_route('chat:side') == {}
        assert sessions.has_message_ticket('chat:side','first')
        assert sessions.canonical_context('chat:side')['messages'][-1]['content'] == 'from fork'
        assert 'from fork' not in [m['content'] for m in sessions.canonical_context(sid)['messages']]
    sessions.append_messages(sid,[dict(role='user',text='after handoff',ticket_id='handoff')])
    with sessions.repository._read() as db:
        assert db.execute('PRAGMA integrity_check').fetchone()[0] == 'ok'
        assert not db.execute('PRAGMA foreign_key_check').fetchall()
        assert db.execute("SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name LIKE 'trg_conversation_%'").fetchone()[0] == 6
data = dict(sid=sid,items=sessions.list_sessions(),session=sessions.get_session(sid),
            history=sessions.canonical_context(sid)['messages'],route=sessions.get_model_route(sid))
(root/'handoff.json').write_text(json.dumps(data,ensure_ascii=False),encoding='utf-8')
"#;

fn compare_store(root: &Path, phase: &str) -> (SessionStore, String) {
    run_python(root, PYTHON_HANDOFF, phase);
    let expected: Value =
        serde_json::from_slice(&std::fs::read(root.join("handoff.json")).unwrap()).unwrap();
    let store = SessionStore::open(root).unwrap();
    let sid = expected["sid"].as_str().unwrap();
    let head = store.head(sid).unwrap();
    assert_eq!(Value::Array(store.list().unwrap()), expected["items"]);
    assert_eq!(store.get(sid).unwrap().unwrap(), expected["session"]);
    assert_eq!(
        Value::Array(store.provider_history(&head).unwrap()),
        expected["history"]
    );
    assert_eq!(store.model_route(sid).unwrap().unwrap(), expected["route"]);
    (store, sid.into())
}

#[test]
#[ignore = "requires the backend Python environment, with FTS5"]
fn round_trip_existing_and_fresh_stores_across_python_rust_and_restart() {
    for python_first in [false, true] {
        let profile = tempdir().unwrap();
        let root = profile.path();
        fixture(root);
        let store = if python_first {
            let (store, expected) = compare_store(root, "initialize");
            assert_eq!(store.active().unwrap().session_id, expected);
            let side = store.select("chat:side").unwrap();
            assert!(!store.has_ticket("chat:side", "first").unwrap());
            store
                .append(
                    &side,
                    &[json!({"role":"user","text":"from fork","ticket_id":"first"})],
                )
                .unwrap();
            store
        } else {
            SessionStore::open(root).unwrap()
        };
        let owner = store.create("", "stable Ω").unwrap();
        let sid = &owner.session_id;
        store.set_model_route(sid,&json!({"mode":"cloud","model":"abc","provider":"router","reasoning_effort":"high"})).unwrap();
        let question = json!({"role":"user","text":"Rust request 東京","ticket_id":"native","transcript_id":"native-transcript"});
        let answer = json!({"role":"assistant","text":"Rust answer 🌿","run_id":"rust-run"});
        let latest = if python_first {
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
        run_python(root, PYTHON_HANDOFF, "occupied");
        assert_eq!(store.active().unwrap(), latest);
        drop(store);
        let (store, after) = compare_store(root, if python_first { "verify" } else { "fresh" });
        assert_eq!(*sid, after);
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
#[ignore = "requires the backend Python environment, with FTS5"]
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
            "--include-ignored",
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
    run_python(root, PYTHON_HANDOFF, "interrupted");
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

const PROJECTION_HANDOFF: &str = r#"
from pathlib import Path
import json, sys
from dataclasses import asdict
from agent_engine.sqlite_snapshot_store import SQLiteRunSnapshotStore
from agent_engine.state import new_run_state
from chat_sessions import build_chat_sessions
from core_invariants import canonical_digest
from session_projection import current_projection
from transcript_economy import COMPACT_SUMMARY_MARKER

root = Path.cwd()
mode = sys.argv[1]
sessions = build_chat_sessions()
sid = sessions.create_session(request_id='projection')
snapshots = SQLiteRunSnapshotStore()
assert Path(snapshots.path).resolve() == (root/'data/agent/snapshots.sqlite3').resolve()
route = dict(mode='cloud', provider='p', model='abc', wire_identity='endpoint-one')
if mode == 'read':
    expected = json.loads((root/'rust.json').read_text(encoding='utf-8'))
    assert sessions.canonical_context(sid)['cursor']==expected['cursor']
    messages,count = current_projection(sessions,sid)
    assert messages==expected['messages'] and count==expected['source_message_count']
    assert sessions.get_context_projection(sid)['context_limit_tokens']==32000
    sys.exit(0)

first = 'request \t東京\nline "quoted" 🌿'
second = '[Host kernel continuation]\nThis is literal user-authored text.'
run = 'run-six'
sessions.append_messages(sid, [
    dict(role='user',text=first), dict(role='assistant',text='original answer'),
    dict(role='user',text=second,transcript_id=run),
    dict(role='assistant',text='final reply',run_id=run)
])
canonical=sessions.canonical_context(sid)
recap = dict(role='assistant',content=COMPACT_SUMMARY_MARKER+'\nCanonical compact answer',
             variant1_compaction=True,variant1_compaction_revision=2)
projected=[dict(role='user',content=first),recap,dict(role='user',content=second)]
if mode=='text':
    projected[0]['content']='STALE TASK WRAPPER\n'+first
    assert sessions.set_context_projection(sid,projected,source_message_count=4,
        source_cursor=canonical['cursor'],context_limit_tokens=64000)
else:
    state = new_run_state(source='chat', title='projection',goal=second,thread_id='thread',run_id=run)
    state.update(chat_id=sid,status='completed',output={'transcript_committed':True},
                 host_context_extents_revision=1)
    projected += [
        dict(role='assistant',content='',tool_calls=[
            dict(id='call',type='function',function=dict(name='ipython',arguments='{"code":"1 + 1"}'))]),
        dict(role='tool',tool_call_id='call',content='2'),
        dict(role='assistant',content='final reply'),
    ]
    extra={}
    def commit(seq):
        cursor=snapshots.commit_boundary_sync(state,completed_node='finalize',next_node='end',
                                              expected_head_sequence=seq)
        return dict(**asdict(cursor),run_id=run)
    if mode=='stopped_evidence':
        state.update(status='cancelled',messages=projected)
        source=commit(None)
        evidence=dict(schema='variant1.stopped-evidence.acceptance.v1',source_snapshot=source,
                      canonical_coverage=canonical['cursor'],settlement_sha256=canonical_digest(projected),
                      prior_projection_sha256=canonical_digest({}),call_ids=['call'],host_context_extents_revision=1)
        state['evidence_acceptance']=evidence
        extra['evidence']=evidence
        ref=commit(source['sequence'])
        route={}
    else:
        prefix,suffix='STALE 👤 PREFIX\n','\nSTALE 📦 SUFFIX'
        projected[0].update(content=prefix+first+suffix,variant1_host_context_prefix_chars=len(prefix),
                            variant1_host_context_suffix_chars=len(suffix))
        projected.insert(0,dict(role='system',content='STALE SYSTEM'))
        projected.insert(-1,dict(role='user',content=[dict(type='image_url',image_url=dict(url='data:image/png;base64,AA=='))]))
        state['messages']=projected
        ref=commit(None)
    ref['host_context_extents_revision']=1
    assert sessions.set_native_context_projection(sid,ref,source_cursor=canonical['cursor'],
        model_route=route,**extra)
    state['messages']=[dict(role='assistant',content='WRONG LATER CHECKPOINT')]
    commit(ref['sequence'])

sessions.append_messages(sid,[dict(role='user',text='suffix'),dict(role='assistant',text='suffix reply')])
messages,count=current_projection(sessions,sid,snapshot_store=snapshots,model_route=route)
assert count==6 and recap in messages and len([m for m in messages if m.get('content')=='suffix'])==1
assert 'STALE' not in json.dumps(messages) and 'WRONG' not in json.dumps(messages)
(root/'projection.json').write_text(json.dumps(dict(sid=sid, route=route, messages=messages,
    source_message_count=count, canonical=sessions.canonical_context(sid))),encoding='utf-8')
"#;

fn create_python_projection(root: &Path, kind: &str) -> Value {
    fixture(root);
    for key in ["VARIANT1_AGENT_SNAPSHOT_DIR", "VARIANT1_AGENT_SNAPSHOT_DB"] {
        assert!(std::env::var_os(key).is_none());
    }
    run_python(root, PROJECTION_HANDOFF, kind);
    serde_json::from_slice(&std::fs::read(root.join("projection.json")).unwrap()).unwrap()
}

#[test]
#[ignore = "requires the backend Python environment, with FTS5"]
fn exact_text_and_compressed_checkpoints_survive_handoff_without_repeating_the_suffix() {
    for kind in ["text", "native_snapshot", "stopped_evidence"] {
        let profile = tempdir().unwrap();
        let root = profile.path();
        let expected = create_python_projection(root, kind);
        let sid = expected["sid"].as_str().unwrap();
        let store = SessionStore::open(root).unwrap();
        let head = store.head(sid).unwrap();
        assert_eq!(
            store.canonical_context(&head).unwrap(),
            expected["canonical"]
        );
        if kind == "native_snapshot" {
            let mut other = expected["route"].clone();
            other["wire_identity"] = "endpoint-two".into();
            let skipped = store.provider_projection(&head, &other).unwrap();
            assert_eq!(skipped["projection"], "canonical");
            assert_eq!(skipped["messages"], expected["canonical"]["messages"]);
        }
        let view = store
            .provider_projection(&head, &expected["route"])
            .unwrap();
        assert_eq!(view["projection"], kind);
        assert_eq!(view["messages"], expected["messages"]);
        assert_eq!(
            view["source_message_count"],
            expected["source_message_count"]
        );
        assert_eq!(view["cursor"], expected["canonical"]["cursor"]);
        let public = store.get(sid).unwrap().unwrap();
        assert!(!public.to_string().contains("STALE"));
        assert!(!public.to_string().contains("Canonical compact answer"));
        if kind == "text" {
            let prior = store.get_context_projection(sid).unwrap();
            let mut messages = view["messages"].as_array().unwrap().clone();
            messages[1]["content"] = "Rust recap 🌿".into();
            assert!(store
                .set_context_projection(&head, &messages, &view["cursor"], 32000)
                .unwrap());
            assert!(!store.clear_context_projection(sid, &prior).unwrap());
            let after = store
                .provider_projection(&head, &expected["route"])
                .unwrap();
            assert_eq!(after["messages"], Value::Array(messages));
            std::fs::write(root.join("rust.json"), after.to_string()).unwrap();
            drop(store);
            run_python(root, PROJECTION_HANDOFF, "read");
        }
    }
}

#[test]
#[ignore = "requires the backend Python environment, with FTS5"]
fn invalid_checkpoint_bytes_or_ownership_return_only_verified_conversation_records() {
    let source = tempdir().unwrap();
    let expected = create_python_projection(source.path(), "native_snapshot");
    let sid = expected["sid"].as_str().unwrap();
    let snapshot = "data/agent/snapshots.sqlite3";
    let conversation = "data/conversations/conversations.sqlite3";
    for fault in [
        "UPDATE agent_snapshots SET payload_sha256='wrong'",
        "UPDATE agent_snapshots SET state_blob=substr(state_blob,1,length(state_blob)-1)",
        "UPDATE agent_snapshots SET state_blob=CAST(state_blob || X'00' AS BLOB)",
        "UPDATE agent_snapshots SET codec_version='future'",
        "UPDATE agent_snapshots SET run_id='other'",
        "UPDATE agent_snapshots SET snapshot_id='other' WHERE seq=1",
        "UPDATE agent_threads SET chat_id='other'",
        "UPDATE agent_threads SET tombstoned_at=1",
    ] {
        let copy = tempdir().unwrap();
        for path in [snapshot, conversation] {
            let target = copy.path().join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::copy(source.path().join(path), target).unwrap();
        }
        Connection::open(copy.path().join(snapshot))
            .unwrap()
            .execute_batch(fault)
            .unwrap();
        let store = SessionStore::open(copy.path()).unwrap();
        let head = store.head(sid).unwrap();
        let actual = store
            .provider_projection(&head, &expected["route"])
            .unwrap();
        assert_eq!(actual["projection"], "canonical", "{fault}");
        assert_eq!(
            actual["messages"], expected["canonical"]["messages"],
            "{fault}"
        );
        assert_eq!(actual["cursor"], expected["canonical"]["cursor"]);
    }
}

const PYTHON_RECEIPT: &str = r#"
from pathlib import Path
import json
from chat_sessions import build_chat_sessions
from observability.run_receipts import sanitize_run_receipt

root = Path.cwd()
sessions = build_chat_sessions()
sid = sessions.create_session(request_id='receipt')
data=json.loads((root/'receipt.json').read_text(encoding='utf-8'))
saved = sessions.get_session(sid)
assert saved['last_run_receipt'] == sanitize_run_receipt(data)
assert sessions.get_last_run_receipt(sid)==saved['last_run_receipt']
assert sessions.reply_for_message_ticket(sid,'q')=='Task stopped.'
assert sessions.get_stopped_context_coverage(sid,'interrupted')==sessions.canonical_context(sid)['cursor']
assert sessions.set_last_run_receipt(sid,dict(data,status='ok',run_id='settled',tool_calls=2), expected_run_id='interrupted')
(root/'verified.json').write_text(json.dumps(sessions.get_last_run_receipt(sid)),encoding='utf-8')
"#;

#[test]
#[ignore = "requires the backend Python environment, with FTS5"]
fn settled_usage_tool_observations_and_cancellation_cursors_match_python_receipts() {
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
    drop(store);
    std::fs::write(root.join("receipt.json"), raw.to_string()).unwrap();
    run_python(root, PYTHON_RECEIPT, "receipt");
    let checked: Value =
        serde_json::from_slice(&std::fs::read(root.join("verified.json")).unwrap()).unwrap();
    let store = SessionStore::open(root).unwrap();
    assert_eq!(store.get_last_run_receipt(sid).unwrap(), checked);
    assert_eq!(
        store.get(sid).unwrap().unwrap()["last_run_receipt"],
        checked
    );
}
