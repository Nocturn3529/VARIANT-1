use super::super::media;
use super::*;
use crate::gateway::{MessageId, Turn};
use crate::sessions::SessionStore;
use axum::http::header;
use std::path::Path;

#[derive(Default)]
struct Hits {
    paths: StdMutex<Vec<String>>,
    mode: AtomicUsize,
    auth: AtomicBool,
    pause: Notify,
    release: Notify,
}

async fn serve(State(hits): State<Arc<Hits>>, uri: Uri, headers: HeaderMap) -> Response {
    hits.paths.lock().unwrap().push(uri.to_string());
    if headers.contains_key(header::AUTHORIZATION) {
        hits.auth.store(true, Ordering::SeqCst);
    }
    let mode = hits.mode.load(Ordering::SeqCst);
    if uri.path() == format!("/bot{SECRET}/getFile") {
        if mode == 6 {
            hits.pause.notify_one();
            hits.release.notified().await;
        }
        let path = if mode == 4 {
            "photos/../secret"
        } else {
            "documents/file_1.txt"
        };
        return Json(json!({"ok":true,"result":{"file_id":"opaque01","file_path":path}}))
            .into_response();
    }
    if mode == 7 {
        hits.pause.notify_one();
        hits.release.notified().await;
    }
    match mode {
        1 => (StatusCode::FOUND, [("location", "/redirected")], "internal").into_response(),
        2 => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        3 => ([(header::CONTENT_TYPE, "image/png")], png()).into_response(),
        5 => StatusCode::FORBIDDEN.into_response(),
        _ => ([(header::CONTENT_TYPE, "text/plain")], "fixture Ω").into_response(),
    }
}

fn png() -> Vec<u8> {
    let mut buf = std::io::Cursor::new(vec![]);
    image::DynamicImage::new_rgb8(20, 22)
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap();
    buf.into_inner()
}

struct Fixture {
    dir: TempDir,
    hits: Arc<Hits>,
    turn: Arc<StdMutex<Vec<Turn>>>,
    link: Link,
    server: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn setup(name: &str) -> Result<Self> {
        let (dir, gateway) = fixture(name)?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let hits = Arc::new(Hits::default());
        let app = axum::Router::new().fallback(serve).with_state(hits.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let turn = Arc::new(StdMutex::new(vec![]));
        let clone = turn.clone();
        let profile = dir.path().to_owned();
        let router = Router {
            create: Arc::new(move |key| {
                let profile = profile.clone();
                Box::pin(async move {
                    let store = SessionStore::open(&profile)?;
                    Ok(store
                        .create_gateway(
                            &key,
                            &json!({"mode":"cloud","provider":"p","model":"stable"}),
                        )?
                        .session_id)
                })
            }),
            dispatch: Arc::new(move |request| {
                clone.lock().unwrap().push(request);
                Box::pin(async { Ok("fixture reply".into()) })
            }),
            lookup: Arc::new(|_| panic!("unexpected lookup")),
        };
        let proof = Zeroizing::new([7u8; 32]);
        let transport = gateway.transport(name, &*proof)?;
        let link = Link {
            endpoints: Endpoints::Loopback(addr, addr),
            client: Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .timeout(WAIT)
                .build()?,
            credential: Zeroizing::new(SECRET.into()),
            transport,
            proof,
            router,
        };
        Ok(Self {
            dir,
            hits,
            turn,
            link,
            server,
        })
    }

    async fn receive(&self, data: &Value) -> Result<()> {
        let telegram = self.link.telegram();
        let incoming = if telegram {
            telegram::message(data)
        } else {
            discord::message(data, "99", true)
        };
        media::receive(
            &self.link,
            incoming.context("invalid input")?,
            telegram.then_some(14),
        )
        .await
    }

    fn id(&self) -> MessageId {
        MessageId {
            adapter: self.link.transport.binding.adapter.clone(),
            conversation_id: if self.link.telegram() { "-9" } else { "90" }.into(),
            message_id: "13".into(),
        }
    }

    async fn dispatch(&self) -> Result<Turn> {
        let link = &self.link;
        for _ in 0..2 {
            let status = link
                .transport
                .route(&*link.proof, &self.id(), &link.router)
                .await?;
            assert_eq!(status.status, "routed");
        }
        let mut calls = self.turn.lock().unwrap();
        assert_eq!(calls.len(), 1);
        Ok(calls.pop().unwrap())
    }

    fn calls(&self) -> usize {
        self.hits.paths.lock().unwrap().len()
    }

    fn payload(&self) -> Result<Value> {
        let raw: String =
            db(&self.dir).query_row("SELECT payload_json FROM messaging_ingress", [], |r| {
                r.get(0)
            })?;
        assert!(
            !raw.contains(SECRET) && !raw.contains("signed-example") && !raw.contains("fixture Ω")
        );
        Ok(serde_json::from_str(&raw)?)
    }
}

fn tg() -> Value {
    json!({"update_id":13,"message":{"message_id":13,"from":{"id":7},"chat":{"id":-9,"type":"supergroup"},
        "caption":"! read this","is_topic_message":true,"message_thread_id":12,
        "document":{"file_name":"../../proof.txt","file_id":"opaque01","mime_type":"text/plain"}}})
}

fn discord_frame() -> Value {
    json!({"id":"13","author":{"id":"7"},"channel_id":"90","guild_id":"20","mentions":[{"id":"99"}],"content":"<@99> ! image",
        "attachments":[{"id":"12","filename":"sample.png","url":"https://cdn.discordapp.com/attachments/90/12/sample.png?sig=signed-example","content_type":"image/png"}]})
}

#[tokio::test]
async fn telegram_checks_policy_and_commits_caption_with_text_once() -> Result<()> {
    let f = Fixture::setup("telegram").await?;
    for (pointer, bad) in [
        ("/message/from/id", json!(9)),
        ("/message/caption", json!("no prefix")),
    ] {
        let mut update = tg();
        *update.pointer_mut(pointer).unwrap() = bad;
        f.receive(&update).await?;
    }
    assert_eq!(f.calls(), 0);
    assert!(!f.dir.path().join("data/attachments/messaging").exists());
    f.receive(&tg()).await?;
    f.receive(&tg()).await?;
    assert_eq!(f.calls(), 2);
    assert_eq!(f.link.transport.cursor(&*f.link.proof).await?, 14);
    let payload = f.payload()?;
    assert_eq!(payload["metadata"]["attachment_count"], 1);
    assert_eq!(payload["attachments"][0]["name"], "proof.txt");
    let turn = f.dispatch().await?;
    assert_eq!(turn.text, "read this");
    assert_eq!(turn.ticket.route.message_thread_id, Some(12));
    let store = SessionStore::open(f.dir.path())?;
    let content = store.gateway_content(&turn)?;
    assert_eq!(
        content,
        "read this\n\n[Attached file: proof.txt]\nfixture Ω"
    );
    let head = store.gateway_head(&turn.ticket)?;
    let pending = store.begin_gateway(&head, &turn, "media-test")?;
    let history = serde_json::to_string(&store.provider_history(&pending)?)?;
    assert!(!history.contains("fixture Ω") && !history.contains("opaque01"));
    Ok(())
}

#[tokio::test]
async fn discord_media_is_origin_bound_token_free_and_projected_once() -> Result<()> {
    let f = Fixture::setup("discord").await?;
    let mut message = discord_frame();
    f.hits.mode.store(3, Ordering::SeqCst);
    f.receive(&message).await?;
    message["attachments"][0]["url"] =
        "https://cdn.discordapp.com/attachments/90/12/sample.png?new=1".into();
    f.receive(&message).await?;
    assert_eq!(f.calls(), 1);
    assert!(!f.hits.auth.load(Ordering::SeqCst));
    let payload = f.payload()?;
    assert_eq!(payload["attachments"][0]["kind"], "image");
    let turn = f.dispatch().await?;
    let store = SessionStore::open(f.dir.path())?;
    let content = store.gateway_content(&turn)?;
    assert_eq!(content[0]["text"], "image\n\n[Attached image: sample.png]");
    assert!(content[1].to_string().contains("data:image/"));
    assert!(!content.to_string().contains("signed-example"));
    Ok(())
}

#[tokio::test]
async fn changed_staged_file_is_never_projected() -> Result<()> {
    let f = Fixture::setup("telegram").await?;
    f.receive(&tg()).await?;
    let payload = f.payload()?;
    let path = Path::new(payload["attachments"][0]["path"].as_str().unwrap());
    let turn = f.dispatch().await?;
    let store = SessionStore::open(f.dir.path())?;
    fs::write(path, "changed Ω")?;
    assert!(store.gateway_content(&turn).is_err());
    #[cfg(unix)]
    {
        let target = f.dir.path().join("unrelated");
        fs::write(&target, "fixture Ω")?;
        fs::remove_file(path)?;
        std::os::unix::fs::symlink(target, path)?;
        assert!(store.gateway_content(&turn).is_err());
    }
    Ok(())
}

#[tokio::test]
async fn redirects_and_invalid_provider_paths_do_not_trigger_followups() -> Result<()> {
    for (adapter, mode, count) in [("discord", 1, 1), ("telegram", 4, 1), ("telegram", 5, 2)] {
        let f = Fixture::setup(adapter).await?;
        f.hits.mode.store(mode, Ordering::SeqCst);
        let message = if adapter == "telegram" {
            tg()
        } else {
            discord_frame()
        };
        f.receive(&message).await?;
        f.receive(&message).await?;
        assert_eq!(f.calls(), count);
        let payload = f.payload()?;
        assert_eq!(payload["attachments"], json!([]));
        assert!(payload["text"].as_str().unwrap().contains("unavailable"));
    }
    Ok(())
}

#[tokio::test]
async fn transient_media_failures_leave_cursor_uncommitted() -> Result<()> {
    let f = Fixture::setup("telegram").await?;
    f.hits.mode.store(2, Ordering::SeqCst);
    let error = f.receive(&tg()).await.unwrap_err().to_string();
    assert!(!error.contains(SECRET));
    assert_eq!(f.link.transport.cursor(&*f.link.proof).await?, 0);
    assert!(f
        .link
        .transport
        .pending(&*f.link.proof, 1)
        .await?
        .is_empty());
    f.hits.mode.store(0, Ordering::SeqCst);
    f.receive(&tg()).await?;
    assert_eq!(f.link.transport.cursor(&*f.link.proof).await?, 14);
    Ok(())
}

#[tokio::test]
async fn telegram_rechecks_sender_between_metadata_and_download() -> Result<()> {
    let f = Fixture::setup("telegram").await?;
    f.hits.mode.store(6, Ordering::SeqCst);
    let revoke = async {
        timeout(WAIT, f.hits.pause.notified()).await.unwrap();
        let path = f.dir.path().join("config/messaging.json");
        let mut cfg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        cfg["adapters"]["telegram"]["allowed_users"] = json!(["9"]);
        fs::write(path, cfg.to_string()).unwrap();
        f.hits.release.notify_one();
    };
    let message = tg();
    let (r, ()) = tokio::join!(f.receive(&message), revoke);
    r?;
    assert_eq!(f.calls(), 1);
    assert!(f
        .link
        .transport
        .pending(&*f.link.proof, 1)
        .await?
        .is_empty());
    Ok(())
}

#[test]
fn invalid_discord_targets_and_excess_items_are_not_media() {
    for bad in [
        "https://cdn.discordapp.com.evil.test/attachments/90/12/a",
        "https://u@cdn.discordapp.com/attachments/90/12/a",
        "http://cdn.discordapp.com/attachments/90/12/a",
        "https://cdn.discordapp.com:9443/attachments/90/12/a",
        "https://cdn.discordapp.com/attachments/91/12/a",
        "https://cdn.discordapp.com/attachments/90/21/a",
        "https://cdn.discordapp.com/attachments/90/12/a/b",
        "https://cdn.discordapp.com/attachments/90/12/a#hidden",
    ] {
        let mut m = discord_frame();
        m["attachments"][0]["url"] = bad.into();
        assert!(discord::message(&m, "99", true).is_none());
    }
    let mut m = discord_frame();
    m["attachments"] = Value::Array(vec![m["attachments"][0].clone(); 9]);
    assert!(discord::message(&m, "99", true).is_none());
}

#[tokio::test]
async fn over_limit_media_is_declined_before_byte_fetch() -> Result<()> {
    let f = Fixture::setup("telegram").await?;
    let mut m = tg();
    m["message"]["document"]["file_size"] = json!(40 * 1024 * 1024 + 1);
    f.receive(&m).await?;
    assert_eq!(f.calls(), 0);
    assert_eq!(f.payload()?["attachments"], json!([]));
    Ok(())
}

#[tokio::test]
async fn discord_heartbeats_follow_the_last_durable_sequence_during_slow_media() -> Result<()> {
    let mut f = Fixture::setup("discord").await?;
    f.hits.mode.store(7, Ordering::SeqCst);
    let ws = TcpListener::bind("127.0.0.1:0").await?;
    let Endpoints::Loopback(http, _) = f.link.endpoints else {
        unreachable!()
    };
    f.link.endpoints = Endpoints::Loopback(http, ws.local_addr()?);
    let settings = json!({});
    let peer = async {
        let mut stream = open(&ws, None).await?;
        send(
            &mut stream,
            json!({"op":0,"s":1,"t":"READY","d":{"session_id":"session-1","user":{"id":"99"},
            "resume_gateway_url":"wss://gateway-us-east1-b.discord.gg"}}),
        )
        .await?;
        send(
            &mut stream,
            json!({"op":0,"s":2,"t":"MESSAGE_CREATE","d":discord_frame()}),
        )
        .await?;
        timeout(WAIT, f.hits.pause.notified()).await?;
        send(&mut stream, received(3, "74", "7", true)).await?;
        send(&mut stream, json!({"op":1})).await?;
        assert_eq!(next(&mut stream).await?, json!({"op":1,"d":1}));
        send(&mut stream, json!({"op":11})).await?;
        let db = db(&f.dir);
        assert_eq!(stored(&db, "discord", "sequence")?, 1);
        f.hits.release.notify_one();
        eventually(|| stored(&db, "discord", "sequence").unwrap() == 3).await;
        send(&mut stream, json!({"op":7})).await?;
        Ok::<_, anyhow::Error>(())
    };
    let (a, b) = timeout(WAIT, async {
        tokio::join!(discord::session(&f.link, &settings, "99"), peer)
    })
    .await?;
    a?;
    b?;
    let ids = f.link.transport.pending(&*f.link.proof, 10).await?;
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&f.id()));
    Ok(())
}

#[tokio::test]
async fn attachment_only_caption_and_edited_replay_are_distinct() -> Result<()> {
    let f = Fixture::setup("telegram").await?;
    let mut m = tg();
    m["message"]["caption"] = "!".into();
    f.receive(&m).await?;
    assert_eq!(
        f.payload()?["text"],
        "Please inspect the attached item or items."
    );
    m["message"]["document"]["file_name"] = "replacement.txt".into();
    assert!(f.receive(&m).await.is_err());
    m["message"]["document"]["file_id"] = "new_file".into();
    assert!(f.receive(&m).await.is_err());
    assert_eq!(f.calls(), 2);
    Ok(())
}
