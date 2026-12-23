use rusqlite::Connection;
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};
use tempfile::tempdir;
use variant1_host::{
    peers::{descriptor, PeerService},
    sessions::SessionStore,
};
use variant1_runtime::{
    bridge::{Cancellation, InvokeHandler},
    broker::{ToolRegistry, ToolRuntime},
    kernel::{CellRequest, KernelConfig, KernelManager},
};

struct Host {
    sessions: SessionStore,
    peers: PeerService,
    manager: KernelManager,
    tools: ToolRuntime,
    root: std::path::PathBuf,
}

struct Grant {
    dispatch: Arc<dyn InvokeHandler>,
    template: Value,
    mounted: Value,
}

impl Host {
    fn new(root: &Path) -> Self {
        assert!(std::env::var_os("VARIANT1_CONVERSATION_DB").is_none());
        let sessions = SessionStore::open(root).unwrap();
        let peers = PeerService::open(root, &sessions).unwrap();
        let mut registry = ToolRegistry::default();
        let service = peers.clone();
        registry
            .register(descriptor(), move |mut call, cancel| {
                let service = service.clone();
                Box::pin(async move {
                    tokio::task::spawn_blocking(move || {
                        match call.origin["nested_call_id"].as_str() {
                            Some("lost-ack") => call.set_receipt_metadata(json!({}))?,
                            Some("cancel") => cancel.cancel(),
                            Some("wrong-scope") => call.owner["scope"]["chat_id"] = "fake".into(),
                            Some("wrong-run") => call.origin["run_id"] = "fake".into(),
                            Some("wrong-generation") => call.generation += 1,
                            _ => {}
                        }
                        service.invoke(&call, &[], &cancel)
                    })
                    .await?
                })
            })
            .unwrap();
        // Only prepare the authenticated mount. No worker executable is launched.
        let config =
            KernelConfig::packaged(&std::env::current_exe().unwrap(), root, "peer-fixture")
                .unwrap();
        let manager = KernelManager::open(config).unwrap();
        let tools = ToolRuntime::with_registry(root, "peer-fixture", &manager, registry).unwrap();
        Self {
            sessions,
            peers,
            manager,
            tools,
            root: root.into(),
        }
    }

    fn chat(&self, label: &str) -> String {
        self.sessions.create(label, label).unwrap().session_id
    }

    fn grant(&self, chat: &str, run: &str) -> Grant {
        let mut cell = CellRequest {
            chat_id: chat.into(),
            run_id: run.into(),
            outer_tool_call_id: format!("outer-{run}"),
            execution_id: format!("cell-{run}"),
            generation: self.manager.generation(chat).unwrap(),
            cwd: self.root.clone(),
            namespace: json!({}),
            code: String::new(),
            timeout: None,
        };
        let dispatch = self.tools.prepare(&mut cell, "operate").unwrap();
        let methods = cell.namespace["mounted_objects"]["peers"]["methods"]
            .as_array()
            .unwrap();
        assert_eq!(methods.len(), 9);
        let mut template = methods
            .iter()
            .find(|m| m["alias"] == "send")
            .unwrap()
            .clone();
        assert_eq!(template["effect_class"], "external_side_effect");
        assert_eq!(template["fixed_arguments"], json!({"operation":"send"}));
        template["op"] = "invoke".into();
        template["generation"] = cell.generation.into();
        template["execution_id"] = cell.execution_id.into();
        template["outer_tool_call_id"] = cell.outer_tool_call_id.into();
        template["chat_id"] = chat.into();
        Grant {
            dispatch,
            template,
            mounted: cell.namespace["mounted_objects"]["peers"].clone(),
        }
    }

    fn count(&self) -> i64 {
        let path = self.root.join("data/astb/astb.sqlite3");
        if !path.exists() {
            return 0;
        }
        Connection::open(path)
            .unwrap()
            .query_row("SELECT count(*) FROM peer_message", [], |r| r.get(0))
            .unwrap()
    }
}

impl Grant {
    async fn invoke(&self, nested: &str, args: Value) -> Value {
        let mut request = self.template.clone();
        request["request_id"] = nested.into();
        request["args"] = args;
        self.dispatch
            .invoke(request, Cancellation::default())
            .await
            .unwrap()
    }

    async fn ok(&self, nested: &str, args: Value) -> Value {
        let frame = self.invoke(nested, args).await;
        assert_eq!(frame["ok"], true, "{frame}");
        frame["result"].clone()
    }
}

fn notice(target: &str, id: &str) -> Value {
    json!({"operation":"send","message_kind":"notice","text":"  A note 🪴  ",
           "target_peer_id":format!("chat:{target}"),"request_id":id})
}

#[tokio::test]
async fn native_agent_notice_keeps_exact_author_and_persists_a_single_inbox_entry() {
    let profile = tempdir().unwrap();
    let host = Host::new(profile.path());
    let source = host.chat("Alpha");
    let target = host.chat("Beta");
    let a = host.grant(&source, "r1");
    let args = notice(&target, "first");
    let before = host.sessions.head(&target).unwrap();
    let first = a.invoke("n1", args.clone()).await;
    assert_eq!(first["ok"], true, "{first}");
    let row = &first["result"];
    assert_eq!(row["content"], "A note 🪴");
    assert_eq!(row["delivery"], "follow_up");
    assert_eq!(row["state"], "queued");
    assert_eq!(row["delivery_ticket_id"], "");
    assert_eq!(
        row["evidence"],
        json!({"sender_display_name":"Alpha","target_display_name":"Beta",
        "sender_kind":"variant_chat","sender_invocation":{"chat_id":source,"run_id":"r1",
        "outer_tool_call_id":"outer-r1","cell_execution_id":"cell-r1","nested_call_id":"n1"}})
    );
    let receipt = &first["receipt"]["result_metadata"];
    assert_eq!(receipt["commit_state"], "committed");
    assert_eq!(receipt["deduplicated"], false);
    assert_eq!(receipt["message_id"], row["message_id"]);
    assert!(!receipt.to_string().contains("A note"));
    assert_eq!(host.sessions.head(&target).unwrap(), before);
    let reply = a.invoke("n1", args.clone()).await;
    assert_eq!(reply["ok"], false);
    assert_eq!(reply["error"]["code"], "capability_admission_failed");
    let retry = a.invoke("n2", args.clone()).await;
    assert_eq!(&retry["result"], row);
    assert_eq!(retry["receipt"]["result_metadata"]["deduplicated"], true);
    let mut changed = args.clone();
    changed["text"] = "conflict".into();
    let conflict = a.invoke("n3", changed).await;
    assert_eq!(conflict["ok"], false);
    assert!(conflict["error"]["message"]
        .as_str()
        .unwrap()
        .contains("peer_request_conflict"));
    let b = host.grant(&target, "r2");
    assert_eq!(
        b.ok("n1", json!({"operation":"inbox"})).await["messages"],
        json!([row])
    );
    assert_eq!(host.count(), 1);
    drop(a);
    drop(b);
    drop(host);
    let restarted = Host::new(profile.path());
    let a = restarted.grant(&source, "next");
    let recovered = a
        .ok(
            "n4",
            json!({"operation":"inspect_request","request_id":"first"}),
        )
        .await;
    assert_eq!(&recovered, row);
    assert_eq!(&a.ok("n5", args).await, row);
    assert_eq!(restarted.count(), 1);
    let b = restarted.grant(&target, "answer");
    let answer = b
        .ok(
            "n6",
            json!({"operation":"reply","message_id":row["message_id"],
        "text":"Received","request_id":"first"}),
        )
        .await;
    assert_eq!(answer["message_kind"], "result");
    assert_eq!(answer["target_peer_id"], row["sender_peer_id"]);
    assert_eq!(answer["exchange_id"], row["exchange_id"]);
    assert_eq!(answer["in_reply_to"], row["message_id"]);
    assert_eq!(answer["evidence"]["sender_invocation"]["chat_id"], target);
    let original = a
        .ok(
            "n7",
            json!({"operation":"inspect_message","message_id":row["message_id"]}),
        )
        .await;
    assert_eq!(original["state"], "replied");
    assert_eq!(restarted.count(), 2);
    let mut note = json!({"operation":"reply","message_id":answer["message_id"],
        "text":"Acknowledged","request_id":"confirm","message_kind":"notice"});
    let confirmation = a.ok("n8", note.clone()).await;
    note.as_object_mut().unwrap().remove("message_kind");
    assert_eq!(a.ok("n9", note).await, confirmation);
    assert_eq!(restarted.count(), 3);
}

#[tokio::test]
async fn spoofed_origins_forged_replies_and_cross_principal_retries_cannot_write() {
    let profile = tempdir().unwrap();
    let host = Host::new(profile.path());
    let source = host.chat("Alpha");
    let target = host.chat("Beta");
    let outsider = host.chat("Gamma");
    let a = host.grant(&source, "send");
    let args = notice(&target, "first");
    for nested in ["cancel", "wrong-scope", "wrong-run", "wrong-generation"] {
        assert_eq!(a.invoke(nested, args.clone()).await["ok"], false);
    }
    let fake = host.grant("missing", "fake");
    assert_eq!(fake.invoke("x", args.clone()).await["ok"], false);
    for (index, (key, value)) in [
        ("chat_id", json!(outsider)),
        ("sender_peer_id", json!(format!("chat:{target}"))),
        ("origin", json!({"kind":"peer"})),
        ("sender_invocation", json!({"chat_id":target})),
        ("evidence", json!({"sender_kind":"external_harness"})),
        ("target_peer_id", json!("chat:missing")),
        ("delivery", json!("steer")),
        ("text", json!("z".repeat(80_001))),
        ("request_id", json!("x".repeat(513))),
        ("request_id", json!("a\0b")),
        ("message_kind", json!("request")),
        ("message_kind", Value::Null),
    ]
    .into_iter()
    .enumerate()
    {
        let mut forged = args.clone();
        forged[key] = value;
        let attempt = a.invoke(&format!("spoof-{index}"), forged).await;
        assert_eq!(attempt["ok"], false, "{key:?}");
    }
    for missing in ["message_kind", "request_id", "target_peer_id", "text"] {
        let mut unsupported = args.clone();
        unsupported.as_object_mut().unwrap().remove(missing);
        let attempt = a.invoke(missing, unsupported).await;
        assert_eq!(attempt["ok"], false, "{missing}");
    }
    let mut other = a.template.clone();
    other["chat_id"] = target.clone().into();
    other["args"] = args.clone();
    other["request_id"] = "cross-frame".into();
    let reject = a
        .dispatch
        .invoke(other, Cancellation::default())
        .await
        .unwrap();
    assert_eq!(reject["ok"], false);
    assert_eq!(host.count(), 0);
    let manual = json!({"type":"peers:send","chat_id":source,"request_id":"first",
            "peer_id":args["target_peer_id"],"message_kind":"notice","text":args["text"]});
    let original = host
        .peers
        .handle(&manual, Some(&source), &[])
        .await
        .unwrap();
    assert_eq!(original["ok"], true);
    let takeover = a.invoke("claimed", args.clone()).await;
    assert_eq!(takeover["ok"], false);
    let mut fresh = args.clone();
    fresh["request_id"] = "agent".into();
    a.ok("agent", fresh).await;
    let mut replay = manual.clone();
    replay["request_id"] = "agent".into();
    let conflict = host
        .peers
        .handle(&replay, Some(&source), &[])
        .await
        .unwrap();
    assert_eq!(conflict["error"]["code"], "peer_request_conflict");
    let parent = &original["result"]["message_id"];
    let reply = json!({"operation":"reply","message_id":parent,"text":"x","request_id":"r"});
    assert_eq!(a.invoke("own", reply.clone()).await["ok"], false);
    let outsider_grant = host.grant(&outsider, "attack");
    assert_eq!(
        outsider_grant.invoke("foreign", reply.clone()).await["ok"],
        false
    );
    let db = Connection::open(profile.path().join("data/astb/astb.sqlite3")).unwrap();
    db.execute(
        "INSERT INTO peer_endpoint(peer_id,kind,display_name,status,revision,created_at,updated_at)
             VALUES('other:external','external_harness','Outside','connected',1,1,1)",
        [],
    )
    .unwrap();
    let mut external = args;
    external["target_peer_id"] = "other:external".into();
    external["request_id"] = "external".into();
    let refused = a.invoke("external", external).await;
    assert_eq!(refused["ok"], false);
    assert!(refused["error"]["message"]
        .as_str()
        .unwrap()
        .contains("peer_delivery_unavailable"));
    let b = host.grant(&target, "received");
    db.execute(
        "UPDATE peer_message SET evidence_json=json_set(evidence_json,'$.sender_kind','external_harness')
         WHERE message_id=?",
        [parent.as_str().unwrap()],
    ).unwrap();
    assert_eq!(b.invoke("spoofed-parent", reply).await["ok"], false);
    assert_eq!(host.count(), 2);
}

#[tokio::test]
async fn missing_acknowledgement_is_uncertain_and_reconciles_without_replaying_the_send() {
    let profile = tempdir().unwrap();
    let host = Host::new(profile.path());
    let source = host.chat("Alpha");
    let target = host.chat("Beta");
    let a = host.grant(&source, "claimed");
    let unknown = a.invoke("lost-ack", notice(&target, "once")).await;
    assert_eq!(unknown["ok"], false);
    assert_eq!(unknown["error"]["code"], "unknown_effect");
    assert_eq!(unknown["error"]["may_have_applied"], true);
    assert_eq!(unknown["error"]["retryable"], false);
    assert_eq!(unknown["receipt"]["status"], "unknown_effect");
    let lookup = json!({"operation":"inspect_request","request_id":"once"});
    let recovered = a.ok("read", lookup.clone()).await;
    assert_eq!(recovered["state"], "queued");
    assert_eq!(
        recovered["evidence"]["sender_invocation"]["nested_call_id"],
        "lost-ack"
    );
    let b = host.grant(&target, "observer");
    assert_eq!(b.invoke("read", lookup).await["ok"], false);
    assert_eq!(host.count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn competing_grants_keep_one_original_attribution_and_one_durable_row() {
    let profile = tempdir().unwrap();
    let host = Host::new(profile.path());
    let source = host.chat("Alpha");
    let target = host.chat("Beta");
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..8 {
        let grant = host.grant(&source, &format!("run-{n}"));
        let args = notice(&target, "racing");
        tasks.spawn(async move { grant.invoke("send", args).await });
    }
    let mut sent = 0;
    let mut first = None;
    while let Some(out) = tasks.join_next().await {
        let row = out.unwrap();
        assert_eq!(row["ok"], true, "{row}");
        assert_eq!(
            first.get_or_insert_with(|| row["result"].clone()),
            &row["result"]
        );
        sent += usize::from(row["receipt"]["result_metadata"]["deduplicated"] == false);
    }
    assert_eq!(sent, 1);
    assert_eq!(host.count(), 1);
}

const ORACLE: &str = r#"
import asyncio, json
from pathlib import Path
from types import SimpleNamespace
from chat_sessions import build_chat_sessions
from peers.repository import PeerRepository
from peers.service import PeerCommunicationService
from kernel_runtime.worker_bridge import MountedSeedObject

root=Path.cwd()
source,target,seed,descriptor=json.loads((root/'seed.json').read_text(encoding='utf8'))
sessions=build_chat_sessions()
assert Path(sessions.repository.path).resolve()==(root/'data/conversations/conversations.sqlite3').resolve()
store=PeerRepository(root/'data/astb/astb.sqlite3')
runtime=SimpleNamespace(register_idle_listener=lambda cb:None, snapshot=lambda sid:{'busy':False})
peers=PeerCommunicationService(SimpleNamespace(),store,sessions=sessions,session_runtimes=runtime,chat_service=None)
A,B='chat:'+source,'chat:'+target
assert peers.inspect_request(A,'original')==seed
assert seed['evidence']['sender_invocation']['chat_id']==source
assert peers.sent_display(source,'rust')['messages'][0]['message_id']==seed['message_id']
assert sessions.get_session(source)['messages'][-1]['peer_sent'][0]['message_id']==seed['message_id']
assert not sessions.get_session(target)['messages']
api=MountedSeedObject(descriptor,SimpleNamespace(invoke=lambda method,args:args))
send=api.send(B,'A note 🪴','notice','original')
answer=api.reply(seed['message_id'],'Reply — 你好','answer')
inbox=api.inbox(direction='incoming',limit=50)
assert send['operation']=='send' and answer['operation']=='reply'
who=SimpleNamespace(chat_id=target,run_id='python',outer_tool_call_id='py-outer',
                    cell_execution_id='py-cell',nested_call_id='py-send')
async def main():
    row=await peers.reply(B,answer['message_id'],answer['text'],request_id='answer',_invocation=who)
    assert row['state']=='queued'
    assert row['exchange_id']==seed['exchange_id']
    sessions.append_messages(target,[dict(role='user',text='Deliver reply'),
        dict(role='assistant',text='Done',run_id='python')])
    result=dict(reply=row,original=peers.inspect_request(A,'original'),
                send=send,answer=answer,inbox=inbox,source=peers.sent_display(source,'rust')['messages'],
                target=peers.sent_display(target,'python')['messages'])
    (root/'oracle.json').write_text(json.dumps(result),encoding='utf8')
asyncio.run(main())
"#;

#[tokio::test]
#[ignore = "requires the backend Python environment"]
async fn python_mount_and_native_sender_agree_on_stored_evidence_and_recovery() {
    use std::{fs, path::PathBuf, process::Command};
    let profile = tempdir().unwrap();
    let root = profile.path();
    let (source, target) = {
        let host = Host::new(root);
        let source = host.chat("Málaga");
        let target = host.chat("Straße");
        let a = host.grant(&source, "rust");
        let row = a.ok("sent", notice(&target, "original")).await;
        host.sessions
            .append(
                &host.sessions.head(&source).unwrap(),
                &[
                    json!({"role":"user","text":"Send note"}),
                    json!({"role":"assistant","text":"Done","run_id":"rust"}),
                ],
            )
            .unwrap();
        fs::write(
            root.join("seed.json"),
            serde_json::to_vec(&json!([source, target, row, a.mounted])).unwrap(),
        )
        .unwrap();
        (source, target)
    };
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
    let mut process = Command::new(python);
    process.current_dir(root).env_clear();
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TMPDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            process.env(key, value);
        }
    }
    let output = process
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("VARIANT1_DATA_DIR", root)
        .env("VARIANT1_CONFIG", root.join("config"))
        .env("VARIANT1_SECRETSTORE_KEY", root.join("secretstore.key"))
        .env("PYTHONPATH", backend)
        .args(["-B", "-X", "utf8", "-c", ORACLE])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected: Value =
        serde_json::from_slice(&fs::read(root.join("oracle.json")).unwrap()).unwrap();
    let host = Host::new(root);
    let a = host.grant(&source, "again");
    let b = host.grant(&target, "again");
    assert_eq!(
        b.ok("read", expected["inbox"].clone()).await["messages"],
        json!([expected["original"]])
    );
    assert_eq!(
        a.ok("repeat", expected["send"].clone()).await,
        expected["original"]
    );
    assert_eq!(
        b.ok("repeat", expected["answer"].clone()).await,
        expected["reply"]
    );
    assert_eq!(
        host.sessions.get(&source).unwrap().unwrap()["messages"][1]["peer_sent"],
        expected["source"]
    );
    assert_eq!(
        host.sessions.get(&target).unwrap().unwrap()["messages"][1]["peer_sent"],
        expected["target"]
    );
    assert_eq!(host.count(), 2);
}
