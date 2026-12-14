use anyhow::{bail, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use tempfile::tempdir;
use tokio::time::{timeout, Duration};
use variant1_host::gateway::{Gateway, Router, Transport};

const KEY: &[u8] = b"0123456789abcdef0123456789abcdef";

async fn message(gw: &Gateway, msg: Value) -> Vec<Value> {
    gw.handle(&msg, false)
        .await
        .expect("known messaging command")
}

async fn settings(gw: &Gateway, adapter: &str, values: Value) {
    let result = message(
        gw,
        json!({"type":"messaging:set","request_id":"set","adapter":adapter,"config":values}),
    )
    .await;
    assert_eq!(result[0]["type"], "messaging:gateway");
    assert_eq!(
        result[1],
        json!({"type":"messaging:write_result","request_id":"set","operation":"messaging:set",
        "adapter":adapter,"field":"","accepted":true,"error":""})
    );
}

async fn fixture(root: &Path, name: &str) -> Result<(Gateway, Transport)> {
    let gw = Gateway::open(root)?;
    let transport = gw.transport(name, KEY)?;
    settings(
        &gw,
        name,
        json!({"enabled":true,"allowed_users":["7"],"prefix":"!"}),
    )
    .await;
    let enabled = message(&gw, json!({"type":"messaging:set","enabled":true})).await;
    assert_eq!(enabled[0]["enabled"], true);
    Ok((gw, transport))
}

fn envelope(id: &str) -> Value {
    json!({"message_id":id,"conversation_id":"room","user_id":"7","text":"  ! hello Ω  ",
        "user_name":"fixture","metadata":{"message_thread_id":12}})
}

fn router(reply: String) -> Router {
    Router {
        create: Arc::new(|route| Box::pin(async move { Ok(format!("session-{}", route.key())) })),
        dispatch: Arc::new(move |turn| {
            assert_eq!(turn.ticket.user_id, "7");
            assert_eq!(
                turn.ticket.session_id,
                format!("session-{}", turn.ticket.route.key())
            );
            assert_eq!(turn.text, "hello Ω");
            let reply = reply.clone();
            Box::pin(async move { Ok(reply) })
        }),
        lookup: Arc::new(|_| panic!("unexpected transcript lookup")),
    }
}

fn db(path: &Path) -> Result<Connection> {
    Ok(Connection::open(path.join("config/messaging.sqlite3"))?)
}

#[tokio::test]
async fn settings_do_not_expose_or_write_credentials_and_deny_detached_changes() -> Result<()> {
    let root = tempdir()?;
    let gw = Gateway::open(root.path())?;
    assert!(!root.path().join("config").exists());
    let command = json!({"type":"messaging:set","enabled":true});
    assert_eq!(
        gw.handle(&command, true).await.unwrap()[0]["type"],
        "messaging:error"
    );
    assert!(gw.handle(&json!({"type":"other"}), false).await.is_none());
    let denied = message(
        &gw,
        json!({"type":"messaging:credential:set","adapter":"telegram",
        "field":"TELEGRAM_BOT_TOKEN","value":"sensitive","request_id":"secret"}),
    )
    .await;
    assert_eq!(denied[0]["accepted"], false);
    assert!(!json!(denied).to_string().contains("sensitive"));
    assert!(!root.path().join("config").exists());
    settings(
        &gw,
        "discord",
        json!({"enabled":true,"fields":{"DISCORD_ALLOWED_USERS":"7, 8\n9",
        "DISCORD_PREFIX":"!v1","DISCORD_MENTION_ONLY":"true"}}),
    )
    .await;
    let config = root.path().join("config/messaging.json");
    let saved = fs::read(&config)?;
    let state = message(&gw, json!({"type":"messaging:get"})).await;
    let adapter = state[0]["adapters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "discord")
        .unwrap();
    assert_eq!(adapter["values"]["DISCORD_MENTION_ONLY"], true);
    assert_eq!(adapter["values"]["DISCORD_ALLOWED_USERS"], "7, 8, 9");
    assert_eq!(adapter["runtime_available"], false);
    assert_eq!(adapter["config"]["allowed_users"], json!(["7", "8", "9"]));
    for values in [
        json!({"allow_all":"false"}),
        json!({"fields":{"DISCORD_BOT_TOKEN":"sensitive"}}),
        json!({"allowed_users":"any"}),
    ] {
        let result = message(
            &gw,
            json!({"type":"messaging:set","adapter":"discord","config":values,"request_id":"bad"}),
        )
        .await;
        assert_eq!(result[0]["accepted"], false);
        assert!(!json!(result).to_string().contains("sensitive"));
        assert_eq!(fs::read(&config)?, saved);
    }
    fs::write(&config, b"{broken")?;
    let failed = message(
        &gw,
        json!({"type":"messaging:set","enabled":true,"request_id":"reject"}),
    )
    .await;
    assert_eq!(failed[0]["accepted"], false);
    assert_ne!(failed[1]["config_error"], "");
    assert_eq!(fs::read(&config)?, b"{broken");
    fs::write(&config, &saved)?;
    let rows = message(&gw, json!({"type":"messaging:get"})).await;
    assert_eq!(rows[0]["config_error"], "");
    assert!(!root.path().join("config/messaging.sqlite3").exists());
    Ok(())
}

#[tokio::test]
async fn deny_by_default_pair_scope_revoke_and_recheck_before_dispatch() -> Result<()> {
    let root = tempdir()?;
    let (gw, transport) = fixture(root.path(), "telegram").await?;
    settings(&gw, "telegram", json!({"allowed_users":[]})).await;
    let msg = envelope("1");
    for _ in 0..2 {
        assert_eq!(transport.receive(KEY, &msg).await?.status, "rejected");
    }
    let state = message(&gw, json!({"type":"messaging:get"})).await;
    let pending = state[0]["pairing"]["pending"].as_array().unwrap();
    assert_eq!(pending.len(), 1);
    let mut approve = json!({"type":"messaging:pairing:approve","platform":"discord","request_id":pending[0]["request_id"]});
    assert_eq!(
        message(&gw, approve.clone()).await[0]["type"],
        "messaging:error"
    );
    approve["platform"] = "telegram".into();
    assert_eq!(
        message(&gw, approve.clone()).await[0]["pairing"]["approved"][0]["user_id"],
        "7"
    );
    assert_eq!(message(&gw, approve).await[0]["type"], "messaging:error");
    let admitted = transport.receive(KEY, &msg).await?;
    assert_eq!(admitted.status, "admitted");
    settings(
        &gw,
        "telegram",
        json!({"allow_all":true,"allowed_conversations":["other"]}),
    )
    .await;
    assert_eq!(
        transport.receive(KEY, &envelope("2")).await?.status,
        "rejected"
    );
    let state = message(&gw, json!({"type":"messaging:get"})).await;
    assert_eq!(state[0]["pairing"]["pending"], json!([]));
    settings(
        &gw,
        "telegram",
        json!({"allow_all":false,"allowed_conversations":[]}),
    )
    .await;
    let revoke = json!({"type":"messaging:pairing:revoke","platform":"telegram","user_id":"7"});
    assert_eq!(
        message(&gw, revoke).await[0]["pairing"]["approved"],
        json!([])
    );
    let route = router("not reached".to_string());
    assert_eq!(
        transport.route(KEY, &admitted.id, &route).await?.status,
        "rejected"
    );
    assert!(transport.next_delivery(KEY).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn pairing_deny_survives_restart_and_never_approves_a_replacement() -> Result<()> {
    let root = tempdir()?;
    let (gw, transport) = fixture(root.path(), "telegram").await?;
    settings(&gw, "telegram", json!({"allowed_users":[]})).await;
    assert_eq!(
        transport.receive(KEY, &envelope("1")).await?.status,
        "rejected"
    );
    let pending = message(&gw, json!({"type":"messaging:get"})).await;
    let request = &pending[0]["pairing"]["pending"][0]["request_id"];
    let mut deny = json!({"type":"messaging:pairing:deny","platform":"telegram","request_id":request,"user_id":7});
    assert_eq!(
        gw.handle(&deny, true).await.unwrap()[0]["type"],
        "messaging:error"
    );
    for (field, value) in [
        ("user_id", json!("8")),
        ("user_id", Value::Null),
        ("platform", json!("discord")),
        ("request_id", json!(" ")),
    ] {
        let mut wrong = deny.clone();
        wrong[field] = value;
        assert_eq!(message(&gw, wrong).await[0]["type"], "messaging:error");
    }
    let result = message(&gw, deny.clone()).await;
    assert_eq!(result[0]["pairing"], json!({"approved":[],"pending":[]}));
    assert!(transport.next_delivery(KEY).await?.is_none());
    drop(transport);
    drop(gw);
    let reopened = Gateway::open(root.path())?;
    assert_eq!(
        message(&reopened, deny.clone()).await[0]["type"],
        "messaging:error"
    );
    let transport = reopened.transport("telegram", KEY)?;
    assert_eq!(
        transport.receive(KEY, &envelope("2")).await?.status,
        "rejected"
    );
    let replacement = message(&reopened, json!({"type":"messaging:get"})).await;
    let current = &replacement[0]["pairing"]["pending"][0]["request_id"];
    assert_ne!(current, request);
    deny["type"] = "messaging:pairing:approve".into();
    assert_eq!(
        message(&reopened, deny.clone()).await[0]["type"],
        "messaging:error"
    );
    deny["request_id"] = current.clone();
    let approved = message(&reopened, deny).await;
    assert_eq!(approved[0]["pairing"]["approved"][0]["user_id"], "7");
    assert!(transport.next_delivery(KEY).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn pairing_revocation_retires_stale_ids_without_crossing_platforms() -> Result<()> {
    let root = tempdir()?;
    let path = root.path().join("config/messaging.json");
    fs::create_dir(root.path().join("config"))?;
    let keep = json!({"platform":"discord","user_id":"7","user_name":"","conversation_id":""});
    let mut other = keep.clone();
    other["request_id"] = "shared".into();
    let unrelated = json!({"platform":"telegram","user_id":"99","request_id":"other",
        "user_name":"","conversation_id":""});
    fs::write(
        &path,
        json!({"pairing":{
            "approved":[{"platform":"telegram","user_id":7},keep],
            "pending":[{"platform":"telegram","user_id":"7","request_id":"old"},
                       {"platform":"telegram","user_id":7,"request_id":"shared"},
                       {"platform":"telegram","user_id":"8","request_id":"shared"},other,unrelated]
        }})
        .to_string(),
    )?;
    let gw = Gateway::open(root.path())?;
    let revoke = json!({"type":"messaging:pairing:revoke","platform":"telegram","user_id":"7"});
    let result = message(&gw, revoke.clone()).await;
    assert_eq!(
        result[0]["pairing"],
        json!({"approved":[keep],"pending":[other,unrelated]})
    );
    drop(gw);
    let reopened = Gateway::open(root.path())?;
    assert_eq!(
        message(&reopened, revoke).await[0]["type"],
        "messaging:error"
    );
    for (platform, request) in [
        ("telegram", "old"),
        ("telegram", "shared"),
        ("discord", "shared"),
    ] {
        let decision =
            json!({"type":"messaging:pairing:approve","platform":platform,"request_id":request});
        assert_eq!(
            message(&reopened, decision).await[0]["type"],
            "messaging:error"
        );
    }
    let deny = json!({"type":"messaging:pairing:deny","platform":"discord","request_id":"shared"});
    let denied = message(&reopened, deny).await;
    assert_eq!(
        denied[0]["pairing"],
        json!({"approved":[keep],"pending":[unrelated]})
    );
    Ok(())
}

#[tokio::test]
async fn pairing_rejects_ambiguous_or_blank_legacy_identity_without_writing() -> Result<()> {
    let root = tempdir()?;
    let path = root.path().join("config/messaging.json");
    fs::create_dir(root.path().join("config"))?;
    let gw = Gateway::open(root.path())?;
    let row = |id: &str, user: Value| json!({"platform":"telegram","user_id":user,"request_id":id});
    for pending in [
        vec![row("id", json!("7")), row("id", json!("8"))],
        vec![row("id", json!("7")), row("other", json!(7))],
        vec![row("id", json!(""))],
        vec![row("id", json!(" 7"))],
        vec![row("id", json!(true))],
    ] {
        let original = json!({"pairing":{"pending":pending}}).to_string();
        fs::write(&path, &original)?;
        for kind in ["messaging:pairing:approve", "messaging:pairing:deny"] {
            let decision = json!({"type":kind,"platform":"telegram","request_id":"id"});
            assert_eq!(message(&gw, decision).await[0]["type"], "messaging:error");
            assert_eq!(fs::read_to_string(&path)?, original);
        }
    }
    Ok(())
}

#[tokio::test]
async fn pairing_save_failure_does_not_grant_or_consume() -> Result<()> {
    let root = tempdir()?;
    let path = root.path().join("config/messaging.json");
    fs::create_dir(root.path().join("config"))?;
    let mut original = json!({"pairing":{"pending":[{
        "platform":"telegram","user_id":"7","request_id":"id"
    }]},"padding":""});
    let remaining = (4 << 20) - original.to_string().len();
    original["padding"] = "x".repeat(remaining).into();
    let bytes = serde_json::to_vec(&original)?;
    fs::write(&path, &bytes)?;
    let gw = Gateway::open(root.path())?;
    let approve =
        json!({"type":"messaging:pairing:approve","platform":"telegram","request_id":"id"});
    assert_eq!(message(&gw, approve).await[0]["type"], "messaging:error");
    assert!(fs::read(&path)? == bytes);
    let state = message(&gw, json!({"type":"messaging:get"})).await;
    assert_eq!(state[0]["pairing"]["pending"][0]["request_id"], "id");
    assert_eq!(state[0]["pairing"]["approved"], json!([]));
    Ok(())
}

#[tokio::test]
async fn adapter_proofs_payload_conflicts_and_monotone_cursors() -> Result<()> {
    let root = tempdir()?;
    let (gw, telegram) = fixture(root.path(), "telegram").await?;
    let discord = gw.transport("discord", &[52; 32])?;
    settings(
        &gw,
        "discord",
        json!({"enabled":true,"allowed_users":["7"],"mention_only":true}),
    )
    .await;
    assert!(gw.transport("telegram", KEY).is_err());
    assert!(Gateway::open(root.path())?
        .transport("telegram", KEY)
        .is_err());
    assert!(telegram.receive(&[0; 32], &envelope("1")).await.is_err());
    for (field, value) in [
        ("adapter", json!("discord")),
        ("message_id", json!("bad\u{0}id")),
        ("conversation_id", json!("room:topic:12")),
        ("user_id", json!("")),
        ("metadata", json!({"_variant1_ingress_reconcile_only":true})),
        ("attachments", json!([{"path":"untrusted"}])),
    ] {
        let mut raw = envelope("1");
        raw[field] = value;
        assert!(telegram.receive(KEY, &raw).await.is_err());
    }
    assert_eq!(telegram.cursor(KEY).await?, 0);
    let first = telegram
        .receive_with_cursor(KEY, &envelope("1"), Some(10))
        .await?;
    let duplicate = telegram
        .receive_with_cursor(KEY, &envelope("1"), Some(2))
        .await?;
    assert!(!first.duplicate && duplicate.duplicate);
    assert_eq!(first.id, duplicate.id);
    let mut conflict = envelope("1");
    conflict["text"] = "! different".into();
    assert!(telegram
        .receive_with_cursor(KEY, &conflict, Some(11))
        .await
        .is_err());
    assert_eq!(telegram.cursor(KEY).await?, 10);
    assert_eq!(telegram.pending(KEY, 10).await?, vec![first.id.clone()]);
    assert!(discord
        .route(&[52; 32], &first.id, &router("no".into()))
        .await
        .is_err());
    let mut guild = envelope("1");
    guild["metadata"] = json!({"guild_id":"guild"});
    assert_eq!(discord.receive(&[52; 32], &guild).await?.status, "rejected");
    guild["metadata"]["mentioned"] = true.into();
    assert_eq!(discord.receive(&[52; 32], &guild).await?.status, "admitted");
    Ok(())
}

#[tokio::test]
async fn interrupted_dispatch_consults_the_pinned_ticket_only_after_reopen() -> Result<()> {
    let root = tempdir()?;
    let (gw, transport) = fixture(root.path(), "telegram").await?;
    let pending = transport.receive(KEY, &envelope("1")).await?;
    let delayed = tokio::sync::Notify::new();
    let delayed = Arc::new(delayed);
    let latch = delayed.clone();
    let mut route = router("no".into());
    route.dispatch = Arc::new(move |turn| {
        assert_eq!(turn.ticket.route.key(), "telegram:room:topic:12");
        latch.notify_one();
        Box::pin(std::future::pending())
    });
    let copy = transport.clone();
    let id = pending.id.clone();
    let task = tokio::spawn(async move { copy.route(KEY, &id, &route).await });
    timeout(Duration::from_secs(5), delayed.notified()).await?;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    drop((transport, gw));
    let again = Gateway::open(root.path())?;
    let reopened = again.transport("telegram", &[3; 32])?;
    let mut router = Router {
        create: Arc::new(|_| panic!("must not create a second session")),
        dispatch: Arc::new(|_| panic!("must not redispatch after lost confirmation")),
        lookup: Arc::new(|_| Box::pin(async { Ok(None) })),
    };
    let proof = &[3; 32];
    let first = reopened.route(proof, &pending.id, &router).await?;
    assert_eq!(first.status, "unknown");
    let key = pending.id.ticket_id();
    router.lookup = Arc::new(move |ticket| {
        assert_eq!(ticket.ticket_id, key);
        assert_eq!(ticket.session_id, "session-telegram:room:topic:12");
        Box::pin(async { Ok(Some("committed".to_owned())) })
    });
    let settled = reopened.route(proof, &pending.id, &router).await?;
    assert_eq!(settled.status, "routed");
    assert_eq!(settled.attempts, 1);
    assert_eq!(
        reopened.next_delivery(proof).await?.unwrap().text,
        "committed"
    );
    Ok(())
}

#[tokio::test]
async fn route_concurrency_is_per_topic_and_duplicate_dispatch_is_suppressed() -> Result<()> {
    let root = tempdir()?;
    let (_gw, transport) = fixture(root.path(), "telegram").await?;
    let one = transport.receive(KEY, &envelope("one")).await?;
    let mut second = envelope("two");
    second["metadata"]["message_thread_id"] = 13.into();
    let two = transport.receive(KEY, &second).await?;
    let calls = Arc::new(AtomicUsize::new(0));
    let handle = calls.clone();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let mut route = router(String::new());
    route.dispatch = Arc::new(move |turn| {
        let barrier = barrier.clone();
        handle.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            barrier.wait().await;
            Ok(turn.ticket.session_id)
        })
    });
    let future = async {
        let (a, b, c) = tokio::join!(
            transport.route(KEY, &one.id, &route),
            transport.route(KEY, &one.id, &route),
            transport.route(KEY, &two.id, &route)
        );
        assert_eq!(a?, b?);
        assert_eq!(c?.status, "routed");
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(5), future).await??;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn exact_unicode_receipts_fence_uncertain_outcomes_across_reopen() -> Result<()> {
    for (adapter, width) in [("telegram", 4000), ("discord", 1900)] {
        let root = tempdir()?;
        let (gw, transport) = fixture(root.path(), adapter).await?;
        let pending = transport.receive(KEY, &envelope("1")).await?;
        let text = "🌍".repeat(width);
        let route = router(format!("{text}Ω"));
        transport.route(KEY, &pending.id, &route).await?;
        let (a, b) = tokio::join!(transport.next_delivery(KEY), transport.next_delivery(KEY));
        let available = [a?, b?].into_iter().flatten().collect::<Vec<_>>();
        assert_eq!(available.len(), 1);
        let first = &available[0];
        assert_eq!(first.text, text);
        assert_eq!((first.start, first.end), (0, width));
        let mut wrong = first.clone();
        wrong.text.push('x');
        assert!(transport.confirm(KEY, &wrong, "fake").await.is_err());
        assert!(transport.confirm(&[3; 32], first, "fake").await.is_err());
        assert!(transport.next_delivery(KEY).await?.is_none());
        drop((gw, transport));
        let fresh = Gateway::open(root.path())?;
        let transport = fresh.transport(adapter, KEY)?;
        assert!(transport.next_delivery(KEY).await?.is_none());
        assert!(transport.release_unsent(KEY, first).await.is_err());
        let ok = transport.confirm(KEY, first, "confirmed-1").await?;
        assert!(!ok.delivered);
        assert_eq!(ok, transport.confirm(KEY, first, "confirmed-1").await?);
        assert!(transport.confirm(KEY, first, "different").await.is_err());
        assert!(transport.release_unsent(KEY, first).await.is_err());
        let next = transport.next_delivery(KEY).await?.unwrap();
        assert_eq!(
            (next.start, next.end, next.text.as_str()),
            (width, width + 1, "Ω")
        );
        assert!(transport.confirm(KEY, &next, "confirmed-1").await.is_err());
        transport.release_unsent(KEY, &next).await?;
        assert!(transport.next_delivery(KEY).await?.is_none());
        db(root.path())?.execute("UPDATE messaging_outbox SET available_at=0", [])?;
        let last = transport.next_delivery(KEY).await?.unwrap();
        assert_ne!(next.delivery_id, last.delivery_id);
        assert!(transport.confirm(KEY, &next, "stale").await.is_err());
        assert!(
            transport
                .confirm(KEY, &last, "confirmed-2")
                .await?
                .delivered
        );
        assert!(transport.next_delivery(KEY).await?.is_none());
        assert_eq!(transport.route(KEY, &pending.id, &route).await?.attempts, 1);
        assert_eq!(
            db(root.path())?.query_row(
                "SELECT confirmed_chars FROM messaging_outbox WHERE status='delivered'",
                [],
                |r| r.get::<_, usize>(0)
            )?,
            width + 1
        );
    }
    Ok(())
}

#[tokio::test]
async fn loopback_transport_lost_receipt_preserves_the_only_write_and_proof() -> Result<()> {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    let root = tempdir()?;
    let (_gw, transport) = fixture(root.path(), "telegram").await?;
    let incoming = transport.receive(KEY, &envelope("send")).await?;
    transport
        .route(KEY, &incoming.id, &router("delivered once Ω".into()))
        .await?;
    let delivery = transport.next_delivery(KEY).await?.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (sock, peer) = listener.accept().await?;
        assert!(peer.ip().is_loopback());
        let mut bytes = Vec::new();
        sock.take(4096).read_to_end(&mut bytes).await?;
        Ok::<Value, anyhow::Error>(serde_json::from_slice(&bytes)?)
    });
    let mut client = TcpStream::connect(addr).await?;
    client
        .write_all(&serde_json::to_vec(
            &json!({"delivery_id":delivery.delivery_id,
        "ticket_id":delivery.ticket_id,"message_id":delivery.id.message_id,
        "conversation_id":delivery.id.conversation_id,"text":delivery.text}),
        )?)
        .await?;
    client.shutdown().await?;
    let proof = timeout(Duration::from_secs(3), server).await???;
    assert_eq!(proof["text"], "delivered once Ω");
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).await?;
    assert!(bytes.is_empty());
    assert!(transport.next_delivery(KEY).await?.is_none());
    assert_eq!(
        db(root.path())?.query_row("SELECT status FROM messaging_outbox", [], |row| row
            .get::<_, String>(0))?,
        "unknown_effect"
    );
    assert!(
        transport
            .confirm(KEY, &delivery, proof["delivery_id"].as_str().unwrap())
            .await?
            .delivered
    );
    Ok(())
}

#[tokio::test]
async fn no_replacement_after_lost_binding_and_only_setup_failure_can_retry() -> Result<()> {
    let root = tempdir()?;
    let (_gw, transport) = fixture(root.path(), "telegram").await?;
    let id = transport.receive(KEY, &envelope("ticket")).await?.id;
    let mut setup = router(String::new());
    setup.create = Arc::new(|_| Box::pin(async { bail!("before dispatch") }));
    assert!(transport.route(KEY, &id, &setup).await.is_err());
    let mut uncertain = router(String::new());
    uncertain.dispatch =
        Arc::new(|_| Box::pin(async { bail!("provider diagnostics never persisted") }));
    let failed = transport.route(KEY, &id, &uncertain).await?;
    assert_eq!(failed.attempts, 1);
    assert_eq!(failed.status, "unknown");
    let settings = root.path().join("config/messaging.json");
    let mut detached: Value = serde_json::from_slice(&fs::read(&settings)?)?;
    detached["sessions"] = json!({});
    fs::write(&settings, serde_json::to_vec(&detached)?)?;
    uncertain.create = Arc::new(|_| panic!("replacement session"));
    uncertain.dispatch = Arc::new(|_| panic!("unexpected replay"));
    let lost = transport.route(KEY, &id, &uncertain).await?;
    assert_eq!(lost.status, "unknown");
    detached["sessions"]["telegram:room:topic:12"] = "different-chat".into();
    fs::write(&settings, serde_json::to_vec(&detached)?)?;
    assert!(transport.route(KEY, &id, &uncertain).await.is_err());
    assert!(transport.next_delivery(KEY).await?.is_none());
    Ok(())
}

#[test]
fn future_or_incomplete_database_is_untouched_before_migration() -> Result<()> {
    for script in [
        "PRAGMA user_version=99",
        "CREATE TABLE unrelated(secret TEXT)",
        "CREATE TABLE messaging_ingress(adapter TEXT)",
    ] {
        let root = tempdir()?;
        fs::create_dir(root.path().join("config"))?;
        db(root.path())?.execute_batch(script)?;
        let path = root.path().join("config/messaging.sqlite3");
        let before = fs::read(&path)?;
        let gw = Gateway::open(root.path())?;
        assert!(gw.transport("telegram", KEY).is_err());
        assert_eq!(fs::read(path)?, before);
    }
    Ok(())
}

#[tokio::test]
async fn disabling_global_or_adapter_blocks_all_new_effects() -> Result<()> {
    for adapter in [false, true] {
        let root = tempdir()?;
        let (gw, transport) = fixture(root.path(), "telegram").await?;
        let change = |v| {
            if adapter {
                json!({"type":"messaging:set","adapter":"telegram","config":{"enabled":v}})
            } else {
                json!({"type":"messaging:set","enabled":v})
            }
        };
        let id = transport.receive(KEY, &envelope("a")).await?.id;
        let route = router("acknowledged".into());
        message(&gw, change(false)).await;
        assert!(!transport.enabled(KEY).await?);
        assert!(transport.pending(KEY, 10).await?.is_empty());
        assert!(transport.receive(KEY, &envelope("b")).await.is_err());
        assert!(transport.route(KEY, &id, &route).await.is_err());
        message(&gw, change(true)).await;
        assert!(transport.enabled(KEY).await?);
        assert_eq!(transport.pending(KEY, 10).await?, vec![id.clone()]);
        transport.route(KEY, &id, &route).await?;
        message(&gw, change(false)).await;
        assert!(transport.next_delivery(KEY).await?.is_none());
        message(&gw, change(true)).await;
        let claimed = transport.next_delivery(KEY).await?.unwrap();
        message(&gw, change(false)).await;
        assert!(
            transport
                .confirm(KEY, &claimed, "exact-receipt")
                .await?
                .delivered
        );
    }
    Ok(())
}

#[test]
fn route_and_ticket_validation_match_ingress_identity() -> Result<()> {
    use variant1_host::gateway::{MessageId, RouteKey, Ticket};
    let msg = MessageId {
        adapter: "telegram".into(),
        conversation_id: "-9".into(),
        message_id: "123".into(),
    };
    let ticket = Ticket {
        route: RouteKey {
            adapter: msg.adapter.clone(),
            conversation_id: msg.conversation_id.clone(),
            message_thread_id: Some(12),
        },
        session_id: "isolated".into(),
        user_id: "7".into(),
        ticket_id: msg.ticket_id(),
        message_id: msg.message_id,
    };
    ticket.validate()?;
    let mut invalid = ticket.clone();
    invalid.route.adapter = "discord".into();
    assert!(invalid.route.validate().is_err());
    for (adapter, chat, topic) in [
        ("telegram", "-9", Some(0)),
        ("telegram", "-9:topic:12", None),
        ("invalid/channel", "-9", None),
    ] {
        let route = RouteKey {
            adapter: adapter.into(),
            conversation_id: chat.into(),
            message_thread_id: topic,
        };
        assert!(route.validate().is_err());
    }
    for bad in [
        Ticket {
            message_id: "124".into(),
            ..ticket.clone()
        },
        Ticket {
            ticket_id: "foreign".into(),
            ..ticket.clone()
        },
        Ticket {
            session_id: "".into(),
            ..ticket.clone()
        },
        Ticket {
            user_id: "\n7".into(),
            ..ticket
        },
    ] {
        assert!(bad.validate().is_err());
    }
    Ok(())
}

#[tokio::test]
async fn pairing_notifications_follow_durable_insert_without_implicitly_replaying_ingress(
) -> Result<()> {
    let root = tempdir()?;
    let (gw, transport) = fixture(root.path(), "telegram").await?;
    settings(&gw, "telegram", json!({"allowed_users":[]})).await;
    let mut notices = gw.pairing_updates()?;
    let msg = envelope("notify");
    assert!(!notices.has_changed()?);
    assert_eq!(transport.receive(KEY, &msg).await?.status, "rejected");
    assert!(notices.has_changed()?);
    assert!(*notices.borrow_and_update());
    let late = gw.pairing_updates()?;
    assert!(!late.has_changed()?);
    let snapshot = message(&gw, json!({"type":"messaging:get"})).await;
    let row = &snapshot[0]["pairing"]["pending"][0];
    assert_eq!(snapshot[0]["pairing_deny_supported"], true);
    assert_eq!(row["user_id"], "7");
    assert_eq!(transport.receive(KEY, &msg).await?.status, "rejected");
    assert!(!notices.has_changed()?);
    let mut review = json!({"type":"messaging:pairing:deny","platform":"telegram",
        "user_id":"wrong","request_id":row["request_id"]});
    assert_eq!(
        message(&gw, review.clone()).await[0]["type"],
        "messaging:error"
    );
    assert!(!notices.has_changed()?);
    review["user_id"] = "7".into();
    let closed = message(&gw, review.clone()).await;
    assert_eq!(closed[0]["pairing"], json!({"pending":[],"approved":[]}));
    assert!(notices.has_changed()?);
    assert!(!*notices.borrow_and_update());
    review["type"] = "messaging:pairing:approve".into();
    assert_eq!(message(&gw, review).await[0]["type"], "messaging:error");
    assert!(!notices.has_changed()?);
    assert!(!gw.pairing_updates()?.has_changed()?);
    let admitted: u64 =
        db(root.path())?.query_row("SELECT COUNT(*) FROM messaging_ingress", [], |r| r.get(0))?;
    assert_eq!(admitted, 0);
    Ok(())
}
