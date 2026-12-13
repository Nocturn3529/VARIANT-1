use anyhow::{ensure, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{path::Path, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::sync::{mpsc, watch};
use variant1_host::{peers::PeerService, sessions::SessionStore};
use variant1_runtime::{
    bridge::{Cancellation, InvokeHandler},
    broker::{ToolRegistry, ToolRuntime},
    kernel::{CellRequest, KernelConfig, KernelManager},
};

struct Fixture {
    sessions: SessionStore,
    manager: KernelManager,
    tools: ToolRuntime,
    root: TempDir,
}

struct Chat {
    id: String,
    grant: Arc<dyn InvokeHandler>,
    cell: CellRequest,
}

fn identity(handle: &Value) -> Value {
    let mut result = handle["$variant1_handle"].clone();
    result.as_object_mut().unwrap().retain(|k, _| {
        matches!(
            k.as_str(),
            "service" | "kind" | "id" | "generation" | "revision"
        )
    });
    result
}

fn result(frame: Value) -> Value {
    assert_eq!(frame["ok"], true, "{frame}");
    frame["result"].clone()
}

impl Fixture {
    fn new(app: Option<&Path>) -> Result<Self> {
        assert!(std::env::var_os("VARIANT1_CONVERSATION_DB").is_none());
        let root = tempfile::tempdir()?;
        let sessions = SessionStore::open(root.path())?;
        let peers = PeerService::open(root.path(), &sessions)?;
        let mut registry = ToolRegistry::default();
        peers.register(&mut registry, Vec::new)?;
        let config = if let Some(app) = app {
            KernelConfig::source(app, root.path(), "peer-handles")?
        } else {
            KernelConfig::packaged(&std::env::current_exe()?, root.path(), "peer-handles")?
        };
        let manager = KernelManager::open(config)?;
        let tools = ToolRuntime::with_registry(root.path(), "peer-handles", &manager, registry)?;
        Ok(Self {
            sessions,
            manager,
            tools,
            root,
        })
    }

    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(
            self.root.path().join("data/astb/astb.sqlite3"),
        )?)
    }

    fn request(&self, chat: &str, name: &str) -> Result<CellRequest> {
        Ok(CellRequest {
            chat_id: chat.into(),
            run_id: format!("run-{name}"),
            outer_tool_call_id: format!("outer-{name}"),
            execution_id: format!("cell-{name}"),
            generation: self.manager.generation(chat)?,
            cwd: self.root.path().to_owned(),
            namespace: json!({}),
            code: String::new(),
            timeout: Some(Duration::from_secs(12)),
        })
    }

    fn chat(&self, name: &str) -> Result<Chat> {
        let id = self.sessions.create(name, name)?.session_id;
        let mut cell = self.request(&id, name)?;
        let grant = self.tools.prepare(&mut cell, "operate")?;
        Ok(Chat {
            id: format!("chat:{id}"),
            grant,
            cell,
        })
    }

    async fn execute(&self, chat: &str, name: &str, category: &str, code: &str) -> Result<()> {
        let mut cell = self.request(chat, name)?;
        cell.code = code.to_owned();
        let grant = self.tools.prepare(&mut cell, category)?;
        let (_cancel, rx) = watch::channel(false);
        let (progress, _events) = mpsc::channel(64);
        let result = self.manager.execute(cell, grant, rx, progress).await?;
        ensure!(result.status == "ok", "{}", result.to_dict());
        Ok(())
    }

    async fn close(self) -> Result<()> {
        self.manager.shutdown().await?;
        self.tools.shutdown()
    }
}

impl Chat {
    async fn invoke(
        &self,
        id: &str,
        mut request: Value,
        args: Value,
        cancel: Cancellation,
    ) -> Value {
        request["op"] = "invoke".into();
        request["request_id"] = id.into();
        request["chat_id"] = self.cell.chat_id.clone().into();
        request["execution_id"] = self.cell.execution_id.clone().into();
        request["outer_tool_call_id"] = self.cell.outer_tool_call_id.clone().into();
        request["generation"] = self.cell.generation.into();
        request["args"] = args;
        self.grant.invoke(request, cancel).await.unwrap()
    }

    async fn root(&self, id: &str, args: Value) -> Value {
        let desc = self.cell.namespace["mounted_objects"]["peers"]["methods"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["alias"] == args["operation"])
            .unwrap();
        self.invoke(id, desc.clone(), args, Cancellation::default())
            .await
    }

    async fn remote(&self, id: &str, h: &Value, method: &str, args: Value) -> Value {
        self.invoke(
            id,
            h["$variant1_handle"]["_dispatch"].clone(),
            json!({"method":method,"arguments":args,"handle":identity(h)}),
            Cancellation::default(),
        )
        .await
    }

    async fn peer(&self, target: &Chat) -> Value {
        result(
            self.root("bind", json!({"operation":"get","peer_id":target.id}))
                .await,
        )
    }
}

#[tokio::test]
async fn typed_exchange_preserves_scope_receipts_and_message_history() -> Result<()> {
    let f = Fixture::new(None)?;
    let a = f.chat("sender")?;
    let b = f.chat("recipient")?;
    let c = f.chat("unrelated")?;
    let target = a.peer(&b).await;
    assert_eq!(identity(&target)["id"], b.id);
    assert_eq!(identity(&target)["kind"], "peer");
    let who = result(a.root("who", json!({"operation":"self"})).await);
    assert_eq!(who["$variant1_handle"]["metadata"]["is_self"], true);
    let list = result(
        a.root("list", json!({"operation":"list","kind":"variant_chat"}))
            .await,
    );
    assert_eq!(list.as_array().unwrap().len(), 3);
    assert_eq!(
        result(a.remote("details", &target, "inspect", json!({})).await)["peer_id"],
        b.id
    );
    let long = "子".repeat(1010);
    let args = json!({"text":long,"request_id":"ship","message_kind":"notice"});
    let sent = a.remote("send", &target, "send", args.clone()).await;
    assert_eq!(
        sent["receipt"]["result_metadata"]["deduplicated"], false,
        "{sent}"
    );
    assert_eq!(
        sent["receipt"]["result_metadata"]["commit_state"],
        "committed"
    );
    let msg = result(sent);
    let mid = identity(&msg)["id"].clone();
    assert_eq!(identity(&msg)["kind"], "message");
    assert_eq!(
        msg["$variant1_handle"]["metadata"]["content_preview"],
        "子".repeat(1000)
    );
    let retry = a.remote("again", &target, "send", args).await;
    assert_eq!(retry["receipt"]["result_metadata"]["deduplicated"], true);
    assert_eq!(result(retry), msg);
    assert_eq!(
        result(
            a.root(
                "recover",
                json!({"operation":"inspect_request","request_id":"ship"})
            )
            .await
        ),
        msg
    );
    let page = result(
        a.remote("thread", &target, "inbox", json!({"after":0,"limit":1}))
            .await,
    );
    assert_eq!(page["messages"], json!([msg]));
    assert_eq!(page["other_peer_id"], b.id);
    let page = result(b.root("receive", json!({"operation":"inbox"})).await);
    let incoming = &page["messages"][0];
    assert_eq!(identity(incoming), identity(&msg));
    assert_eq!(
        result(b.remote("read", incoming, "inspect", json!({})).await)["content"],
        long
    );
    assert_eq!(
        b.remote("other-scope", &msg, "inspect", json!({})).await["ok"],
        false
    );
    let mut forged = msg.clone();
    let own = c.peer(&a).await;
    forged["$variant1_handle"]["_dispatch"] = own["$variant1_handle"]["_dispatch"].clone();
    for method in ["inspect", "refresh", "wait"] {
        assert_eq!(
            c.remote(method, &forged, method, json!({})).await["ok"],
            false
        );
    }
    let reply = json!({"text":"received","request_id":"answer"});
    assert_eq!(
        a.remote("wrong-direction", &msg, "reply", reply.clone())
            .await["ok"],
        false
    );
    assert_eq!(
        c.remote("wrong-owner", &forged, "reply", reply.clone())
            .await["ok"],
        false
    );
    let waiting = a.remote("wait", &msg, "wait", json!({"timeout_s":3}));
    let respond = async {
        tokio::time::sleep(Duration::from_millis(120)).await;
        result(b.remote("reply", incoming, "reply", reply.clone()).await)
    };
    let (observed, response) = tokio::join!(waiting, respond);
    let observed = result(observed);
    assert_eq!(observed["status"], "replied");
    assert_eq!(observed["reply"]["message_id"], identity(&response)["id"]);
    assert_eq!(observed["reply"]["exchange_id"], mid);
    assert_eq!(observed["reply"]["message_kind"], "result");
    assert_eq!(
        observed["reply"]["evidence"]["sender_invocation"]["chat_id"],
        b.cell.chat_id
    );
    assert_eq!(
        result(b.remote("retry-reply", incoming, "reply", reply).await),
        response
    );
    let updated = result(a.remote("current", &msg, "refresh", json!({})).await);
    assert_eq!(updated["$variant1_handle"]["metadata"]["state"], "replied");
    assert_eq!(
        f.db()?
            .query_row("SELECT count(*) FROM peer_message", [], |r| r
                .get::<_, u64>(0))?,
        2
    );
    f.close().await
}

#[tokio::test]
async fn malformed_handles_and_unsupported_effects_fail_closed_and_wait_can_cancel() -> Result<()> {
    let f = Fixture::new(None)?;
    let a = f.chat("parent")?;
    let b = f.chat("other")?;
    let h = a.peer(&b).await;
    for (id, params) in [
        (
            "request",
            json!({"text":"task","request_id":"a","message_kind":"request"}),
        ),
        (
            "steer",
            json!({"text":"task","request_id":"a","message_kind":"notice","delivery":"steer"}),
        ),
        ("implicit", json!({"text":"task","message_kind":"notice"})),
        (
            "retarget",
            json!({"text":"task","request_id":"a","message_kind":"notice","target_peer_id":a.id}),
        ),
    ] {
        assert_eq!(a.remote(id, &h, "send", params).await["ok"], false);
    }
    for (key, value) in [
        ("generation", json!(2)),
        ("revision", json!(u64::MAX)),
        ("kind", json!("agent")),
        ("id", json!(" chat:abc")),
    ] {
        let mut forged = h.clone();
        forged["$variant1_handle"][key] = value;
        assert_eq!(
            a.remote(key, &forged, "inspect", json!({})).await["ok"],
            false
        );
    }
    assert!(!f.root.path().join("data/astb/astb.sqlite3").exists());
    let msg=result(a.root("notify",json!({"operation":"send","target_peer_id":b.id,"message_kind":"notice","text":"test","request_id":"1"})).await);
    assert_eq!(
        result(
            a.remote("pending", &msg, "wait", json!({"timeout_s":0}))
                .await
        )["status"],
        "pending"
    );
    assert_eq!(
        a.remote("bad", &msg, "wait", json!({"timeout_s":"no"}))
            .await["ok"],
        false
    );
    let stop = Cancellation::default();
    let wait = a.invoke(
        "waiting",
        msg["$variant1_handle"]["_dispatch"].clone(),
        json!({"handle":identity(&msg),"method":"wait","arguments":{"timeout_s":900}}),
        stop.clone(),
    );
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        stop.cancel();
    };
    let (outcome, _) =
        tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(wait, cancel) }).await?;
    assert_eq!(outcome["ok"], false);
    assert!(
        outcome["error"]["message"]
            .as_str()
            .unwrap()
            .contains("cancel"),
        "{outcome}"
    );
    assert_eq!(
        result(a.remote("still-here", &msg, "inspect", json!({})).await)["state"],
        "queued"
    );
    f.close().await
}

#[tokio::test]
async fn source_worker_uses_native_handles_across_cells_and_mounts() -> Result<()> {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    if !app
        .join(if cfg!(windows) {
            "backend/.venv/Scripts/python.exe"
        } else {
            "backend/.venv/bin/python"
        })
        .is_file()
    {
        eprintln!("Skipping peer cells without a checkout Python environment");
        return Ok(());
    }
    let f = Fixture::new(Some(app))?;
    let a = f.sessions.create("sender", "sender")?.session_id;
    let b = f.sessions.create("recipient", "recipient")?.session_id;
    f.execute(
        &a,
        "send",
        "operate",
        r#"
me = peers.self()
assert me.metadata['is_self']
peer, = [p for p in peers.list() if not p.metadata['is_self']]
assert peer.inspect()['display_name'] == 'recipient'
msg = peer.send(text='🌿', message_kind='notice', request_id='msg1')
assert msg.kind == 'message'
assert msg.wait(timeout_s=0)['status'] == 'pending'
assert peer.inbox()['messages'][0].id == msg.id
"#,
    )
    .await?;
    f.execute(
        &b,
        "reply",
        "operate",
        r#"
incoming, = peers.inbox()['messages']
assert incoming.inspect()['content'] == '🌿'
reply = peers.inspect_message(message_id=incoming.id).reply(text='thanks', request_id='reply1')
assert reply.metadata['exchange_id'] == incoming.id
"#,
    )
    .await?;
    f.execute(
        &a,
        "observe",
        "build",
        r#"
assert msg.refresh().metadata['state'] == 'replied'
assert msg.wait(timeout_s=0)['reply']['content'] == 'thanks'
assert len(peer.refresh().inbox()['messages']) == 2
"#,
    )
    .await?;
    f.close().await
}

#[tokio::test]
async fn legacy_wait_is_read_only_and_correlates_participants_tickets_and_turns() -> Result<()> {
    let f = Fixture::new(None)?;
    let a = f.chat("sender")?;
    let b = f.chat("recipient")?;
    let c = f.chat("other")?;
    let db = f.db()?;
    db.execute_batch(include_str!("../src/peers/schema.sql"))?;
    db.execute_batch(
        "CREATE TABLE astb_input_ticket(ticket_id TEXT,chat_id TEXT,source TEXT,client_id TEXT,
            state TEXT,run_id TEXT,proof_json TEXT,error TEXT);
         CREATE TABLE astb_run_settlement(sequence INTEGER PRIMARY KEY,chat_id TEXT,admission_id TEXT,
            run_id TEXT,receipt_json TEXT,final_reply TEXT,reply_truncated INTEGER);"
    )?;
    db.execute(
        "INSERT INTO peer_message(message_id,exchange_id,sender_peer_id,target_peer_id,in_reply_to,
            content,delivery,delivery_ticket_id,state,revision,created_at,updated_at)
         VALUES ('q','q',?1,?2,'','hello','steer','t','queued',1,1,1),
                ('fake','q',?3,?1,'q','unrelated','follow_up','','queued',1,1,1),
                ('in','in',?2,?1,'','attention','steer','','queued',1,1,1)",
        (&a.id, &b.id, &c.id),
    )?;
    let message = result(
        a.root(
            "legacy",
            json!({"operation":"inspect_message","message_id":"q"}),
        )
        .await,
    );
    let poll = |id| a.remote(id, &message, "wait", json!({"timeout_s":0}));
    let alert = result(poll("attention").await);
    assert_eq!(alert["status"], "attention");
    assert_eq!(alert["incoming"]["message_id"], "in");
    db.execute(
        "UPDATE peer_message SET state='replied' WHERE message_id='in'",
        [],
    )?;
    db.execute(
        "INSERT INTO astb_input_ticket VALUES('t',?,?,'peer-message:q','cancelled','run',?,'')",
        (
            &b.cell.chat_id,
            format!("peer:{}", a.id),
            json!({"run_id":"run","admission_id":"admission"}).to_string(),
        ),
    )?;
    assert_eq!(result(poll("cancelled").await)["status"], "unavailable");
    db.execute("UPDATE astb_input_ticket SET state='parked'", [])?;
    assert_eq!(result(poll("resumable").await)["status"], "pending");
    db.execute("UPDATE astb_input_ticket SET state='completed'", [])?;
    db.execute(
        "INSERT INTO astb_run_settlement VALUES (1,?1,'admission','run','{}','unrelated',0),
        (2,?2,'different','run','{}','unrelated',0)",
        (&c.cell.chat_id, &b.cell.chat_id),
    )?;
    assert_eq!(result(poll("no-proof").await)["status"], "pending");
    db.execute(
        "INSERT INTO astb_run_settlement VALUES (3,?,'admission','run','{}','answer',0)",
        [&b.cell.chat_id],
    )?;
    let settled = result(poll("settled").await);
    assert_eq!(settled["status"], "settled");
    assert_eq!(settled["completion"]["final_answer"], "answer");
    db.execute(
        "UPDATE astb_input_ticket SET client_id='peer-message:other'",
        [],
    )?;
    assert_eq!(result(poll("mismatch").await)["status"], "pending");
    assert_eq!(
        db.query_row(
            "SELECT state FROM peer_message WHERE message_id='q'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        "queued"
    );
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('peer_message') WHERE name='message_kind'",
            [],
            |r| r.get::<_, usize>(0)
        )?,
        0
    );
    f.close().await
}

#[tokio::test]
async fn external_epoch_refresh_exposes_public_fields_without_granting_delivery() -> Result<()> {
    let f = Fixture::new(None)?;
    let a = f.chat("sender")?;
    let db = f.db()?;
    db.execute_batch(include_str!("../src/peers/schema.sql"))?;
    db.execute("INSERT INTO peer_endpoint(peer_id,kind,display_name,connection_epoch,status,capabilities_json,
         metadata_json,revision,created_at,updated_at)
        VALUES ('fixture:peer','external_harness','Guest',8,'connected',?, ?,3,1,1)",
        (json!({"can_read":true,"nested":{"api-Key":"redacted","$variant1_handle":{}}}).to_string(),
         json!({"private":"private-value"}).to_string()))?;
    let h = result(
        a.root(
            "external",
            json!({"operation":"get","peer_id":"fixture:peer"}),
        )
        .await,
    );
    assert_eq!(identity(&h)["generation"], 8);
    assert!(!h.to_string().contains("redacted"));
    let public = result(a.remote("inspect", &h, "inspect", json!({})).await);
    assert_eq!(public["capabilities"]["can_read"], true);
    assert_eq!(public["capabilities"]["nested"], json!({}));
    assert!(!public.to_string().contains("private-value"));
    db.execute("UPDATE peer_endpoint SET connection_epoch=9,revision=4", [])?;
    assert_eq!(
        a.remote("stale", &h, "inspect", json!({})).await["ok"],
        false
    );
    let refreshed = result(a.remote("new", &h, "refresh", json!({})).await);
    assert_eq!(identity(&refreshed)["generation"], 9);
    let send = json!({"text":"test","message_kind":"notice","request_id":"outside"});
    assert_eq!(
        a.remote("send", &refreshed, "send", send).await["ok"],
        false
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM peer_message", [], |r| r
            .get::<_, usize>(0))?,
        0
    );
    f.close().await
}
