use super::STDIO;
use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::timeout;
use variant1_runtime::{
    bridge::Cancellation,
    broker::is_unknown_effect,
    connectors::{error_code, Connectors},
    mcp_registry::{spec_digest, McpRegistry},
};

struct Server {
    root: tempfile::TempDir,
    api: Connectors,
    credential: Arc<Mutex<String>>,
    spec: Value,
}

fn make_api(path: &Path, credential: Arc<Mutex<String>>) -> Result<Connectors> {
    let registry = McpRegistry::open(path)?.with_credentials(Arc::new(move |request| {
        ensure!(
            request.chat_id == "a"
                && request.name == "FIXTURE_TOKEN"
                && request.server_id == "test"
                && request.reference == "demo-token"
                && request.generation > 0
                && request.target == "env",
            "credential scope mismatch"
        );
        Ok(Some(credential.lock().unwrap().clone()))
    }));
    Connectors::open(path, Arc::new(|_| Ok(vec![])))?.with_registry(registry)
}

impl Server {
    fn open() -> Result<Option<Self>> {
        let root = tempfile::tempdir()?;
        let python = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()?
            .join(if cfg!(windows) {
                "backend/.venv/Scripts/python.exe"
            } else {
                "backend/.venv/bin/python"
            });
        if !python.is_file() {
            return Ok(None);
        }
        let source=STDIO.replace("elif method==\"tools/list\":","elif method=='ping': result={}\n    elif method==\"tools/list\":")
            .replace("elif method in (\"resources/subscribe\",\"resources/unsubscribe\"):result={}","elif method in ('resources/subscribe','resources/unsubscribe'):\n        with (root/'subscriptions').open('a',newline='') as out: out.write(method+'\\n')\n        if (root/'drop-subscription').exists(): sys.exit(2)\n        if (root/'reject-subscription').exists():\n            print(json.dumps({'jsonrpc':'2.0','id':req['id'],'error':{'code':-32601,'message':'unsupported'}}))\n            continue\n        result={}");
        let script = root.path().join("fixture.py");
        fs::write(&script, source)?;
        let spec = json!({"transport":"stdio","command":[python,"-I","-u",script],
            "env":{"MARKER":"yes"},"credential_refs":{"env":{"FIXTURE_TOKEN":"demo-token"}}});
        let credential = Arc::new(Mutex::new("offline-synthetic-text".into()));
        let api = make_api(root.path(), credential.clone())?;
        Ok(Some(Self {
            root,
            api,
            credential,
            spec,
        }))
    }
    async fn send(&self, chat: &str, mut msg: Value) -> Result<Value> {
        msg["chat_id"] = chat.into();
        msg["request_id"] = "socket".into();
        timeout(
            Duration::from_secs(12),
            self.api
                .control(chat, self.root.path(), &msg, &Cancellation::default()),
        )
        .await?
    }
    async fn server(&self, action: &str) -> Result<Value> {
        let mut msg = json!({"type":"mcp-v2:server","server_id":"test","action":action});
        if matches!(action, "connect" | "reconnect") {
            msg["approved_spec_digest"] = spec_digest("test", &self.spec)?.into();
            if action == "connect" {
                msg["spec"] = self.spec.clone();
            }
        }
        self.send("a", msg).await
    }
    async fn lease(&self, kind: &str) -> Result<Value> {
        let rows = self
            .send("a", json!({"type":"mcp-v2:catalog","kind":kind}))
            .await?;
        ensure!(rows[0]["lease"].is_object(), "{rows}");
        Ok(rows[0]["lease"].clone())
    }
    fn call(lease: &Value, text: &str, key: &str) -> Value {
        json!({"type":"mcp-v2:invoke","mcp_request_id":key,"operation":"call","lease":lease,"arguments":{"text":text}})
    }
    fn effects(&self) -> String {
        fs::read_to_string(self.root.path().join("effects")).unwrap_or_default()
    }
}

#[tokio::test]
async fn direct_server_uses_exact_approval_and_chat_scoped_wire_and_receipts() -> Result<()> {
    let Some(f) = Server::open()? else {
        return Ok(());
    };
    let mut swapped = f.spec.clone();
    swapped["env"]["MARKER"] = "unexpected".into();
    assert!(f
        .send(
            "a",
            json!({"type":"mcp-v2:server","server_id":"test","action":"connect",
        "spec":swapped,"approved_spec_digest":spec_digest("test",&f.spec)?})
        )
        .await
        .is_err());
    assert_eq!(f.server("list").await?, json!([]));
    assert!(!f.root.path().join("launched").exists());
    let status = f.server("connect").await?;
    assert_eq!(status["status"], "connected");
    assert_eq!(status["catalog_size"], 5);
    assert!(f.root.path().join("launched").exists());
    assert_eq!(f.server("ping").await?["ok"], true);
    let list = f.server("list").await?;
    assert_eq!(list[0]["status"], "connected");
    assert_eq!(list[0]["spec"], json!({"transport":"stdio"}));
    assert!(!list.to_string().contains("demo-token"));
    assert_eq!(f.api.cached_catalog("a")?.len(), 5);
    let rows = f
        .send("a", json!({"type":"mcp-v2:catalog","query":"STRASSE"}))
        .await?;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert!(!rows.to_string().contains("offline-synthetic-text"));
    let lease = f.lease("tool").await?;
    let request = Server::call(&lease, "first", "call-a");
    assert!(f.send("b", request.clone()).await.is_err());
    assert_eq!(
        f.send("b", json!({"type":"mcp-v2:catalog"})).await?,
        json!([])
    );
    assert!(f
        .send(
            "b",
            json!({"type":"mcp-v2:server","server_id":"test","action":"remove"})
        )
        .await
        .is_err());
    assert_eq!(f.effects(), "");
    let result = f.send("a", request.clone()).await?;
    assert_eq!(
        result["structured_content"]["result"]["token"],
        "[redacted]"
    );
    assert_eq!(f.send("a", request.clone()).await?, result);
    assert!(f
        .send("a", Server::call(&lease, "conflict", "call-a"))
        .await
        .is_err());
    assert_eq!(f.effects(), "first\n");
    fs::write(f.root.path().join("changed"), "updated")?;
    let changed = f.server("refresh").await?;
    assert_ne!(
        changed[0]["lease"]["capability_revision"],
        lease["capability_revision"]
    );
    assert!(f
        .send("a", Server::call(&lease, "after-change", "call-b"))
        .await
        .is_err());
    let fresh = f.lease("tool").await?;
    *f.credential.lock().unwrap() = "next-synthetic-value".into();
    assert!(f
        .send("a", Server::call(&fresh, "after-rotation", "call-c"))
        .await
        .is_err());
    assert_eq!(f.effects(), "first\n");
    assert_eq!(f.server("status").await?["status"], "disconnected");
    let reconnected = f.server("reconnect").await?;
    assert_ne!(reconnected["generation"], status["generation"]);
    assert_eq!(f.server("disconnect").await?["status"], "disconnected");
    assert_eq!(f.server("list").await?, json!([]));
    assert!(f.api.cached_catalog("a")?.is_empty());
    f.server("reconnect").await?;
    assert_eq!(f.server("remove").await?["removed"], true);
    assert!(f.server("reconnect").await.is_err());
    f.api.shutdown().await
}

#[tokio::test]
async fn native_subscriptions_restore_only_for_same_chat_and_config() -> Result<()> {
    let Some(f) = Server::open()? else {
        return Ok(());
    };
    f.server("connect").await?;
    let lease = f.lease("resource").await?;
    let invoke = |op: &str, lease: &Value| json!({"type":"mcp-v2:invoke","mcp_request_id":op,"operation":op,"lease":lease});
    assert_eq!(
        f.send("a", invoke("subscribe", &lease)).await?["subscribed"],
        true
    );
    assert_eq!(
        f.server("status").await?["subscriptions"],
        json!(["fixture://test"])
    );
    assert_eq!(
        f.server("reconnect").await?["subscriptions"],
        json!(["fixture://test"])
    );
    assert!(f.send("a", invoke("unsubscribe", &lease)).await.is_err());
    let second = f.lease("resource").await?;
    assert_eq!(
        f.send("a", invoke("unsubscribe", &second)).await?["subscribed"],
        false
    );
    assert_eq!(f.server("reconnect").await?["subscriptions"], json!([]));
    assert_eq!(
        fs::read_to_string(f.root.path().join("subscriptions"))?,
        "resources/subscribe\nresources/subscribe\nresources/unsubscribe\n"
    );
    f.api.disconnect_chat("a").await?;
    assert!(f.api.cached_catalog("a")?.is_empty());
    f.api.shutdown().await
}

#[tokio::test]
async fn lost_effect_stays_fenced_across_reopen_and_legacy_request_ids_are_reserved() -> Result<()>
{
    let Some(mut f) = Server::open()? else {
        return Ok(());
    };
    f.server("connect").await?;
    let lease = f.lease("tool").await?;
    let ordinary = f.send("a", Server::call(&lease, "once", "stable")).await?;
    let failure = f
        .send("a", Server::call(&lease, "disappear", "lost"))
        .await
        .unwrap_err();
    assert_eq!(error_code(&failure), "unknown_effect");
    f.api.shutdown().await?;
    fs::remove_file(f.root.path().join("launched"))?;
    f.api = make_api(f.root.path(), f.credential.clone())?;
    assert_eq!(f.server("list").await?[0]["status"], "disconnected");
    assert!(f.api.cached_catalog("a")?.is_empty());
    assert!(!f.root.path().join("launched").exists());
    f.server("reconnect").await?;
    let lease = f.lease("tool").await?;
    assert_eq!(
        f.send("a", Server::call(&lease, "once", "stable")).await?,
        ordinary
    );
    assert_eq!(
        error_code(
            &f.send("a", Server::call(&lease, "disappear", "lost"))
                .await
                .unwrap_err()
        ),
        "unknown_effect"
    );
    let db = Connection::open(f.api.registry()?.database())?;
    db.execute("INSERT INTO mcp_request_v2 VALUES('test',?1,1,1,'tool','echo','call_tool','python-previous',1,'dispatched','null','',0,0)",params!["legacy"])?;
    assert!(f
        .send("a", Server::call(&lease, "blocked", "legacy"))
        .await
        .is_err());
    let rows: String = db.query_row(
        "SELECT group_concat(result_json) FROM mcp_request_v2",
        [],
        |r| r.get(0),
    )?;
    assert!(!rows.contains("offline-synthetic-text"));
    assert_eq!(f.effects(), "once\ndisappear\n");
    f.api.shutdown().await
}

#[tokio::test]
async fn cancellation_after_dispatch_fences_effects_but_keeps_reads_distinct() -> Result<()> {
    let Some(f) = Server::open()? else {
        return Ok(());
    };
    f.server("connect").await?;
    let before = Cancellation::default();
    before.cancel();
    let mut early = Server::call(&f.lease("tool").await?, "early", "before");
    early["chat_id"] = "a".into();
    early["request_id"] = "early".into();
    let error = f
        .api
        .control("a", f.root.path(), &early, &before)
        .await
        .unwrap_err();
    assert_eq!(error_code(&error), "cancelled");
    assert!(!is_unknown_effect(&error));
    assert_eq!(f.effects(), "");
    for (kind, marker, expected) in [
        ("tool", "effects", "unknown_effect"),
        ("prompt", "reading", "failed"),
    ] {
        let lease = f.lease(kind).await?;
        let mut msg = if kind == "tool" {
            Server::call(&lease, "block", kind)
        } else {
            json!({"type":"mcp-v2:invoke","mcp_request_id":kind,"operation":"get_prompt",
                "lease":lease,"arguments":{"who":"block"}})
        };
        msg["chat_id"] = "a".into();
        msg["request_id"] = "socket".into();
        let cancel = Cancellation::default();
        let path = f.root.path().join(marker);
        let (response, ()) = timeout(Duration::from_secs(12), async {
            tokio::join!(f.api.control("a", f.root.path(), &msg, &cancel), async {
                while !path.exists() {
                    tokio::time::sleep(Duration::from_millis(8)).await;
                }
                cancel.cancel();
            })
        })
        .await?;
        let error = response.unwrap_err();
        let effect = kind == "tool";
        assert_eq!(is_unknown_effect(&error), effect);
        assert_eq!(
            error_code(&error),
            if effect {
                "unknown_effect"
            } else {
                "cancelled"
            }
        );
        let db = Connection::open(f.api.registry()?.database())?;
        let row: (String, bool) = db.query_row(
            "SELECT state,effectful FROM mcp_request_v2 WHERE server_id='test' AND request_id=?",
            [kind],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(row, (expected.into(), effect));
        assert!(!db
            .prepare("SELECT 1 FROM mcp_request_v2 WHERE request_id='before'")?
            .exists([])?);
        f.server("reconnect").await?;
        msg["lease"] = f.lease(kind).await?;
        fs::remove_file(&path)?;
        let replay = f.send("a", msg).await.unwrap_err();
        assert_eq!(is_unknown_effect(&replay), effect);
        assert_eq!(
            error_code(&replay),
            if effect {
                "unknown_effect"
            } else {
                "mcp_request_failed"
            }
        );
        assert!(!path.exists());
    }
    f.api.shutdown().await
}

#[tokio::test]
async fn removing_live_server_revokes_pending_transport_without_duplicating_command() -> Result<()>
{
    let Some(f) = Server::open()? else {
        return Ok(());
    };
    f.server("connect").await?;
    let lease = f.lease("tool").await?;
    let (sent, closed) = tokio::join!(
        f.send("a", Server::call(&lease, "block", "interrupted")),
        async {
            timeout(Duration::from_secs(5), async {
                while f.effects() != "block\n" {
                    tokio::time::sleep(Duration::from_millis(8)).await;
                }
            })
            .await?;
            f.server("disconnect").await
        }
    );
    assert_eq!(error_code(&sent.unwrap_err()), "unknown_effect");
    assert_eq!(closed?["status"], "disconnected");
    f.server("reconnect").await?;
    let current = f.lease("tool").await?;
    assert!(f
        .send("a", Server::call(&current, "block", "interrupted"))
        .await
        .is_err());
    assert_eq!(f.effects(), "block\n");
    f.api.shutdown().await
}

#[tokio::test]
async fn operator_and_chat_kernel_share_only_the_admitted_direct_session() -> Result<()> {
    use variant1_runtime::{
        broker::{ToolRegistry, ToolRuntime},
        kernel::{CellRequest, KernelConfig, KernelManager},
    };
    let Some(f) = Server::open()? else {
        return Ok(());
    };
    let app = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let root = f.root.path().join("profile");
    fs::create_dir(&root)?;
    let mut registry = ToolRegistry::default();
    f.api.register(&mut registry)?;
    let manager = KernelManager::open(KernelConfig::source(&app, &root, "direct")?)?;
    let tools = ToolRuntime::with_registry(&root, "direct", &manager, registry)?;
    let cell = async |chat: &str, id: &str, code: &str| -> Result<()> {
        let mut request = CellRequest {
            chat_id: chat.into(),
            run_id: "direct-run".into(),
            outer_tool_call_id: format!("outer-{id}"),
            execution_id: id.into(),
            generation: manager.generation(chat)?,
            cwd: f.root.path().into(),
            namespace: json!({}),
            code: code.into(),
            timeout: Some(Duration::from_secs(10)),
        };
        let handler = tools.prepare(&mut request, "operate")?;
        let (_keep, rx) = tokio::sync::watch::channel(false);
        let (progress, _events) = tokio::sync::mpsc::channel(8);
        let result = timeout(
            Duration::from_secs(20),
            manager.execute(request, handler, rx, progress),
        )
        .await??;
        ensure!(result.status == "ok", "{}", result.to_dict());
        Ok(())
    };
    let search = |chat: &str| tools.catalog_top_k(chat, "echo", 5);
    assert_eq!(search("a")?, json!([]));
    assert!(!f.root.path().join("launched").exists());
    f.server("connect").await?;
    let lease = f.lease("tool").await?;
    let visible = search("a")?;
    assert_eq!(visible[0]["live_connector"], true, "{visible}");
    assert_eq!(visible[0]["server_id"], "test");
    assert!(!visible.to_string().contains("offline-synthetic-text"));
    assert_eq!(search("b")?, json!([]));
    cell(
        "b",
        "unbound",
        "assert not connectors.search(query='echo')['mcp']",
    )
    .await?;
    cell(
        "a",
        "bound",
        r#"
echo,=connectors.search(query='STRASSE',server_id='test')['mcp']
assert echo.metadata['description']=='Straße [redacted]'
reply=echo.invoke(arguments={'text':'bound'},request_id='only-once')
assert reply['structured_content']['result']['token']=='[redacted]'
"#,
    )
    .await?;
    assert_eq!(lease, f.lease("tool").await?);
    cell("a","repeat","assert echo.invoke(arguments={'text':'bound'},request_id='only-once')['structured_content']==reply['structured_content']").await?;
    assert_eq!(f.effects(), "bound\n");
    f.api.disconnect_chat("a").await?;
    assert_eq!(search("a")?, json!([]));
    cell(
        "a",
        "revoked",
        r#"
assert not connectors.search(query='echo')['mcp']
try:
    echo.invoke(arguments={'text':'revoked'},request_id='after-disconnect')
except Exception:
    pass
else:
    raise AssertionError('Retained handle remained active')
"#,
    )
    .await?;
    assert_eq!(f.effects(), "bound\n");
    f.api.shutdown().await?;
    manager.shutdown().await?;
    tools.shutdown()
}

#[tokio::test]
async fn restored_subscriptions_distinguish_unsupported_and_broken_transports() -> Result<()> {
    let Some(f) = Server::open()? else {
        return Ok(());
    };
    f.server("connect").await?;
    let lease = f.lease("resource").await?;
    f.send(
        "a",
        json!({"type":"mcp-v2:invoke","operation":"subscribe","lease":lease}),
    )
    .await?;
    fs::write(f.root.path().join("reject-subscription"), "")?;
    let status = f.server("reconnect").await?;
    assert_eq!(status["subscriptions"], json!([]));
    assert_eq!(f.server("ping").await?["ok"], true);
    fs::write(f.root.path().join("drop-subscription"), "")?;
    assert!(f.server("reconnect").await.is_err());
    assert!(f.api.cached_catalog("a")?.is_empty());
    assert_eq!(f.api.registry()?.configured()?[0]["status"], "error");
    assert_eq!(f.server("status").await?["status"], "disconnected");
    fs::remove_file(f.root.path().join("drop-subscription"))?;
    fs::remove_file(f.root.path().join("reject-subscription"))?;
    assert_eq!(
        f.server("reconnect").await?["subscriptions"],
        json!(["fixture://test"])
    );
    f.api.shutdown().await
}

#[tokio::test]
async fn cached_leases_disappear_on_external_registration_replacement_without_credential_lookup(
) -> Result<()> {
    let Some(f) = Server::open()? else {
        return Ok(());
    };
    f.server("connect").await?;
    let lease = f.lease("tool").await?;
    let registry = McpRegistry::open(f.root.path())?;
    registry.reconnect_checked("test", &spec_digest("test", &f.spec)?)?;
    {
        let _blocked = f.credential.lock().unwrap();
        assert!(f.api.cached_catalog("a")?.is_empty());
    }
    assert_eq!(f.server("status").await?["status"], "disconnected");
    assert!(f
        .send("a", Server::call(&lease, "retired", "withdrawn"))
        .await
        .is_err());
    assert_eq!(f.effects(), "");
    f.server("reconnect").await?;
    assert_eq!(f.server("ping").await?["ok"], true);
    f.api.shutdown().await
}

#[cfg(unix)]
#[test]
fn mcp_ledgers_reject_linked_database_and_journal_files() -> Result<()> {
    use std::os::unix::fs::symlink;
    for name in ["mcp-requests.sqlite3", "extensions.sqlite3"] {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            for hard in [true, false] {
                let root = tempfile::tempdir()?;
                let dir = root.path().join("extensions");
                fs::create_dir(&dir)?;
                let other = root.path().join("other");
                fs::write(&other, "untouched")?;
                let file = dir.join(format!("{name}{suffix}"));
                if hard {
                    fs::hard_link(&other, &file)?;
                } else {
                    symlink(&other, &file)?;
                }
                if name == "extensions.sqlite3" {
                    assert!(McpRegistry::open(root.path()).is_err());
                } else {
                    assert!(Connectors::open(root.path(), Arc::new(|_| Ok(vec![]))).is_err());
                }
                assert_eq!(fs::read_to_string(&other)?, "untouched");
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn detach_fences_pending_approval_and_credential_resolution_without_waiting() -> Result<()> {
    for credentials in [false, true] {
        let Some(mut f) = Server::open()? else {
            return Ok(());
        };
        let (entered, started) = tokio::sync::oneshot::channel();
        let entered = Mutex::new(Some(entered));
        let (done, proceed) = std::sync::mpsc::channel();
        let proceed = Mutex::new(proceed);
        let block = Arc::new(move || -> Result<()> {
            let _ = entered.lock().unwrap().take().unwrap().send(());
            proceed
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))?;
            Ok(())
        });
        let credential_lookup = block.clone();
        let registry = McpRegistry::open(f.root.path())?.with_credentials(Arc::new(move |_| {
            if credentials {
                credential_lookup()?;
            }
            Ok(Some("fixture".into()))
        }));
        f.api = Connectors::open(
            f.root.path(),
            Arc::new(move |_| {
                if !credentials {
                    block()?;
                }
                Ok(vec![])
            }),
        )?
        .with_registry(registry)?;
        let (connect, detach) = tokio::join!(f.server("connect"), async {
            timeout(Duration::from_secs(3), started).await??;
            let disconnect = timeout(Duration::from_secs(1), f.api.disconnect_chat("a")).await;
            let _ = done.send(());
            disconnect??;
            Ok::<_, anyhow::Error>(())
        });
        detach?;
        assert!(connect.is_err());
        assert!(!f.root.path().join("launched").exists());
        assert!(f.api.cached_catalog("a")?.is_empty());
        let rows = f.api.registry()?.configured()?;
        if credentials {
            assert_eq!(rows[0]["status"], "error");
        } else {
            assert!(rows.is_empty());
        }
        f.api.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn revoked_revalidation_does_not_lock_a_session_during_shutdown() -> Result<()> {
    let Some(mut f) = Server::open()? else {
        return Ok(());
    };
    let (entered, started) = tokio::sync::oneshot::channel();
    let entered = Mutex::new(Some(entered));
    let (done, proceed) = std::sync::mpsc::channel();
    let proceed = Mutex::new(proceed);
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let registry = McpRegistry::open(f.root.path())?.with_credentials(Arc::new(move |_| {
        if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 2 {
            let _ = entered.lock().unwrap().take().unwrap().send(());
            proceed
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))?;
        }
        Ok(Some("fixture".into()))
    }));
    f.api = Connectors::open(f.root.path(), Arc::new(|_| Ok(vec![])))?.with_registry(registry)?;
    f.server("connect").await?;
    let lease = f.lease("tool").await?;
    let (call, stop) = tokio::join!(
        f.send("a", Server::call(&lease, "never", "revalidation")),
        async {
            timeout(Duration::from_secs(3), started).await??;
            let shutdown = timeout(Duration::from_secs(1), f.api.shutdown()).await;
            let _ = done.send(());
            shutdown??;
            Ok::<_, anyhow::Error>(())
        }
    );
    stop?;
    assert!(call.is_err());
    assert_eq!(f.effects(), "");
    Ok(())
}

#[tokio::test]
async fn retirement_invalidates_leases_subscriptions_and_credentials_without_disabling_other_chats(
) -> Result<()> {
    let Some(f) = Server::open()? else {
        return Ok(());
    };
    f.server("connect").await?;
    let lease = f.lease("tool").await?;
    let resource = f.lease("resource").await?;
    f.send("a",json!({"type":"mcp-v2:invoke","mcp_request_id":"subscribe","operation":"subscribe","lease":resource})).await?;
    assert_eq!(f.api.configured_for_chat("a")?[0]["status"], "connected");
    assert_eq!(f.api.configured_for_chat("b")?[0]["status"], "disconnected");
    let registry = f.api.registry()?;
    let generation = registry.configured()?[0]["generation"].as_u64().unwrap();
    registry.subscribe_for("test", generation, "b", "fixture://sibling", true)?;
    let row = registry.resolve("a", vec![])?.remove(0);
    f.api.tombstone_chat("a").await?;
    f.api.tombstone_chat("a").await?;
    assert!(registry.subscriptions_for("test", "a")?.is_empty());
    assert_eq!(
        registry.subscriptions_for("test", "b")?,
        vec!["fixture://sibling"]
    );
    assert!(registry
        .subscribe_for("test", generation, "a", "fixture://late", true)
        .is_err());
    assert!(registry.materialize("a", &row).is_err());
    assert!(f.api.cached_catalog("a").is_err());
    assert!(f.server("reconnect").await.is_err());
    assert!(f
        .send("a", Server::call(&lease, "late", "after-retire"))
        .await
        .is_err());
    assert_eq!(f.effects(), "");
    f.api.shutdown().await?;
    let reopened = make_api(f.root.path(), f.credential.clone())?;
    assert!(reopened.configured_for_chat("a").is_err());
    assert_eq!(
        reopened.configured_for_chat("b")?[0]["status"],
        "disconnected"
    );
    let msg = json!({"chat_id":"a","request_id":"socket","type":"mcp-v2:server","server_id":"test","action":"connect",
        "approved_spec_digest":spec_digest("test",&f.spec)?,"spec":f.spec});
    assert!(reopened
        .control("a", f.root.path(), &msg, &Cancellation::default())
        .await
        .is_err());
    assert_eq!(f.effects(), "");
    reopened.shutdown().await
}
