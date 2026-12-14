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
foreign = store.create_session('Shared unrelated')
append(foreign, 'assistant', 'Shared unrelated content')
if sys.argv[1] == 'like':
    if repo.fts_enabled:
        with repo._write() as db:
            db.execute('DROP TABLE conversation_node_fts')
    repo.fts_enabled = False
else:
    assert repo.fts_enabled
    with repo._write() as db:
        db.execute("INSERT INTO conversation_node_fts(node_id,conversation_id,role,content,preview) "
                   "VALUES(?,?,'user','quartzstale','quartzstale')",(shared, owner['conversation_id']))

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
    return frame
def around(sid,node,query='',request='read'):
    return dict(type='chat:history:around',session_id=sid,node_id=node,query=query,request_id=request)

async def main_cases():
    for key, term in [('first', 'Shared'), ('clear', ' '), ('second', 'Shared'), ('x' * 513, 'Cedar')]:
        frame = await capture(dict(type='chat:search',query=term,request_id=key))
        assert frame.get('request_id') == (key if len(key) <= 512 else None)
    selected = await capture(around(fork, public))
    for branch in ['wrong', None, False, selected['branch_id']]:
        page = await capture(dict(around(fork, public), expected_branch_id=branch))
        assert bool(page['messages']) == (branch == selected['branch_id'])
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
    for pin in (fork,main):
        for cap in (1,30):
            frame = await capture(dict(type='chat:search',query='Shared',limit=cap,
                                       view_role='main',pinned_chat_id=foreign),pin)
            only, = frame['items']
            assert only['session_id'] == pin and only['node_id'] == shared and only['score'] == 0
            assert only['branch_id'] == store.context_head(pin)['branch_id']
    title, = (await capture(dict(type='chat:search',query='Capybara'),fork))['items']
    assert title['session_id'] == fork and title['branch_id'] == 'side' and title['kind'] == 'title'
    for pin,term in [(fork,'main only'),(fork,'unrelated'),(main,'Cedar'),(main,'later'),(fork,'quartzstale'),
                     ('','Shared'),('unknown','Shared'),(deleted[0],'Deleted'),(archived[0],'Archived')]:
        assert not (await capture(dict(type='chat:search',query=term),pin))['items']
    global_hits = await capture(dict(type='chat:search',query='Shared',pinned_chat_id=fork))
    assert {hit['session_id'] for hit in global_hits['items']} == {main,foreign}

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

#[test]
#[ignore = "requires the backend Python environment"]
fn python_gateway_binding_is_readable_but_never_an_interactive_turn_target() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fixture(root);
    run_python(
        root,
        r#"
from pathlib import Path
from chat_sessions import build_chat_sessions
from messaging_gateway.gateway import MessagingGateway
store = build_chat_sessions()
sid = store.create_session('Bound', request_id='incoming')
store.append_messages(sid,[dict(role='user',text='Legacy message',ticket_id='pending')])
MessagingGateway('config/messaging.json').bind_session('telegram:-9:topic:12',sid)
Path('owner').write_text(sid)
"#,
        "seed",
    );
    let sid = std::fs::read_to_string(root.join("owner")).unwrap();
    let file = root.join("config/messaging.json");
    let bytes = std::fs::read(&file).unwrap();
    let store = SessionStore::open(root).unwrap();
    let desktop = store.active().unwrap();
    assert_ne!(desktop.session_id, sid);
    assert!(store.is_gateway(&sid).unwrap());
    let head = store.head(&sid).unwrap();
    assert_eq!(
        store.get(&sid).unwrap().unwrap()["messages"][0]["text"],
        "Legacy message"
    );
    assert!(store.create("again", "incoming").is_err());
    assert_eq!(store.active().unwrap(), desktop);
    let reply = json!({"role":"assistant","text":"ordinary","run_id":"local"});
    assert!(store.append(&head, std::slice::from_ref(&reply)).is_err());
    assert!(store.complete_reply(&head, "pending", &reply).is_err());
    let request = json!({"chat_id":sid,"action":"capture"});
    assert!(store.capture_context(&sid, &request).is_err());
    assert_eq!(store.head(&sid).unwrap(), head);
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    drop(store);
    run_python(
        root,
        r#"
from chat_sessions import build_chat_sessions
from pathlib import Path
store = build_chat_sessions()
sid = Path('owner').read_text()
assert not store.reply_for_message_ticket(sid, 'pending')
assert len(store.get_session(sid)['messages']) == 1
"#,
        "verify",
    );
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

const CHECKPOINT_WRITTEN_BY_RUST: &str = r#"
from pathlib import Path
from dataclasses import asdict
import json, hashlib, sys, sqlite3
from chat_sessions import build_chat_sessions
from agent_engine.sqlite_snapshot_store import SQLiteRunSnapshotStore, SnapshotCursor
from stopped_evidence import validate_accepted_snapshot
from session_projection import current_projection
from core_invariants import canonical_digest

root=Path.cwd()
data=json.loads((root/'checkpoint.json').read_text(encoding='utf-8'))
sessions=build_chat_sessions()
sid=sessions.create_session(request_id='checkpoint')
assert data['sid']==sid
for style,adapter,endpoint,account,transport,hashed in data['wire']:
    identity=dict(adapter=adapter,endpoint=endpoint)
    if style:
        identity.update(api_style=style,account=account)
        if transport:
            identity.update(wire_transport=transport)
    assert hashlib.sha256(json.dumps(identity,sort_keys=True).encode()).hexdigest()==hashed
snapshots=SQLiteRunSnapshotStore()
ref=data['result']['snapshot']
cursor=SnapshotCursor(ref['thread_id'],ref['sequence'],ref['snapshot_id'])
snap=snapshots.load_cursor_sync(cursor)
assert snap and snap.cursor==cursor
assert snapshots.load_head_sync(cursor.thread_id).cursor==cursor
assert snapshots.load_latest_for_chat_sync(sid).cursor==cursor
assert snap.completed_node=='finalize' and snap.next_node=='end'
assert snap.run_id==ref['run_id'] and snap.state['output']['transcript_committed']
assert snap.state['canonical_coverage']==sessions.canonical_context(sid)['cursor']
assert snap.state['projection_model_route']==data['route']
assert 'private-marker' not in json.dumps(snap.state)
projection=sessions.get_context_projection(sid)
mode=sys.argv[1]
if mode=='stopped':
    assert snap.status=='cancelled' and ref['sequence']==2
    rows=validate_accepted_snapshot(snap, projection,sid)
    assert 'provider_replay' not in json.dumps(rows) and rows[-1]['content']=='Task stopped.'
    marker=projection['evidence']
    assert marker['prior_projection_sha256']==canonical_digest({})
    source=marker['source_snapshot']
    prev=snapshots.load_cursor_sync(SnapshotCursor(source['thread_id'],1,source['snapshot_id']))
    assert prev and prev.run_id==snap.run_id and prev.cursor.snapshot_id==snap.parent_snapshot_id
    assert prev.state['messages']==rows and 'evidence_acceptance' not in prev.state
    from types import SimpleNamespace
    from stopped_evidence import accept_stopped_evidence
    assert sessions.clear_context_projection(sid,expected=projection)
    runtime=SimpleNamespace(sessions=sessions,session_runtimes=SimpleNamespace(snapshot_store=snapshots))
    assert accept_stopped_evidence(runtime,sid,snap)==ref
    assert snapshots.load_head_sync(cursor.thread_id).cursor==cursor
else:
    assert snap.status=='completed' and not snap.parent_snapshot_id and ref['sequence']==1
    assert snap.state['messages'][-1]['content']=='完成 🌱'
    if mode=='plain':
        assert not projection and not data['result']['projected']
    else:
        assert projection['snapshot']==ref and projection['model_route']==data['route']
        wrong=dict(data['route'],wire_identity='another endpoint')
        messages,count=current_projection(sessions,sid,snapshot_store=snapshots,model_route=wrong)
        assert messages==sessions.canonical_context(sid)['messages']
messages,count=current_projection(sessions,sid,snapshot_store=snapshots,model_route=data['route'])
assert messages==data['view']['messages'] and count==data['view']['source_message_count']
row=sessions.get_session(sid)['messages'][-1]
assert row['receipt']==data['assistant']['receipt'] and row['receipt']['durationMs']==1234
assert row['steps']==data['assistant']['steps'] and row['steps'][0]['result_preview']=='2'
with sqlite3.connect(snapshots.path) as db:
    assert db.execute("PRAGMA integrity_check").fetchone()[0]=='ok'
    assert db.execute("PRAGMA foreign_key_check").fetchall()==[]
    assert db.execute("SELECT head_seq,resumable,terminal_at IS NOT NULL FROM agent_threads").fetchall()==[(ref['sequence'],0,1)]
sessions.append_messages(sid,[dict(role='user',text='one suffix'),dict(role='assistant',text='suffix answer')])
owned=snapshots.load_head_sync(cursor.thread_id)
later=dict(owned.state,messages=[dict(role='assistant',content='mutable head must not win')])
snapshots.commit_boundary_sync(later,completed_node='finalize',next_node='end',expected_head_sequence=cursor.sequence)
"#;

#[test]
#[ignore = "requires the backend Python environment, with FTS5"]
fn rust_terminal_checkpoints_are_verified_by_python_and_resume_by_exact_cursor() {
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
        std::fs::write(
            root.join("checkpoint.json"),
            json!({"sid":sid,"result":result,"assistant":assistant,
            "view":view,"route":route,"wire":wire})
            .to_string(),
        )
        .unwrap();
        drop(store);
        run_python(root, CHECKPOINT_WRITTEN_BY_RUST, mode);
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

const PYTHON_PEER_HANDOFF: &str = r#"
from pathlib import Path
from types import SimpleNamespace
import json
from chat_sessions import build_chat_sessions
from peers.repository import PeerRepository
from peers.service import PeerCommunicationService as Service
from peer_message_contract import LEGACY_PEER_REPLY_HINT, PEER_REPLY_HINT
from session_projection import current_projection

root=Path.cwd()
sessions=build_chat_sessions()
peers=PeerRepository(root/'data/astb/astb.sqlite3')
main=sessions.create_session("Main")
other=sessions.create_session("Other")
side='chat:inherited'
peer='chat:'+other
bound=SimpleNamespace(repository=peers,get_peer=lambda _:dict(display_name='Other'),
                      _sent_message=Service._sent_message)
def bind():
    sessions.bind_peer_display(lambda origin:Service.message_display(bound,origin),
        lambda owner,run:Service.sent_display(bound,owner,run))
def deliver(message,content,legacy=False):
    row,created=peers.persist_message(dict(message_id=message,exchange_id='exchange-'+message,
        sender_peer_id=peer,target_peer_id='chat:'+main,content=content,
        evidence=dict(sender_display_name='Other',target_display_name='Main')))
    assert created
    body=Service._native_text(bound,row)
    if legacy:
        body=body[:-len(PEER_REPLY_HINT)]+LEGACY_PEER_REPLY_HINT
    origin=dict(kind='peer',peer_id=peer,message_id=message)
    sessions.append_messages(main,[dict(role='user',text=body,origin=origin),
        dict(role='assistant',text='Received '+message,run_id=message)])
    return body
def sent(owner,label):
    invocation=dict(chat_id=owner,run_id='b',outer_tool_call_id='outer',cell_execution_id='cell',
                    nested_call_id='nested-'+label)
    peers.persist_message(dict(message_id=label,sender_peer_id='chat:'+owner,target_peer_id=peer,
        content='Sent '+label,message_kind='notice',evidence=dict(sender_invocation=invocation,
        target_display_name='Other',sender_display_name='Main')))
legacy=deliver('a','Prior user text — 🌱',True)
bind()
body=deliver('b','Visible body\nNext line')
sent(main,'main-out')
owner=sessions.context_head(main)
with sessions.repository._write() as db:
    db.execute('INSERT INTO conversation_branch(branch_id,conversation_id,name,base_node_id,head_node_id,'
               'parent_branch_id,runtime_chat_id,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?)',
               ('inherited',owner['conversation_id'],'side',owner['head_node_id'],owner['head_node_id'],
                owner['branch_id'],side,1,1))
    db.execute('UPDATE conversation_branch SET tombstoned_at=10 WHERE branch_id=?',(owner['branch_id'],))
canonical=sessions.canonical_context(side)
assert sessions.set_context_projection(side,canonical['messages'],source_message_count=4,
    source_cursor=canonical['cursor'],context_limit_tokens=123)
sessions.append_messages(side,[dict(role='user',text=body),
    dict(role='assistant',text='A separate human input',run_id='b')])
sent(side,'side-out')
messages=sessions.get_session(side)['messages']
for row in messages:
    if row.get('origin',{}).get('kind')=='peer':
        row['text']=row['peer_display']['content']
assert messages[3]['peer_sent'][0]['message_id']=='main-out'
assert messages[5]['peer_sent'][0]['message_id']=='side-out'
assert 'origin' not in messages[4]
view,count=current_projection(sessions,side)
assert count==6 and view[0]['content']==legacy and view[2]['content']==view[4]['content']==body
assert 'origin' in view[2] and 'origin' not in view[4]
(root/'peer-views.json').write_text(json.dumps(dict(side=side,main=main,messages=messages,provider=view)),encoding='utf-8')
"#;

#[test]
#[ignore = "requires the backend Python environment, with FTS5"]
fn peer_envelopes_and_agent_traces_retain_their_original_owner_across_forks() {
    use variant1_host::models::{ChatOptions, ChatProfile};
    let root = tempdir().unwrap();
    let path = root.path();
    fixture(path);
    run_python(path, PYTHON_PEER_HANDOFF, "");
    let expected: Value =
        serde_json::from_slice(&std::fs::read(path.join("peer-views.json")).unwrap()).unwrap();
    let sid = expected["side"].as_str().unwrap();
    let store = SessionStore::open(path).unwrap();
    let head = store.head(sid).unwrap();
    assert!(store.head(expected["main"].as_str().unwrap()).is_err());
    let public = store.get(sid).unwrap().unwrap();
    assert_eq!(public["messages"], expected["messages"]);
    let view = store.provider_projection(&head, &json!({})).unwrap();
    assert_eq!(view["projection"], "text");
    assert_eq!(view["messages"], expected["provider"]);
    let profile = ChatProfile::custom(
        &json!({"cloud":{"custom_endpoints":[
            {"id":"custom-peer","model":"demo","base_url":"http://127.0.0.1:5188/v1"}
        ]}}),
        "custom-peer",
        "demo",
    )
    .unwrap();
    let prepared = profile
        .prepare(
            view["messages"].as_array().unwrap(),
            &ChatOptions::default(),
        )
        .unwrap();
    assert_eq!(prepared.payload["messages"].as_array().unwrap().len(), 6);
    for (actual, canonical) in prepared.payload["messages"]
        .as_array()
        .unwrap()
        .iter()
        .zip(expected["provider"].as_array().unwrap())
    {
        assert_eq!(
            actual,
            &json!({"role":canonical["role"],"content":canonical["content"]})
        );
    }
    let mut changed = view["messages"].as_array().unwrap().clone();
    changed[0]["origin"]["message_id"] = "stale-id".into();
    assert!(!store
        .set_context_projection(&head, &changed, &view["cursor"], 321)
        .unwrap());
    let db = Connection::open(path.join("data/astb/astb.sqlite3")).unwrap();
    db.execute(
        "UPDATE peer_message SET evidence_json=json_set(evidence_json,'$.sender_invocation.chat_id',?)
         WHERE message_id='side-out'",
        [expected["main"].as_str().unwrap()],
    ).unwrap();
    let claimed = store.get(sid).unwrap().unwrap();
    assert_eq!(
        claimed["messages"][3]["peer_sent"],
        expected["messages"][3]["peer_sent"]
    );
    assert!(claimed["messages"][5].get("peer_sent").is_none());
    db.execute(
        "UPDATE peer_message SET content='wrong recipient text' WHERE message_id='a'",
        [],
    )
    .unwrap();
    assert!(store.provider_projection(&head, &json!({})).is_err());
    let unsafe_display = store.get(sid).unwrap().unwrap();
    assert!(!unsafe_display.to_string().contains("wrong recipient text"));
    assert_eq!(unsafe_display["messages"][0]["text"], "Peer message");
    db.execute("DELETE FROM peer_message WHERE message_id IN ('a','b')", [])
        .unwrap();
    let archived = store.provider_projection(&head, &json!({})).unwrap();
    assert_eq!(archived, view);
    let public = store.get(sid).unwrap().unwrap();
    assert_eq!(public["messages"][0]["text"], "Peer message");
    assert_eq!(public["messages"][2]["text"], "Visible body\nNext line");
}

const PYTHON_MUTATION_PREFLIGHT: &str = r#"
import json, sqlite3
from pathlib import Path
from agent_engine.snapshot_utils import mutation_elevation_blocked_by_threads
from agent_engine.sqlite_snapshot_store import SQLiteRunSnapshotStore
from chat_sessions import build_chat_sessions
from session_runtime import SessionRuntimeRepository, RuntimeIdentity
from session_catalog.profiles import IPYTHON_SCHEMA_REVISION, ACTION_SURFACE, CHAT_GRAPH_REVISION

root = Path.cwd()
sessions = build_chat_sessions()
runtime = SessionRuntimeRepository(str(root/'data/astb/astb.sqlite3'))
store = SQLiteRunSnapshotStore()
cases = {}

def graph(sid, name, enabled):
    arguments = {"code":"proposal('🌱')"}
    call = dict(id='call-1', type='function',
                function=dict(name='ipython',arguments=json.dumps(arguments)))
    action = dict(id='call-1', tool='ipython', args=arguments)
    return dict(thread_id='thread:'+name,run_id='run-'+name,chat_id=sid,source='chat',
        graph_revision=CHAT_GRAPH_REVISION,state_schema_version=1,action_surface=ACTION_SURFACE,
        status='running',task=dict(task_id='task-'+name,goal='α',status='running'),
        provider_tool_schema_revision=IPYTHON_SCHEMA_REVISION,
        messages=[dict(role='assistant',content='',tool_calls=[call])],
        session_capabilities=dict(mutation_write_enabled=enabled),
        main=dict(loop=dict(route='tools',actions=[action])))

def commit(sid, state):
    thread = state['thread_id']
    runtime.link_thread(sid,thread,source='chat')
    head = store.load_head_sync(thread)
    store.commit_boundary_sync(state, completed_node='model_step', next_node='tool',
                               expected_head_sequence=head.cursor.sequence if head else None)

blocked = ['off','omitted','nested-off','mismatched-args','wrong-id','bad-json',
           'wrong-count','route','stale-stop','not-settled','wrong-status',
           'second-pending','corrupt','tampered','wrong-index','awaiting']
allowed = ['on','nested-on','completed','superseded','stopped','deleted-ref',
           'tombstoned','empty','unlinked','tool-result','missing-head','default-id',
           'no-chat-id','failed','truncated','cancelled','error']
for name in blocked + allowed:
    sid = sessions.create_session(name)
    runtime.ensure_runtime(sid,RuntimeIdentity())
    state = graph(sid,name,name in {'on','nested-off','mismatched-args','wrong-id',
                                   'bad-json','wrong-count','route','default-id','no-chat-id',
                                   'corrupt','tampered','wrong-index'})
    call = state['messages'][-1]['tool_calls'][0]
    loop = state['main']['loop']
    thread = state['thread_id']
    if name == 'omitted': del state['session_capabilities']
    if name.startswith('nested-'):
        state['session_capabilities']['session_capabilities'] = dict(mutation_write_enabled=name=='nested-on')
    if name == 'mismatched-args': loop['actions'][0]['args'] = {}
    if name == 'wrong-id': call['id'] = 'call-2'
    if name == 'default-id':
        del call['id']
        loop['actions'][0]['id'] = 'call_0'
    if name == 'bad-json': call['function']['arguments'] = '{'
    if name == 'wrong-count': loop['actions'] = []
    if name == 'route': loop['route'] = 'finalize'
    if name == 'tool-result':
        state['messages'].append(dict(role='tool',tool_call_id='call-1',content='ok'))
    if name == 'no-chat-id': del state['chat_id']
    if name == 'superseded': commit(sid,state)
    if name == 'second-pending': commit(sid, graph(sid,'first-on',True))
    if name in {'completed','failed','truncated','cancelled','error','superseded','awaiting'}:
        outcome = 'completed' if name in {'superseded','awaiting'} else name
        state['status'] = state['task']['status'] = outcome
        if name == 'awaiting': state['status'] = 'awaiting_transcript'
    if name in {'stopped','stale-stop','wrong-status','not-settled'}:
        receipt = dict(run_id=state['run_id'] if name!='stale-stop' else 'old',
                       status='ok' if name=='wrong-status' else 'cancelled',settled=name!='not-settled')
        assert sessions.set_last_run_receipt(sid,receipt)
    if name == 'unlinked':
        store.commit_boundary_sync(state,completed_node='init',next_node='prepare',expected_head_sequence=None)
    elif name == 'missing-head': runtime.link_thread(sid,thread,source='chat')
    elif name != 'empty': commit(sid,state)
    if name == 'deleted-ref': runtime.mark_threads_deleted(sid)
    if name == 'tombstoned': store.delete_thread_sync(thread)
    if name in {'corrupt','tampered','wrong-index'}:
        with sqlite3.connect(store.path) as db:
            if name=='corrupt':
                db.execute("UPDATE agent_snapshots SET state_blob=? WHERE thread_id=?",(b'bad',thread))
            if name=='tampered':
                db.execute("UPDATE agent_snapshots SET payload_sha256='stale' WHERE thread_id=?",(thread,))
            if name=='wrong-index':
                db.execute("UPDATE agent_threads SET status='failed' WHERE thread_id=?",(thread,))
    denied, why = mutation_elevation_blocked_by_threads(
        runtime.thread_refs(sid), store, last_run_receipt=sessions.get_last_run_receipt(sid))
    assert denied == (name in blocked), (name, denied, why)
    cases[name] = [sid,denied]
for name in ['child','worker','retired']:
    sid = sessions.create_session(name)
    runtime.ensure_runtime(sid,RuntimeIdentity(action_surface='retired' if name=='retired' else ACTION_SURFACE),
                           creation_saga_state=name+':legacy')
    cases[name] = [sid,True]
(root/'mutation.json').write_text(json.dumps(cases),encoding='utf-8')
"#;

#[test]
#[ignore = "requires the backend Python environment, with FTS5"]
fn mutation_preflight_verifies_only_live_linked_heads_with_python_receipts() {
    let temp = tempdir().unwrap();
    let path = temp.path();
    fixture(path);
    for key in ["VARIANT1_AGENT_SNAPSHOT_DIR", "VARIANT1_AGENT_SNAPSHOT_DB"] {
        assert!(std::env::var_os(key).is_none(), "unset {key}");
    }
    run_python(path, PYTHON_MUTATION_PREFLIGHT, "");
    let cases: Value =
        serde_json::from_slice(&std::fs::read(path.join("mutation.json")).unwrap()).unwrap();
    let store = SessionStore::open(path).unwrap();
    for (name, case) in cases.as_object().unwrap() {
        let sid = case[0].as_str().unwrap();
        let result = store.mutation_preflight(sid);
        assert_eq!(
            result.is_err(),
            case[1].as_bool().unwrap(),
            "{name}: {result:?}"
        );
    }
    let sid = |name: &str| cases[name][0].as_str().unwrap();
    assert!(store
        .mutation_preflight(&format!(" {}", sid("on")))
        .is_err());
    assert!(store.mutation_preflight("unknown").is_err());
    let db = Connection::open(path.join("data/agent/snapshots.sqlite3")).unwrap();
    db.execute(
        "UPDATE agent_threads SET head_seq=5 WHERE thread_id='thread:on'",
        [],
    )
    .unwrap();
    assert!(store.mutation_preflight(sid("on")).is_err());
    assert!(store.mutation_preflight(sid("nested-on")).is_ok());
    assert!(store
        .set_last_run_receipt(
            sid("off"),
            &json!({"run_id":"run-off","status":"cancelled","settled":true}),
            ""
        )
        .unwrap());
    assert!(store.mutation_preflight(sid("off")).is_ok());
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
