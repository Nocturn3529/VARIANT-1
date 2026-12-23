use anyhow::{Context, Result};
use axum::{extract::State, routing::post, Json};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::{tempdir, TempDir};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{sleep, timeout},
};
use variant1_host::{
    credentials::CredentialStore,
    gateway::{Gateway, Links, MessagingCredentials, Router},
};
use variant1_runtime::extensions::{Extensions, PluginWorkers};

const PACKAGE: &str = "com.example.gateway-fixture";
const WAIT: Duration = Duration::from_secs(10);
const SECRET: &str = "local-fake-gateway-credential-";

type Exchange = (Value, oneshot::Sender<Value>);

async fn handler(
    State(tx): State<mpsc::UnboundedSender<Exchange>>,
    Json(data): Json<Value>,
) -> Json<Value> {
    let (sender, receiver) = oneshot::channel();
    tx.send((data, sender)).unwrap();
    Json(receiver.await.unwrap_or(Value::Null))
}

struct Fixture {
    temp: TempDir,
    _api: Server,
    gateway: Gateway,
    credentials: MessagingCredentials,
    extensions: Extensions,
    workers: PluginWorkers,
    grant: Value,
    inbox: mpsc::UnboundedReceiver<Exchange>,
    messages: Arc<Mutex<Vec<String>>>,
}

struct Server(JoinHandle<()>);

impl Drop for Server {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Fixture {
    async fn new() -> Result<Option<Self>> {
        let python = std::env::var_os("VARIANT1_TEST_PYTHON")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .join(if cfg!(windows) {
                        "worker/.venv/Scripts/python.exe"
                    } else {
                        "worker/.venv/bin/python"
                    })
            });
        if !python.is_file() {
            eprintln!("Skipping real plugin worker fixture without the worker environment");
            return Ok(None);
        }
        let temp = tempdir()?;
        let root = temp.path();
        let key = root.join("key");
        #[cfg(unix)]
        {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&key)?
                .write_all(fernet::Fernet::generate_key().as_bytes())?;
        }
        let credentials = MessagingCredentials::open(root, Arc::new(CredentialStore::open(&key)?))?;
        credentials.set("slack", "SLACK_BOT_TOKEN", &format!("{SECRET}1"))?;
        credentials.set("slack", "SLACK_APP_TOKEN", &format!("{SECRET}app"))?;
        credentials.set("discord", "", &format!("{SECRET}other"))?;
        let gateway = Gateway::open(root)?.with_credentials(credentials.operator())?;
        fs::write(
            root.join("config/messaging.json"),
            json!({
                "enabled":true,"adapters":{"slack":{
                    "enabled":true,"allowed_users":["u"],"prefix":"!",
                    "fields":{"SLACK_HOME_CHANNEL":"local","hidden":"private-test-configuration"},
                    "token":"private-test-configuration"
                }}
            })
            .to_string(),
        )?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let (tx, inbox) = mpsc::unbounded_channel();
        let app = axum::Router::new()
            .route("/exchange", post(handler))
            .with_state(tx);
        let port = listener.local_addr()?.port();
        let api = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let extensions = Extensions::open(root, "0.1.0", vec![])?.with_python(python)?;
        let source = root.join("fixture");
        fs::create_dir(&source)?;
        let manifest = json!({
            "schema_version":2,"id":PACKAGE,"name":"Test adapter","version":"1.0.0",
            "entrypoints":{"python":{"module":"demo"}},
            "contributes":{"messaging_adapters":[{
                "id":"chat","handler":"demo:chat","adapter_name":"slack","poll_interval_s":1.0,
                "deadline_s":10,"effect_class":"external_effect"
            }]}
        });
        fs::write(source.join("variant1.plugin.json"), manifest.to_string())?;
        let code=r#"import http.client, json, os

def chat(arguments, context):
    args = dict(arguments)
    token = args.pop("token")
    credentials = args.pop("credentials")
    assert token in ("local-fake-gateway-credential-1", "local-fake-gateway-credential-2")
    assert credentials == {"SLACK_BOT_TOKEN":token,"SLACK_APP_TOKEN":"local-fake-gateway-credential-app"}
    assert context["surface"] == "messaging" and context["adapter"] == "slack"
    assert "private-test-configuration" not in str(args)
    args["revision"] = int(token[-1])
    conn = http.client.HTTPConnection("127.0.0.1", PORT, timeout=9)
    conn.request("POST","/exchange",json.dumps(args),{"content-type":"application/json"})
    result = json.load(conn.getresponse())
    conn.close()
    if result.get("crash"):
        os._exit(97)
    result["ignored_echo"] = token
    return result
"#.replace("PORT",&port.to_string());
        fs::write(source.join("demo.py"), code)?;
        let package = extensions.install(&source, true, &|| false)?;
        let grant = json!({"adapter":"slack","package_id":PACKAGE,"package_digest":package["package_digest"],"contribution_id":"chat"});
        let workers = PluginWorkers::open(extensions.clone())?;
        Ok(Some(Self {
            temp,
            _api: Server(api),
            gateway,
            credentials,
            extensions,
            workers,
            grant,
            inbox,
            messages: Arc::default(),
        }))
    }

    fn router(&self) -> Router {
        let received = self.messages.clone();
        Router {
            create: Arc::new(|route| {
                Box::pin(async move {
                    assert_eq!(route.key(), "slack:room");
                    Ok("session".into())
                })
            }),
            dispatch: Arc::new(move |turn| {
                assert_eq!(turn.ticket.user_id, "u");
                assert_eq!(turn.ticket.session_id, "session");
                assert_eq!(turn.ticket.route.key(), "slack:room");
                received.lock().unwrap().push(turn.text.clone());
                Box::pin(async move { Ok(format!("answer {}", turn.text)) })
            }),
            lookup: Arc::new(|_| panic!("no turns should need reconciliation")),
        }
    }

    async fn start_with(&self, grants: Value) -> Result<Links> {
        self.gateway
            .start_plugin_links(
                self.router(),
                &self.credentials,
                &self.extensions,
                &self.workers,
                &grants,
            )
            .await
    }

    async fn start(&self) -> Result<Links> {
        self.start_with(json!([self.grant])).await
    }

    async fn next(&mut self, operation: &str) -> Result<Exchange> {
        let (args, response) = timeout(WAIT, self.inbox.recv())
            .await?
            .context("no plugin exchange")?;
        assert_eq!(args["operation"], operation);
        Ok((args, response))
    }

    async fn poll(&mut self, cursor: i64, revision: u64, result: Value) -> Result<()> {
        let (request, reply) = self.next("poll").await?;
        assert_eq!(request["cursor"], cursor);
        assert_eq!(request["revision"], revision);
        reply.send(result).unwrap();
        Ok(())
    }

    async fn request(&self, msg: Value) -> Result<Vec<Value>> {
        let frames = self.gateway.handle(&msg, false).await.unwrap();
        assert!(!json!(frames).to_string().contains(SECRET));
        Ok(frames)
    }

    async fn wait(&self, check: impl Fn(&Value) -> bool) -> Result<()> {
        timeout(WAIT, async {
            loop {
                let frames = self.request(json!({"type":"messaging:get"})).await?;
                let row = frames[0]["adapters"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|v| v["id"] == "slack")
                    .unwrap();
                if check(row) {
                    return Ok::<_, anyhow::Error>(());
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await?
    }

    fn db(&self) -> Result<Connection> {
        Ok(Connection::open_with_flags(
            self.temp.path().join("config/messaging.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?)
    }

    fn cursor(&self) -> Result<i64> {
        Ok(self.db()?.query_row(
            "SELECT cursor FROM messaging_adapter_cursor WHERE adapter='slack'",
            [],
            |row| row.get(0),
        )?)
    }

    async fn delivered(&self, count: i64) -> Result<()> {
        timeout(WAIT, async {
            while self.db()?.query_row(
                "SELECT COUNT(*) FROM messaging_outbox WHERE status='delivered'",
                [],
                |r| r.get::<_, i64>(0),
            )? != count
            {
                sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await?
    }

    fn check_private(&self) -> Result<()> {
        let records = self.workers.operations(100)?;
        let serialized = json!(records).to_string();
        assert!(!serialized.contains("private-test-configuration") && !serialized.contains(SECRET));
        for row in records {
            assert!(row["arguments"].get("token").is_none());
            assert!(row["arguments"].get("credentials").is_none());
            assert_eq!(row["effect_class"], "external_effect");
            assert!(row["attempt_count"].as_i64().unwrap() <= 1);
        }
        Ok(())
    }
}

fn inbound(id: &str) -> Value {
    json!({"message_id":id,"conversation_id":"room","user_id":"u","text":format!("! hello {id} Ω"),"reply_to":"parent"})
}

fn batch(cursor: i64, messages: Value) -> Value {
    json!({"principal_id":"account","cursor":cursor,"messages":messages})
}

fn confirm(id: &str) -> Value {
    json!({"principal_id":"account","conversation_id":"room","message_id":format!("reply-{id}"),"request_message_id":id})
}

#[tokio::test]
async fn real_plugin_delivers_once_rotates_key_and_resumes_cursor() -> Result<()> {
    let Some(mut f) = Fixture::new().await? else {
        return Ok(());
    };
    let links = f.start().await?;
    let mut denied = inbound("denied");
    denied["user_id"] = "someone".into();
    f.poll(0, 1, batch(9, json!([denied, inbound("1"), inbound("1")])))
        .await?;
    let (request, reply) = f.next("send_text").await?;
    assert_eq!(request["text"], "answer hello 1 Ω");
    assert_eq!(request["message_id"], "1");
    assert_eq!(request["principal_id"], "account");
    assert_eq!(request["conversation_id"], "room");
    assert_eq!(request["reply_to"], "parent");
    reply.send(confirm("1")).unwrap();
    f.delivered(1).await?;
    assert_eq!(f.cursor()?, 9);
    let frames = f
        .request(json!({"type":"messaging:credential:set","adapter":"slack",
        "field":"SLACK_BOT_TOKEN","value":format!("{SECRET}2"),"request_id":"rotate"}))
        .await?;
    assert!(frames
        .iter()
        .any(|m| m["accepted"] == true && m["request_id"] == "rotate"));
    f.wait(|row| row["running"] == false).await?;
    links.shutdown().await?;
    let links = f.start().await?;
    f.poll(9, 2, batch(12, json!([inbound("1"), inbound("2")])))
        .await?;
    let (request, reply) = f.next("send_text").await?;
    assert_eq!(request["revision"], 2);
    assert_eq!(request["text"], "answer hello 2 Ω");
    reply.send(confirm("2")).unwrap();
    f.delivered(2).await?;
    links.shutdown().await?;
    assert_eq!(*f.messages.lock().unwrap(), ["hello 1 Ω", "hello 2 Ω"]);
    assert_eq!(f.cursor()?, 12);
    f.check_private()?;
    f.workers.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn refuses_grant_drift_chat_pins_disabled_adapters_and_unbound_history() -> Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    for (field, value) in [
        ("adapter", "telegram"),
        ("adapter", "discord"),
        ("adapter", "room"),
        ("package_id", "other"),
        ("contribution_id", "other"),
        ("extra", "other"),
        ("package_digest", "dev:unpinned"),
        ("package_digest", &"1".repeat(64)),
    ] {
        let mut grant = f.grant.clone();
        grant[field] = value.into();
        assert!(f.start_with(json!([grant])).await.is_err());
    }
    assert!(f.start_with(json!([])).await.is_err());
    assert!(f.start_with(json!([f.grant, f.grant])).await.is_err());
    f.request(json!({"type":"messaging:set","adapter":"slack","enabled":false}))
        .await?;
    f.start().await?.shutdown().await?;
    f.request(json!({"type":"messaging:set","adapter":"slack","enabled":true}))
        .await?;
    f.request(json!({"type":"messaging:set","enabled":false}))
        .await?;
    f.start().await?.shutdown().await?;
    f.request(json!({"type":"messaging:set","enabled":true}))
        .await?;
    f.extensions.pin("pinned", PACKAGE, "")?;
    f.extensions.deactivate(PACKAGE, true)?;
    assert_eq!(
        f.extensions
            .resolved_contributions("messaging_adapters", "pinned")?
            .len(),
        1
    );
    assert!(f.start().await.is_err());
    f.extensions.activate(PACKAGE, "1.0.0", "")?;
    let proof = [42u8; 32];
    let old = f.gateway.transport("slack", &proof)?;
    old.receive_with_cursor(&proof, &inbound("old"), Some(42))
        .await?;
    drop(old);
    let links = f.start().await?;
    f.wait(|row| row["running"] == false && row["connected"] == false && row["last_error"] != "")
        .await?;
    links.shutdown().await?;
    assert!(f.messages.lock().unwrap().is_empty());
    assert_eq!(f.cursor()?, 42);
    assert!(f.workers.operations(10)?.is_empty());
    f.workers.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn account_change_on_resume_preserves_prior_binding_and_history() -> Result<()> {
    let Some(mut f) = Fixture::new().await? else {
        return Ok(());
    };
    let links = f.start().await?;
    f.poll(0, 1, batch(4, json!([]))).await?;
    f.wait(|row| row["connected"] == true).await?;
    links.shutdown().await?;
    f.credentials.set("slack", "", &format!("{SECRET}2"))?;
    let links = f.start().await?;
    let mut foreign = batch(7, json!([inbound("wrong-account")]));
    foreign["principal_id"] = "foreign".into();
    f.poll(4, 2, foreign).await?;
    f.wait(|row| row["running"] == false && row["last_error"] != "")
        .await?;
    links.shutdown().await?;
    assert_eq!(f.cursor()?, 4);
    assert!(f.messages.lock().unwrap().is_empty());
    assert_eq!(
        f.db()?
            .query_row("SELECT COUNT(*) FROM messaging_ingress", [], |r| r
                .get::<_, i64>(0))?,
        0
    );
    f.workers.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn loss_or_foreign_receipt_does_not_replay_a_send_after_reboot() -> Result<()> {
    for mode in ["foreign", "crash", "cancel"] {
        let Some(mut f) = Fixture::new().await? else {
            return Ok(());
        };
        let links = f.start().await?;
        f.poll(0, 1, batch(3, json!([inbound("1")]))).await?;
        let (_, reply) = f.next("send_text").await?;
        match mode {
            "foreign" => {
                let mut foreign = confirm("1");
                foreign["conversation_id"] = "other".into();
                reply.send(foreign).unwrap();
            }
            "crash" => reply.send(json!({"crash":true})).unwrap(),
            "cancel" => {
                f.request(json!({"type":"messaging:set","adapter":"slack","enabled":false}))
                    .await?;
                links.shutdown().await?;
                let _ = reply.send(confirm("1"));
                f.request(json!({"type":"messaging:set","adapter":"slack","enabled":true}))
                    .await?;
            }
            _ => unreachable!(),
        }
        f.wait(|row| row["running"] == false).await?;
        links.shutdown().await?;
        f.workers.shutdown().await;
        f.check_private()?;
        f.gateway = Gateway::open(f.temp.path())?.with_credentials(f.credentials.operator())?;
        drop(f.workers);
        f.workers = PluginWorkers::open(f.extensions.clone())?;
        let links = f.start().await?;
        f.poll(3, 1, batch(4, json!([inbound("1")]))).await?;
        f.wait(|row| row["connected"] == true).await?;
        let (request, reply) = f.next("poll").await?;
        assert_eq!(request["cursor"], 4);
        reply.send(batch(5, json!([]))).unwrap();
        links.shutdown().await?;
        assert_eq!(*f.messages.lock().unwrap(), ["hello 1 Ω"]);
        let (status,confirmed,receipt):(String,i64,String)=f.db()?.query_row(
            "SELECT status, confirmed_chars,(SELECT receipt FROM messaging_native_delivery) FROM messaging_outbox",
            [],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
        assert_eq!(
            (status.as_str(), confirmed, receipt.as_str()),
            ("unknown_effect", 0, "")
        );
        assert_eq!(
            f.workers
                .operations(100)?
                .iter()
                .filter(|row| row["arguments"]["operation"] == "send_text")
                .count(),
            1
        );
        f.workers.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn deactivation_token_changes_and_disable_discard_late_poll_results() -> Result<()> {
    for reason in ["catalog", "rotate", "clear", "outside", "disabled"] {
        let Some(mut f) = Fixture::new().await? else {
            return Ok(());
        };
        let links = f.start().await?;
        let (_, reply) = f.next("poll").await?;
        f.wait(|row| {
            row["running"] == true
                && row["extension"] == true
                && row["package_id"] == PACKAGE
                && row["package_digest"] == f.grant["package_digest"]
                && row["contribution_id"] == "chat"
        })
        .await?;
        match reason {
            "catalog" => {
                f.extensions.deactivate(PACKAGE, true)?;
            }
            "rotate" => {
                f.request(json!({"type":"messaging:credential:set","adapter":"slack","token":format!("{SECRET}2")})).await?;
            }
            "clear" => {
                f.request(json!({"type":"messaging:credential:clear","adapter":"slack"}))
                    .await?;
            }
            "outside" => {
                f.credentials.set("slack", "", &format!("{SECRET}2"))?;
            }
            "disabled" => {
                f.request(json!({"type":"messaging:set","enabled":false}))
                    .await?;
            }
            _ => unreachable!(),
        }
        f.wait(|row| row["running"] == false).await?;
        links.shutdown().await?;
        let _ = reply.send(batch(1, json!([inbound("late")])));
        f.workers.shutdown().await;
        assert!(f.messages.lock().unwrap().is_empty());
        assert_eq!(
            f.db()?
                .query_row("SELECT COUNT(*) FROM messaging_ingress", [], |r| r
                    .get::<_, usize>(0))?,
            0
        );
        assert!(f.cursor().is_err());
        f.check_private()?;
    }
    Ok(())
}

#[tokio::test]
async fn malformed_or_spoofed_batches_do_not_advance_or_route_a_prefix() -> Result<()> {
    for mode in ["foreign", "oversized", "invalid"] {
        let Some(mut f) = Fixture::new().await? else {
            return Ok(());
        };
        let links = f.start().await?;
        let mut messages = vec![inbound("accepted"), inbound("tail")];
        match mode {
            "foreign" => messages[1]["adapter"] = "telegram".into(),
            "oversized" => messages.resize(501, inbound("tail")),
            "invalid" => messages[1]["message_id"] = Value::Null,
            _ => unreachable!(),
        }
        f.poll(0, 1, batch(1, json!(messages))).await?;
        f.wait(|row| row["running"] == false && row["last_error"] != "")
            .await?;
        links.shutdown().await?;
        assert!(f.messages.lock().unwrap().is_empty());
        assert_eq!(
            f.db()?
                .query_row("SELECT COUNT(*) FROM messaging_ingress", [], |r| r
                    .get::<_, usize>(0))?,
            0
        );
        assert!(f.cursor().is_err());
        f.workers.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn lost_poll_stays_unknown_when_worker_ledger_reopens() -> Result<()> {
    let Some(mut f) = Fixture::new().await? else {
        return Ok(());
    };
    let links = f.start().await?;
    f.poll(0, 1, json!({"crash":true})).await?;
    f.wait(|row| row["running"] == false && row["last_error"] != "")
        .await?;
    links.shutdown().await?;
    f.workers.shutdown().await;
    f.gateway = Gateway::open(f.temp.path())?.with_credentials(f.credentials.operator())?;
    drop(f.workers);
    f.workers = PluginWorkers::open(f.extensions.clone())?;
    let links = f.start().await?;
    f.wait(|row| row["running"] == false && row["last_error"] != "")
        .await?;
    links.shutdown().await?;
    assert!(f.inbox.try_recv().is_err());
    assert!(f.cursor().is_err());
    let records = f.workers.operations(100)?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["status"], "unknown_effect");
    assert_eq!(records[0]["attempt_count"], 1);
    f.workers.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn graceful_exit_retains_an_inflight_poll_receipt_without_forwarding() -> Result<()> {
    let Some(mut f) = Fixture::new().await? else {
        return Ok(());
    };
    let links = f.start().await?;
    let (first, reply) = f.next("poll").await?;
    assert_eq!(first["cursor"], 0);
    let (shutdown, _) = tokio::join!(biased; links.shutdown(), async {
        sleep(Duration::from_millis(100)).await;
        reply.send(batch(6, json!([inbound("pending")]))).unwrap();
    });
    shutdown?;
    f.workers.shutdown().await;
    assert!(f.cursor().is_err());
    assert!(f.messages.lock().unwrap().is_empty());
    assert!(f.inbox.try_recv().is_err());
    let receipts = f.workers.operations(100)?;
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["status"], "succeeded");
    assert_eq!(receipts[0]["attempt_count"], 1);
    f.gateway = Gateway::open(f.temp.path())?.with_credentials(f.credentials.operator())?;
    drop(f.workers);
    f.workers = PluginWorkers::open(f.extensions.clone())?;
    let next = f.start().await?;
    f.poll(6, 1, batch(7, json!([]))).await?;
    let (send, receipt) = f.next("send_text").await?;
    assert_eq!(send["message_id"], "pending");
    receipt.send(confirm("pending")).unwrap();
    f.delivered(1).await?;
    next.shutdown().await?;
    assert_eq!(*f.messages.lock().unwrap(), ["hello pending Ω"]);
    assert_eq!(f.cursor()?, 7);
    f.workers.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn joined_gateway_stops_return_before_a_held_poll_completes() -> Result<()> {
    let Some(mut f) = Fixture::new().await? else {
        return Ok(());
    };
    let plugins = f.start().await?;
    let direct = f
        .gateway
        .start_links(f.router(), Arc::new(|_| Ok(None)))
        .await?;
    let (_, reply) = f.next("poll").await?;
    let (a, b) = timeout(Duration::from_secs(3), async {
        tokio::join!(direct.shutdown(), plugins.shutdown())
    })
    .await?;
    a?;
    b?;
    let _ = reply.send(batch(1, json!([inbound("late")])));
    f.workers.shutdown().await;
    assert!(f.messages.lock().unwrap().is_empty());
    assert!(f.cursor().is_err());
    assert_eq!(f.workers.state()["workers"], json!([]));
    assert_eq!(f.workers.state()["inflight"], 0);
    let records = f.workers.operations(100)?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["status"], "unknown_effect");
    Ok(())
}
