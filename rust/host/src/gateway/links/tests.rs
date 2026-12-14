mod identity;
mod media_cases;

use super::*;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, Uri},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::SinkExt;
use std::{
    fs,
    future::pending,
    net::SocketAddr,
    sync::{atomic::AtomicUsize, Mutex as StdMutex},
};
use tempfile::{tempdir, TempDir};
use tokio::{net::TcpListener, time::timeout};
use tokio_tungstenite::{accept_async, tungstenite::Message};

const SECRET: &str = "931:private-test-mark";
const WAIT: Duration = Duration::from_secs(8);

#[derive(Default)]
struct Requests {
    mode: AtomicUsize,
    posts: StdMutex<Vec<Value>>,
    identity: AtomicUsize,
    offset: AtomicUsize,
    invalid: AtomicBool,
    dispatched: AtomicUsize,
    redirected: AtomicUsize,
}
struct Api {
    seen: Arc<Requests>,
    address: SocketAddr,
    server: JoinHandle<()>,
}
impl Drop for Api {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Api {
    fn endpoints(&self) -> Endpoints {
        Endpoints::Loopback(self.address, self.address)
    }
    async fn start() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let seen = Arc::new(Requests::default());
        let app = axum::Router::new().fallback(reply).with_state(seen.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Ok(Self {
            seen,
            address,
            server,
        })
    }
    fn router(&self) -> Router {
        let seen = self.seen.clone();
        Router {
            create: Arc::new(|key| Box::pin(async move { Ok(format!("chat_{}", key.key())) })),
            dispatch: Arc::new(move |turn| {
                if turn.ticket.user_id != "7"
                    || turn.text != "hello"
                    || turn.ticket.session_id != format!("chat_{}", turn.ticket.route.key())
                {
                    seen.invalid.store(true, Ordering::SeqCst);
                }
                seen.dispatched.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move { Ok("reply Ω".into()) })
            }),
            lookup: Arc::new(|_| panic!("no ambiguous turns expected")),
        }
    }
}

async fn reply(
    State(seen): State<Arc<Requests>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mode = seen.mode.load(Ordering::SeqCst);
    let path = uri.path();
    if path == "/redirected" {
        seen.redirected.fetch_add(1, Ordering::SeqCst);
        return StatusCode::FORBIDDEN.into_response();
    }
    let telegram = path.starts_with("/bot");
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
    if (telegram && (!path.starts_with(&format!("/bot{SECRET}/")) || auth.is_some()))
        || (!telegram && auth != Some(format!("Bot {SECRET}").as_str()))
    {
        seen.invalid.store(true, Ordering::SeqCst);
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if path.ends_with("/getMe") || path == "/api/v10/users/@me" {
        seen.identity.fetch_add(1, Ordering::SeqCst);
        if mode == 3 {
            return (StatusCode::FOUND, [("location", "/redirected")], SECRET).into_response();
        }
        if mode == 4 {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"description":SECRET})),
            )
                .into_response();
        }
        if telegram {
            return Json(json!({"ok":true,"result":{"id":if mode==5{33}else{99},"is_bot":true}}))
                .into_response();
        }
        return Json(json!({"id":"99","bot":true})).into_response();
    }
    if path.ends_with("/getUpdates") {
        let query = uri.query().unwrap_or("");
        let offset = query
            .split('&')
            .find_map(|p| p.strip_prefix("offset="))
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(usize::MAX);
        seen.offset.store(offset, Ordering::SeqCst);
        if offset > 0 {
            return pending().await;
        }
        let item = |i: i64, user: i64, text: &str| {
            json!({"update_id":i,"message":{"message_id":i,"chat":{"id":-9,"type":"supergroup"},
            "from":{"id":user,"username":"local"},"is_topic_message":true,"message_thread_id":12,"text":text}})
        };
        return Json(json!({"ok":true,"result":[item(13,7,"! hello"),item(10,9,"! denied"),item(11,7,"wrong prefix"),
            {"update_id":12,"poll":{"text":"ignored"}},item(13,7,"! hello")]})).into_response();
    }
    if path.ends_with("/sendMessage") || path == "/api/v10/channels/90/messages" {
        let attempt = {
            let mut posts = seen.posts.lock().unwrap();
            posts.push(serde_json::from_slice(&body).unwrap());
            posts.len()
        };
        if mode == 1 {
            return pending().await;
        }
        if mode == 2 && attempt == 1 {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"ok":false,"error_code":429,"parameters":{"retry_after":1}})),
            )
                .into_response();
        }
        if telegram {
            return Json(
                json!({"ok":true,"result":{"message_id":64,"from":{"id":99},"message_thread_id":12,
                "chat":{"id":if mode==6{-66}else{-9}},"reply_to_message":{"message_id":13}}}),
            )
            .into_response();
        }
        return Json(json!({"id":"93","channel_id":"90","author":{"id":"99"},"message_reference":{"message_id":"74"}})).into_response();
    }
    seen.invalid.store(true, Ordering::SeqCst);
    StatusCode::NOT_FOUND.into_response()
}

fn fixture(name: &str) -> Result<(TempDir, Gateway)> {
    let dir = tempdir()?;
    fs::create_dir(dir.path().join("config"))?;
    let cfg = json!({"enabled":true,"adapters":{(name):{"enabled":true,"allowed_users":["7"],"mention_only":true,"prefix":"!"}}});
    fs::write(dir.path().join("config/messaging.json"), cfg.to_string())?;
    let gateway = Gateway::open(dir.path())?;
    Ok((dir, gateway))
}
fn resolve(name: &'static str) -> CredentialResolver {
    Arc::new(move |key| {
        assert_eq!(name, key);
        Ok(Some(Zeroizing::new(SECRET.into())))
    })
}
async fn eventually(f: impl Fn() -> bool) {
    timeout(WAIT, async {
        while !f() {
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .expect("expected local adapter state was not reached");
}
async fn view(gw: &Gateway, name: &str) -> Value {
    let response = gw
        .handle(&json!({"type":"messaging:get"}), false)
        .await
        .unwrap();
    assert!(!response[0].to_string().contains(SECRET));
    response[0]["adapters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == name)
        .unwrap()
        .clone()
}
fn db(dir: &TempDir) -> Connection {
    Connection::open(dir.path().join("config/messaging.sqlite3")).unwrap()
}
fn delivered(db: &Connection) -> bool {
    db.query_row(
        "SELECT count(*) FROM messaging_outbox WHERE status='delivered'",
        [],
        |r| r.get::<_, u64>(0),
    )
    .unwrap()
        == 1
}

#[tokio::test]
async fn disabled_or_unconfigured_start_cannot_activate_from_chat() -> Result<()> {
    let api = Api::start().await?;
    let (_dir, gw) = fixture("telegram")?;
    let operations =
        |enabled| json!({"type":"messaging:set","adapter":"telegram","config":{"enabled":enabled}});
    gw.handle(&operations(false), false).await.unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let hit = calls.clone();
    let links = gw
        .start_with(
            api.router(),
            Arc::new(move |_| {
                hit.fetch_add(1, Ordering::SeqCst);
                Ok(Some(Zeroizing::new(SECRET.into())))
            }),
            api.endpoints(),
        )
        .await?;
    gw.handle(&operations(true), false).await.unwrap();
    let other = gw
        .start_with(api.router(), Arc::new(|_| Ok(None)), api.endpoints())
        .await?;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(view(&gw, "telegram").await["running"], false);
    other.shutdown().await?;
    links.shutdown().await?;
    let result = gw
        .start_with(
            api.router(),
            Arc::new(|_| anyhow::bail!("secret {SECRET}")),
            api.endpoints(),
        )
        .await;
    assert!(!result.err().unwrap().to_string().contains(SECRET));
    assert_eq!(api.seen.identity.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn explicit_telegram_start_rechecks_scope_and_stops_when_disabled() -> Result<()> {
    let api = Api::start().await?;
    let (dir, gw) = fixture("telegram")?;
    let links = gw
        .start_with(api.router(), resolve("telegram"), api.endpoints())
        .await?;
    let db = db(&dir);
    eventually(|| delivered(&db)).await;
    assert_eq!(api.seen.dispatched.load(Ordering::SeqCst), 1);
    assert_eq!(api.seen.offset.load(Ordering::SeqCst), 14);
    assert!(!api.seen.invalid.load(Ordering::SeqCst));
    assert_eq!(
        *api.seen.posts.lock().unwrap(),
        vec![
            json!({"chat_id":"-9","text":"reply Ω","message_thread_id":12,"reply_to_message_id":"13"})
        ]
    );
    assert_eq!(stored(&db, "telegram", "bot_user_id")?, "99");
    let doc = fs::read_to_string(dir.path().join("config/messaging.json"))?;
    assert!(!doc.contains(SECRET));
    assert_eq!(
        serde_json::from_str::<Value>(&doc)?["sessions"]["telegram:-9:topic:12"],
        "chat_telegram:-9:topic:12"
    );
    let status = view(&gw, "telegram").await;
    assert_eq!(status["connected"], true);
    assert_eq!(status["configured_fields"], json!(["TELEGRAM_BOT_TOKEN"]));
    for enabled in [false, true] {
        gw.handle(&json!({"type":"messaging:set","enabled":enabled}), false)
            .await
            .unwrap();
    }
    assert_eq!(view(&gw, "telegram").await["running"], false);
    timeout(Duration::from_secs(1), links.shutdown()).await??;
    assert_eq!(api.seen.identity.load(Ordering::SeqCst), 1);
    api.seen.mode.store(5, Ordering::SeqCst);
    let wrong = gw
        .start_with(api.router(), resolve("telegram"), api.endpoints())
        .await?;
    eventually(|| api.seen.identity.load(Ordering::SeqCst) == 2).await;
    timeout(WAIT, async {
        while view(&gw, "telegram").await["running"] == true {
            sleep(Duration::from_millis(20)).await
        }
    })
    .await?;
    assert_eq!(stored(&db, "telegram", "bot_user_id")?, "99");
    assert_eq!(api.seen.posts.lock().unwrap().len(), 1);
    wrong.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn interrupted_or_mismatched_telegram_receipts_are_never_replayed() -> Result<()> {
    for mode in [1, 6] {
        let api = Api::start().await?;
        api.seen.mode.store(mode, Ordering::SeqCst);
        let (dir, gw) = fixture("telegram")?;
        let links = gw
            .start_with(api.router(), resolve("telegram"), api.endpoints())
            .await?;
        eventually(|| !api.seen.posts.lock().unwrap().is_empty()).await;
        if mode == 6 {
            timeout(WAIT, async {
                while view(&gw, "telegram").await["last_error"] == "" {
                    sleep(Duration::from_millis(20)).await
                }
            })
            .await?;
        }
        timeout(Duration::from_secs(1), links.shutdown()).await??;
        drop((gw, links));
        let gw = Gateway::open(dir.path())?;
        api.seen.mode.store(0, Ordering::SeqCst);
        api.seen.offset.store(0, Ordering::SeqCst);
        let retry = gw
            .start_with(api.router(), resolve("telegram"), api.endpoints())
            .await?;
        eventually(|| api.seen.offset.load(Ordering::SeqCst) == 14).await;
        sleep(Duration::from_millis(400)).await;
        retry.shutdown().await?;
        let status: String =
            db(&dir).query_row("SELECT status FROM messaging_outbox", [], |r| r.get(0))?;
        assert_eq!(status, "unknown_effect");
        assert_eq!(api.seen.dispatched.load(Ordering::SeqCst), 1);
        assert_eq!(api.seen.posts.lock().unwrap().len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn provider_refusal_is_the_only_retry_and_redirects_cannot_gain_credentials() -> Result<()> {
    for mode in [2, 3, 4] {
        let api = Api::start().await?;
        api.seen.mode.store(mode, Ordering::SeqCst);
        let (dir, gw) = fixture("telegram")?;
        let links = gw
            .start_with(api.router(), resolve("telegram"), api.endpoints())
            .await?;
        eventually(|| api.seen.identity.load(Ordering::SeqCst) > 0).await;
        if mode == 2 {
            let db = db(&dir);
            eventually(|| delivered(&db)).await;
            assert_eq!(api.seen.posts.lock().unwrap().len(), 2);
            assert_eq!(api.seen.dispatched.load(Ordering::SeqCst), 1);
        } else {
            timeout(WAIT, async {
                while view(&gw, "telegram").await["running"] == true {
                    sleep(Duration::from_millis(20)).await
                }
            })
            .await?;
            assert_eq!(api.seen.redirected.load(Ordering::SeqCst), 0);
            assert_eq!(api.seen.dispatched.load(Ordering::SeqCst), 0);
            assert_eq!(api.seen.posts.lock().unwrap().len(), 0);
        }
        links.shutdown().await?;
    }
    Ok(())
}

#[test]
fn untrusted_discord_origins_and_attachments_are_denied() {
    for bad in [
        "ws://gateway.discord.gg",
        "wss://gateway.discord.gg.example.org",
        "wss://user@gateway.discord.gg",
        "wss://gateway.discord.gg:9000",
        "wss://gateway.discord.gg/path",
        "wss://gateway.discord.gg?user=1",
        "wss://127.0.0.1",
    ] {
        assert!(discord::origin(bad).is_err());
    }
    assert_eq!(
        discord::origin("wss://gateway-us-east1-b.discord.gg/").unwrap(),
        "wss://gateway-us-east1-b.discord.gg"
    );
    let attachment = json!({"author":{"id":"1"},"id":"1","channel_id":"1","content":"! media","attachments":[{"url":"ignored"}]});
    assert!(discord::message(&attachment, "2", false).is_none());
    let media = json!({"message":{"from":{"id":7},"message_id":55,"chat":{"id":-9},"photo":[{}],"text":"! hi"}});
    assert!(telegram::message(&media).is_none());
}

type Ws = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

async fn send(ws: &mut Ws, data: Value) -> Result<()> {
    ws.send(Message::Text(data.to_string().into())).await?;
    Ok(())
}
async fn next(ws: &mut Ws) -> Result<Value> {
    let item = timeout(WAIT, ws.next())
        .await?
        .context("test peer left")??;
    Ok(serde_json::from_str(item.to_text()?)?)
}
async fn open(ws: &TcpListener, seq: Option<u64>) -> Result<Ws> {
    let (stream, _) = timeout(WAIT, ws.accept()).await??;
    let mut socket = accept_async(stream).await?;
    send(
        &mut socket,
        json!({"op":10,"d":{"heartbeat_interval":2000}}),
    )
    .await?;
    let data = next(&mut socket).await?;
    assert!(data["d"]["token"] == SECRET);
    if let Some(seq) = seq {
        assert_eq!(data["op"], 6);
        assert_eq!(data["d"]["session_id"], "session-1");
        assert_eq!(data["d"]["seq"], seq);
    } else {
        assert_eq!(data["op"], 2);
        assert_eq!(data["d"]["intents"], 512 | 4096 | 32768);
    }
    Ok(socket)
}

fn received(seq: u64, id: &str, user: &str, mention: bool) -> Value {
    let mentions = if mention {
        json!([{"id":"99"}])
    } else {
        json!([])
    };
    json!({"op":0,"s":seq,"t":"MESSAGE_CREATE","d":{
        "id":id,"guild_id":"8","channel_id":"90","author":{"id":user,"username":"local"},
        "content":"<@!99> ! hello","mentions":mentions,"attachments":[]}})
}

#[tokio::test]
async fn discord_resumes_only_after_durable_acceptance_and_never_reposts() -> Result<()> {
    let api = Api::start().await?;
    let ws = TcpListener::bind("127.0.0.1:0").await?;
    let endpoints = Endpoints::Loopback(api.address, ws.local_addr()?);
    let (dir, gw) = fixture("discord")?;
    let links = gw
        .start_with(api.router(), resolve("discord"), endpoints)
        .await?;
    let mut stream = open(&ws, None).await?;
    send(
        &mut stream,
        json!({"op":0,"s":1,"t":"READY","d":{"session_id":"session-1",
        "user":{"id":"99"},"resume_gateway_url":"wss://gateway-us-east1-b.discord.gg"}}),
    )
    .await?;
    send(&mut stream, received(2, "71", "7", false)).await?;
    send(&mut stream, received(3, "72", "99", true)).await?;
    send(&mut stream, received(4, "73", "8", true)).await?;
    send(&mut stream, received(5, "74", "7", true)).await?;
    send(&mut stream, received(6, "74", "7", true)).await?;
    send(&mut stream, json!({"op":1,"d":null})).await?;
    assert_eq!(next(&mut stream).await?, json!({"op":1,"d":6}));
    send(&mut stream, json!({"op":11})).await?;
    let conn = db(&dir);
    eventually(|| delivered(&conn)).await;
    assert_eq!(api.seen.dispatched.load(Ordering::SeqCst), 1);
    assert!(!api.seen.invalid.load(Ordering::SeqCst));
    assert_eq!(
        *api.seen.posts.lock().unwrap(),
        vec![json!({"content":"reply Ω",
        "message_reference":{"message_id":"74","fail_if_not_exists":false},
        "allowed_mentions":{"parse":[],"replied_user":false}})]
    );
    let state = view(&gw, "discord").await;
    assert_eq!(state["connected"], true);
    assert_eq!(state["configured_fields"], json!(["DISCORD_BOT_TOKEN"]));
    send(&mut stream, json!({"op":7})).await?;
    let mut resumed = open(&ws, Some(6)).await?;
    send(&mut resumed, received(7, "74", "7", true)).await?;
    send(&mut resumed, json!({"op":0,"s":8,"t":"RESUMED","d":{}})).await?;
    eventually(|| stored(&conn, "discord", "sequence").unwrap() == 8).await;
    timeout(Duration::from_secs(1), links.shutdown()).await??;
    drop((gw, links));
    let fresh = Gateway::open(dir.path())?;
    let restart = fresh
        .start_with(api.router(), resolve("discord"), endpoints)
        .await?;
    let mut resumed = open(&ws, Some(8)).await?;
    send(&mut resumed, json!({"op":9,"d":false})).await?;
    let mut identified = open(&ws, None).await?;
    assert_eq!(stored(&conn, "discord", "session_id")?, "");
    assert_eq!(stored(&conn, "discord", "sequence")?, Value::Null);
    send(
        &mut identified,
        json!({"op":0,"s":1,"t":"READY","d":{"session_id":"other",
        "user":{"id":"99"},"resume_gateway_url":"wss://gateway.discord.gg"}}),
    )
    .await?;
    send(&mut identified, received(2, "74", "7", true)).await?;
    eventually(|| stored(&conn, "discord", "sequence").unwrap() == 2).await;
    sleep(Duration::from_millis(300)).await;
    restart.shutdown().await?;
    assert_eq!(api.seen.posts.lock().unwrap().len(), 1);
    assert_eq!(api.seen.dispatched.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn malformed_or_foreign_discord_sessions_do_not_activate() -> Result<()> {
    let api = Api::start().await?;
    let ws = TcpListener::bind("127.0.0.1:0").await?;
    let endpoints = Endpoints::Loopback(api.address, ws.local_addr()?);
    let (dir, gw) = fixture("discord")?;
    let links = gw
        .start_with(api.router(), resolve("discord"), endpoints)
        .await?;
    let mut stream = open(&ws, None).await?;
    send(
        &mut stream,
        json!({"op":0,"s":1,"t":"READY","d":{"session_id":"foreign",
        "user":{"id":"98"},"resume_gateway_url":"wss://gateway.discord.gg"}}),
    )
    .await?;
    let mut bad = open(&ws, None).await?;
    send(
        &mut bad,
        json!({"op":0,"s":1,"t":"READY","d":{"session_id":"untrusted",
        "user":{"id":"99"},"resume_gateway_url":"ws://127.0.0.1"}}),
    )
    .await?;
    let _next = open(&ws, None).await?;
    let conn = db(&dir);
    assert!(stored(&conn, "discord", "session_id")?.is_null());
    assert_eq!(view(&gw, "discord").await["connected"], false);
    assert_eq!(api.seen.dispatched.load(Ordering::SeqCst), 0);
    links.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn cancellation_mid_turn_uses_only_durable_lookup_on_restart() -> Result<()> {
    let api = Api::start().await?;
    let (dir, gw) = fixture("telegram")?;
    let mut router = api.router();
    let entered = Arc::new(Notify::new());
    let signal = entered.clone();
    router.dispatch = Arc::new(move |turn| {
        assert_eq!(turn.ticket.message_id, "13");
        signal.notify_one();
        Box::pin(pending())
    });
    let links = gw
        .start_with(router, resolve("telegram"), api.endpoints())
        .await?;
    timeout(WAIT, entered.notified()).await?;
    timeout(Duration::from_secs(1), links.shutdown()).await??;
    drop((gw, links));
    let gw = Gateway::open(dir.path())?;
    let mut resumed = api.router();
    resumed.create = Arc::new(|_| panic!("must reuse the original route"));
    resumed.dispatch = Arc::new(|_| panic!("must not replay an interrupted turn"));
    resumed.lookup = Arc::new(|ticket| {
        assert_eq!(ticket.message_id, "13");
        assert_eq!(ticket.session_id, "chat_telegram:-9:topic:12");
        Box::pin(async { Ok(Some("previously completed".into())) })
    });
    let links = gw
        .start_with(resumed, resolve("telegram"), api.endpoints())
        .await?;
    let conn = db(&dir);
    eventually(|| delivered(&conn)).await;
    assert_eq!(
        api.seen.posts.lock().unwrap()[0]["text"],
        "previously completed"
    );
    links.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn discord_credential_rejection_stops_the_link_without_echo_or_redispatch() -> Result<()> {
    use tokio_tungstenite::tungstenite::protocol::{frame::coding::CloseCode, CloseFrame};
    let api = Api::start().await?;
    let ws = TcpListener::bind("127.0.0.1:0").await?;
    let (dir, gw) = fixture("discord")?;
    let links = gw
        .start_with(
            api.router(),
            resolve("discord"),
            Endpoints::Loopback(api.address, ws.local_addr()?),
        )
        .await?;
    let mut socket = open(&ws, None).await?;
    socket
        .send(Message::Close(Some(CloseFrame {
            code: CloseCode::from(4004),
            reason: SECRET.into(),
        })))
        .await?;
    timeout(WAIT, async {
        while view(&gw, "discord").await["running"] == true {
            sleep(Duration::from_millis(20)).await
        }
    })
    .await?;
    assert!(timeout(Duration::from_millis(150), ws.accept())
        .await
        .is_err());
    assert!(stored(&db(&dir), "discord", "session_id")?.is_null());
    assert_eq!(api.seen.dispatched.load(Ordering::SeqCst), 0);
    links.shutdown().await?;
    Ok(())
}

fn configured(
    root: &TempDir,
    gw: Gateway,
) -> Result<(Gateway, crate::gateway::MessagingCredentials)> {
    use crate::{credentials::CredentialStore, gateway::MessagingCredentials};
    let key = root.path().join("private-key");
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
    let credentials =
        MessagingCredentials::open(root.path(), Arc::new(CredentialStore::open(&key)?))?;
    credentials.set("telegram", "TELEGRAM_BOT_TOKEN", SECRET)?;
    Ok((gw.with_credentials(credentials.operator())?, credentials))
}

#[tokio::test]
async fn removing_live_credential_stops_link_and_does_not_implicitly_reactivate() -> Result<()> {
    let api = Api::start().await?;
    let (dir, gw) = fixture("telegram")?;
    let (gw, credentials) = configured(&dir, gw)?;
    let links = gw
        .start_with(api.router(), credentials.resolver(), api.endpoints())
        .await?;
    let conn = db(&dir);
    eventually(|| delivered(&conn)).await;
    assert_eq!(view(&gw, "discord").await["runtime_available"], true);
    assert_eq!(view(&gw, "discord").await["running"], false);
    let cleared = gw
        .handle(
            &json!({"type":"messaging:credential:clear","adapter":"telegram",
        "field":"TELEGRAM_BOT_TOKEN","request_id":"old"}),
            false,
        )
        .await
        .unwrap();
    assert_eq!(cleared[1]["accepted"], true);
    assert!(cleared[1]["error"].as_str().unwrap().contains("saved"));
    assert!(!json!(cleared).to_string().contains(SECRET));
    let inactive = view(&gw, "telegram").await;
    assert_eq!(inactive["configured_fields"], json!([]));
    assert_eq!(inactive["running"], false);
    assert!(credentials.resolver()("telegram")?.is_none());
    let replaced = gw
        .handle(
            &json!({"type":"messaging:credential:set","adapter":"telegram",
        "value":SECRET,"field":"TELEGRAM_BOT_TOKEN","request_id":"new"}),
            false,
        )
        .await
        .unwrap();
    assert_eq!(replaced[1]["accepted"], true);
    assert!(!json!(replaced).to_string().contains(SECRET));
    sleep(Duration::from_millis(250)).await;
    assert_eq!(api.seen.identity.load(Ordering::SeqCst), 1);
    assert_eq!(view(&gw, "telegram").await["running"], false);
    links.shutdown().await?;
    assert_eq!(view(&gw, "discord").await["runtime_available"], false);
    Ok(())
}

#[tokio::test]
async fn revocation_while_startup_is_waiting_on_the_secret_rejects_the_stale_token() -> Result<()> {
    let api = Api::start().await?;
    let (dir, gw) = fixture("telegram")?;
    let (gw, credentials) = configured(&dir, gw)?;
    let (send, receive) = std::sync::mpsc::channel::<()>();
    let gate = StdMutex::new(receive);
    let entered = Arc::new(Notify::new());
    let intent = entered.clone();
    let read = credentials.resolver();
    let slow: CredentialResolver = Arc::new(move |name| {
        let value = read(name)?;
        intent.notify_one();
        gate.lock().unwrap().recv_timeout(WAIT)?;
        Ok(value)
    });
    let start = gw.start_with(api.router(), slow, api.endpoints());
    let revoke = async {
        timeout(WAIT, entered.notified()).await.unwrap();
        let replies=gw.handle(&json!({"type":"messaging:credential:clear","adapter":"telegram","request_id":"clear"}),false).await.unwrap();
        assert_eq!(replies[1]["accepted"], true);
        send.send(()).unwrap();
    };
    let (started, ()) = tokio::join!(start, revoke);
    let links = started?;
    sleep(Duration::from_millis(150)).await;
    assert!(credentials.resolver()("telegram")?.is_none());
    assert_eq!(api.seen.identity.load(Ordering::SeqCst), 0);
    links.shutdown().await?;
    Ok(())
}
