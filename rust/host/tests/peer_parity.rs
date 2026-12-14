use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::tempdir;
use variant1_host::{peers::PeerService, sessions::SessionStore};

fn chats(profile: &Path) -> (SessionStore, String, String, String) {
    assert!(std::env::var_os("VARIANT1_CONVERSATION_DB").is_none());
    let store = SessionStore::open(profile).unwrap();
    let a = store.create("Málaga", "a").unwrap().session_id;
    let b = store.create("Straße", "b").unwrap().session_id;
    let c = store.create("Zebra", "c").unwrap().session_id;
    (store, a, b, c)
}

fn notice(a: &str, b: &str, id: &str) -> Value {
    json!({"type":"peers:send","chat_id":a,"peer_id":format!("chat:{b}"),"request_id":id,
        "message_kind":"notice","text":"  hello 🪴  "})
}

fn python(profile: &Path, code: &str) {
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
    let mut child = Command::new(python);
    child.current_dir(profile).env_clear();
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TMPDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            child.env(key, value);
        }
    }
    let output = child
        .env("HOME", profile)
        .env("USERPROFILE", profile)
        .env("VARIANT1_DATA_DIR", profile)
        .env("VARIANT1_CONFIG", profile.join("config"))
        .env("VARIANT1_SECRETSTORE_KEY", profile.join("secretstore.key"))
        .env("PYTHONPATH", &backend)
        .args(["-B", "-X", "utf8", "-c", code])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

const ORACLE: &str = r#"
import asyncio, json
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock
from chat_sessions import build_chat_sessions
from peers.repository import PeerRepository
from peers.service import PeerCommunicationService
import ws_peers

root=Path.cwd()
a,b,c,seed=json.loads((root/'seed.json').read_text(encoding='utf-8'))
sessions=build_chat_sessions()
repository=PeerRepository(root/'data/astb/astb.sqlite3')
assert Path(sessions.repository.path).resolve()==(root/'data/conversations/conversations.sqlite3').resolve()
assert repository.get_message_by_request('chat:'+a,'r1')==seed
runtimes=SimpleNamespace(register_idle_listener=lambda listener:None,
    snapshot=lambda sid:{'busy':sid==b})
peers=PeerCommunicationService(SimpleNamespace(),repository,sessions=sessions,session_runtimes=runtimes,chat_service=None)
host=SimpleNamespace(require_runtime=lambda:SimpleNamespace(sessions=sessions,peers=peers))
handlers={}
def on(*args):
    def register(callback):
        for arg in args:
            handlers[arg]=callback
        return callback
    return register
ws_peers.register(on)
frames=[]
async def ask(sid,op,**args):
    frame={'type':'peers:'+op,'chat_id':sid,'request_id':'ui',**args}
    socket=SimpleNamespace(send_json=AsyncMock())
    await handlers[frame['type']](host,socket,None,frame)
    reply=socket.send_json.await_args.args[0]
    frames.append((frame,reply))
    return reply
async def main():
    A,B,C=['chat:'+x for x in [a,b,c]]
    retry=await peers.send(A,B," hello 🪴 ",request_id='r1')
    assert retry==seed and repository.revision()==2
    await peers.reply(B,seed['message_id'],"reply 你好",request_id='r2')
    await peers.send(B,C,"other",message_kind="notice",request_id="r3")
    await peers.send(A,B,"last",message_kind="notice",request_id="r4")
    repository.register_connection({'connection_id':'demo','harness':'grok','native_session_id':'external',
        'peer_id':'grok:demo','runtime_id':'demo-runtime','epoch':1,'lease_seconds':3600,
        'display_name':'Grok example','metadata':{'leader_socket':'fixture'},'endpoint_adapter':'grok-acp-mcp'})
    repository.set_delivery_preference('grok:demo','agent_context_prompt',expected='inbox')
    repository.register_external({'peer_id':'grok:idle','adapter':'grok-acp-mcp','display_name':'No active session'})
    for kwargs in [{},{'kind':'external_harness'},{'limit':1,'offset':2},{'query':'STRASSE'},{'status':'busy'},
                   {'kind':'variant_chat','limit':0},{'limit':False},{'offset':-1},{'query':None}]:
        await ask(a,'list',**kwargs)
    for peer in [A,B,C,'grok:demo','grok:idle','chat:missing','other']:
        await ask(a,'get',peer_id=peer)
    for sid in [a,b,c]:
        for direction in ['all','incoming','outgoing']:
            for kwargs in [{},{'newest':True,'limit':1},{'newest':True,'before':4,'limit':1},
                           {'after':1,'before':4},{'after':2**90}]:
                await ask(sid,'inbox',direction=direction,**kwargs)
        await ask(sid,'inspect',message_id=seed['message_id'])
        await ask(sid,'inspect',lookup_request_id='r1')
    await ask(a,'inspect',message_id='missing')
    await ask(a,'inbox',direction='up')
    await ask(a,'send',peer_id=B,text='hello 🪴',request_id='r1')
    await ask(b,'reply',message_id=seed['message_id'],text='reply 你好',request_id='r2')
    await ask(a,'send',peer_id=B,text='different',request_id='r1')
    await ask(a,'reply',message_id=seed['message_id'],text='anything')
    await ask(c,'reply',message_id=seed['message_id'],text='anything')
    await ask(a,'send',peer_id=B,message_kind='notice',delivery='steer',text='anything')
    await ask(a,'list',request_id='s'*513)
    await ask('missing','list')
    for sid,other in [(a,B),(a,C),(b,C)]:
        expected=peers.history('chat:'+sid,other)
        frame={'type':'peers:history','chat_id':sid,'request_id':'ui','other_peer_id':other}
        frames.append((frame,dict(type='peers:result',operation='history',chat_id=sid,request_id='ui',ok=True,result=expected)))
asyncio.run(main())
(root/'frames.json').write_text(json.dumps(frames,ensure_ascii=False),encoding='utf-8')
"#;

fn native_caps(item: &mut Value) {
    if item["peer_id"] == "grok:demo" {
        assert_eq!(item["preferred_delivery_mode"], "agent_context_prompt");
        assert_eq!(item["delivery_mode"], "agent_context_prompt");
        item["delivery_mode"] = "inbox".into();
        for key in ["automatic_wake_available", "live_ingress"] {
            assert_eq!(item[key], true);
            item[key] = false.into();
            item["capabilities"][key] = false.into();
        }
        item["capabilities"]["busy_message_queueing"] = false.into();
    }
    if item["kind"] == "variant_chat" {
        for key in ["live_ingress", "busy_message_queueing", "closed_view_wake"] {
            assert_eq!(item["capabilities"][key], true);
            item["capabilities"][key] = false.into();
        }
    }
}

#[tokio::test]
#[ignore = "requires the backend Python environment"]
async fn same_store_python_websocket_and_rust_handoff() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let (store, a, b, c) = chats(root);
    let service = PeerService::open(root, &store).unwrap();
    let seed = service
        .handle(&notice(&a, &b, "r1"), None, &[])
        .await
        .unwrap();
    assert_eq!(seed["ok"], true);
    std::fs::write(
        root.join("seed.json"),
        serde_json::to_vec(&json!([a, b, c, seed["result"]])).unwrap(),
    )
    .unwrap();
    drop(service);
    drop(store);
    python(root, ORACLE);
    let cases: Vec<(Value, Value)> =
        serde_json::from_slice(&std::fs::read(root.join("frames.json")).unwrap()).unwrap();
    assert_eq!(cases.len(), 80);
    let store = SessionStore::open(root).unwrap();
    let service = PeerService::open(root, &store).unwrap();
    let db = root.join("data/astb/astb.sqlite3");
    let before = std::fs::read(&db).unwrap();
    for (msg, mut expected) in cases {
        if expected["ok"] == true {
            if msg["type"] == "peers:list" {
                for row in expected["result"]["items"].as_array_mut().unwrap() {
                    native_caps(row);
                }
            } else if msg["type"] == "peers:get" {
                native_caps(&mut expected["result"])
            }
        }
        let actual = service
            .handle(&msg, None, std::slice::from_ref(&b))
            .await
            .unwrap();
        assert_eq!(actual, expected, "{msg}");
    }
    assert_eq!(before, std::fs::read(&db).unwrap());
    let last = service
        .handle(&notice(&c, &b, "r5"), None, &[])
        .await
        .unwrap();
    assert_eq!(last["ok"], true, "{last}");
    std::fs::write(
        root.join("last.json"),
        serde_json::to_vec(&last["result"]).unwrap(),
    )
    .unwrap();
    drop(service);
    drop(store);
    python(
        root,
        r#"
import json
from pathlib import Path
from peers.repository import PeerRepository
root=Path.cwd()
repo=PeerRepository(root/'data/astb/astb.sqlite3')
last=json.loads((root/'last.json').read_text(encoding='utf-8'))
assert repo.get_message_by_request(last['sender_peer_id'],'r5')==last
assert repo.revision()==last['revision'] and last['sequence']==5
"#,
    );
}

fn legacy(root: &Path) -> rusqlite::Connection {
    let path = root.join("data/astb/astb.sqlite3");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        &include_str!("../src/peers/schema.sql")
            .replace("claim_connection_id TEXT NOT NULL DEFAULT '',", ""),
    )
    .unwrap();
    db.execute_batch(
        "CREATE TABLE astb_fixture(id INTEGER PRIMARY KEY, content TEXT);
        INSERT INTO astb_fixture VALUES(1,'unchanged');",
    )
    .unwrap();
    db
}

#[tokio::test]
async fn legacy_reads_and_atomic_inbox_migration_do_not_mutate_other_domains() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let (store, a, b, _) = chats(root);
    let service = PeerService::open(root, &store).unwrap();
    let db = legacy(root);
    db.execute("INSERT INTO peer_message(message_id,exchange_id,sender_peer_id,target_peer_id,content,delivery,state,revision,created_at,updated_at)
        VALUES('prior','prior',?,?,'old','steer','observed',1,1,1)",[format!("chat:{a}"),format!("chat:{b}")]).unwrap();
    db.execute("UPDATE peer_clock SET revision=1", []).unwrap();
    let columns = || {
        db.query_row(
            "SELECT count(*) FROM pragma_table_info('peer_message')
        WHERE name IN ('claim_connection_id','message_kind')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    assert_eq!(columns(), 0);
    let prior = service
        .read_for_chat(
            &b,
            &json!({"operation":"inspect_message","message_id":"prior"}),
            &[],
        )
        .unwrap();
    assert_eq!(prior["message_kind"], "request");
    assert_eq!(prior["claim_connection_id"], "");
    assert_eq!(columns(), 0);
    let created = service
        .handle(&notice(&b, &a, "new"), None, &[])
        .await
        .unwrap();
    assert_eq!(created["ok"], true, "{created}");
    assert_eq!(columns(), 2);
    assert_eq!(created["result"]["revision"], 3);
    assert_eq!(
        db.query_row("SELECT content FROM astb_fixture", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "unchanged"
    );
    assert_eq!(
        service
            .read_for_chat(
                &a,
                &json!({"operation":"inspect_message","message_id":"prior"}),
                &[]
            )
            .unwrap(),
        prior
    );
    let competing = PeerService::open(root, &store).unwrap();
    let denied = competing
        .handle(&notice(&b, &a, "other"), None, &[])
        .await
        .unwrap();
    assert_eq!(denied["error"]["commit_state"], "not_committed");
    drop(service);
    assert_eq!(
        competing
            .handle(&notice(&b, &a, "other"), None, &[])
            .await
            .unwrap()["ok"],
        true
    );
}

#[tokio::test]
async fn trigger_rejection_and_interrupted_schema_update_leave_no_peer_mutations() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let (store, a, b, _) = chats(root);
    let service = PeerService::open(root, &store).unwrap();
    let db = legacy(root);
    db.execute_batch(
        "CREATE TRIGGER side_effect AFTER UPDATE ON peer_clock
        BEGIN UPDATE astb_fixture SET content='triggered'; END;",
    )
    .unwrap();
    let denied = service
        .handle(&notice(&a, &b, "fail"), None, &[])
        .await
        .unwrap();
    assert_eq!(denied["error"]["commit_state"], "not_committed");
    assert_eq!(
        db.query_row("SELECT content FROM astb_fixture", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "unchanged"
    );
    db.execute_batch("DROP TRIGGER side_effect; CREATE TABLE peer_message_reply(id TEXT);")
        .unwrap();
    let denied = service
        .handle(&notice(&a, &b, "fail"), None, &[])
        .await
        .unwrap();
    assert_eq!(denied["error"]["commit_state"], "not_committed");
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM pragma_table_info('peer_message') WHERE name IN
        ('claim_connection_id','message_kind')",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT revision FROM peer_clock", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn inspect_projects_only_the_exact_recipient_ticket_and_settlement() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let (store, a, b, c) = chats(root);
    let service = PeerService::open(root, &store).unwrap();
    let db = legacy(root);
    let sender = format!("chat:{a}");
    let recipient = format!("chat:{b}");
    db.execute("INSERT INTO peer_message(message_id,exchange_id,sender_peer_id,target_peer_id,content,delivery,
        delivery_ticket_id,state,revision,created_at,updated_at)
        VALUES('m','m',?,?,'request','steer','t','queued',1,1,1)",(&sender,&recipient)).unwrap();
    db.execute_batch(r#"
        CREATE TABLE astb_input_ticket(ticket_id TEXT,chat_id TEXT,source TEXT,client_id TEXT,state TEXT,
            run_id TEXT,proof_json TEXT,error TEXT);
        CREATE TABLE astb_run_settlement(sequence INTEGER PRIMARY KEY,chat_id TEXT,admission_id TEXT,run_id TEXT,
            receipt_json TEXT,final_reply TEXT,reply_truncated INTEGER);
    "#).unwrap();
    let proof = json!({"admission_id":"admitted","run_id":"run"});
    db.execute(
        "INSERT INTO astb_input_ticket VALUES('t',?,?,'peer-message:m','completed','run',?,'')",
        (&b, format!("peer:{sender}"), proof.to_string()),
    )
    .unwrap();
    for (chat, admission, run) in [
        (&c, "admitted", "run"),
        (&b, "wrong", "run"),
        (&b, "admitted", "wrong"),
    ] {
        db.execute("INSERT INTO astb_run_settlement(chat_id,admission_id,run_id,receipt_json,final_reply,reply_truncated)
            VALUES(?,?,?,'{}','unrelated',0)",(chat,admission,run)).unwrap();
    }
    let inspect = || {
        service
            .read_for_chat(
                &a,
                &json!({"operation":"inspect_message","message_id":"m"}),
                &[],
            )
            .unwrap()
    };
    assert_eq!(inspect()["native_completion"], Value::Null);
    db.execute(
        "INSERT INTO astb_run_settlement VALUES(4,?,'admitted','run',?,'exact',1)",
        (&b, json!({"status":"ok"}).to_string()),
    )
    .unwrap();
    let row = inspect();
    assert_eq!(row["state"], "observed");
    assert_eq!(
        row["native_completion"],
        json!({
            "request_message_id":"m","recipient_peer_id":recipient,"run_id":"run","admission_id":"admitted",
            "status":"ok","final_answer":"exact","truncated":true,"basis":"native_turn_settlement",
            "settlement_sequence":4,"independently_verified":false,
        })
    );
    db.execute(
        "UPDATE astb_input_ticket SET client_id='peer-message:other'",
        [],
    )
    .unwrap();
    assert_eq!(inspect()["native_completion"], Value::Null);
    assert_eq!(
        db.query_row("SELECT state FROM peer_message", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "queued"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn linked_peer_database_is_rejected_without_reading_or_writing() {
    let first = tempdir().unwrap();
    let second = tempdir().unwrap();
    let (store, a, b, _) = chats(first.path());
    let service = PeerService::open(first.path(), &store).unwrap();
    let db = legacy(second.path());
    std::os::unix::fs::symlink(
        second.path().join("data/astb"),
        first.path().join("data/astb"),
    )
    .unwrap();
    assert!(service
        .read_for_chat(&a, &json!({"operation":"inbox"}), &[])
        .is_err());
    let denied = service
        .handle(&notice(&a, &b, "denied"), None, &[])
        .await
        .unwrap();
    assert_eq!(denied["error"]["commit_state"], "not_committed");
    assert_eq!(
        db.query_row("SELECT count(*) FROM peer_message", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}
