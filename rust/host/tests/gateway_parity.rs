use anyhow::Result;
use serde_json::json;
use std::{fs, sync::Arc};
use tempfile::tempdir;
use variant1_host::gateway::{Gateway, Router};

#[tokio::test]
async fn legacy_identity_tickets_and_outbox_do_not_replay_unconfirmed_delivery() -> Result<()> {
    let profile = tempdir()?;
    let config = profile.path().join("config");
    fs::create_dir(&config)?;
    fs::write(
        config.join("messaging.json"),
        json!({"enabled":true,"adapters":{
            "telegram":{"enabled":true,"allowed_users":["7"],"prefix":"!"},
            "discord":{"enabled":true,"allowed_users":["7"],"prefix":"!","mention_only":true}
        }})
        .to_string(),
    )?;
    let db = rusqlite::Connection::open(config.join("messaging.sqlite3"))?;
    db.execute_batch(include_str!("../src/gateway/schema.sql"))?;
    let original = json!({"adapter":"telegram","attachments":[],"conversation_id":"-9","conversation_name":"","message_id":"1",
        "metadata":{"message_thread_id":9,"ratio":1.2e-7},"original_text":" ! hello Ω ","reply_to":"","text":"hello Ω","user_id":"7","user_name":""});
    db.execute("INSERT INTO messaging_ingress(adapter,conversation_id,message_id,request_fingerprint,payload_json,status,created_at,updated_at)
        VALUES('telegram','-9','1','b1abdf3131e40410abe73ea8897ab381d2b92618fe2a78b1233110b9891e36f9',?,'admitted',1,1)",[original.to_string()])?;
    db.execute(
        "INSERT INTO messaging_adapter_cursor VALUES('telegram',10,1)",
        [],
    )?;
    drop(db);
    let gateway = Gateway::open(profile.path())?;
    let key = &[97; 32];
    let transport = gateway.transport("telegram", key)?;
    let discord = gateway.transport("discord", key)?;
    let received=discord.receive(key,&json!({"message_id":"74","conversation_id":"90","user_id":"7",
        "text":"! hello Ω","metadata":{"guild_id":"8","attachment_count":0,"mentioned":true,"reply_to_bot":false}})).await?;
    assert_eq!(received.status, "admitted");
    drop(discord);
    assert_eq!(transport.cursor(key).await?, 10);
    let raw = |id: &str| {
        json!({"adapter":"telegram","message_id":id,"conversation_id":"-9","user_id":"7",
        "text":" ! hello Ω ","metadata":{"message_thread_id":9,"ratio":1.2e-7}})
    };
    let first = transport.receive(key, &raw("1")).await?;
    assert!(first.duplicate);
    assert_eq!(
        first.id.ticket_id(),
        "message_7d1ef9a046a0b4b60276a67a0f9074126081190f7dc01cbe419761d1ce836ad0"
    );
    let second = transport
        .receive_with_cursor(key, &raw("2"), Some(11))
        .await?;
    assert!(!second.duplicate);
    let router = Router {
        create: Arc::new(move |route| {
            assert_eq!(route.key(), "telegram:-9:topic:9");
            Box::pin(async { Ok("pinned".to_owned()) })
        }),
        dispatch: Arc::new(|turn| {
            Box::pin(async move {
                assert_eq!(turn.text, "hello Ω");
                assert_eq!(turn.ticket.session_id, "pinned");
                Ok(if turn.ticket.message_id == "1" {
                    "answer 🌎"
                } else {
                    "next"
                }
                .into())
            })
        }),
        lookup: Arc::new(|_| panic!("not recovering")),
    };
    transport.route(key, &first.id, &router).await?;
    let held = transport.next_delivery(key).await?.unwrap();
    assert_eq!(held.id, first.id);
    transport.route(key, &second.id, &router).await?;
    drop((transport, gateway));
    let fresh = Gateway::open(profile.path())?;
    let transport = fresh.transport("telegram", key)?;
    assert_eq!(transport.cursor(key).await?, 11);
    let pending = transport.next_delivery(key).await?.unwrap();
    assert_eq!(pending.id, second.id);
    transport.confirm(key, &pending, "proof-2").await?;
    transport.confirm(key, &pending, "proof-2").await?;
    transport.confirm(key, &held, "proof-1").await?;
    assert!(transport.next_delivery(key).await?.is_none());
    drop((transport, fresh));
    let db = rusqlite::Connection::open(config.join("messaging.sqlite3"))?;
    let mut stmt=db.prepare("SELECT message_id,status,reply,attempts FROM messaging_ingress WHERE adapter='telegram' ORDER BY message_id")?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, u32>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(
        rows,
        [
            ("1".into(), "routed".into(), "answer 🌎".into(), 1),
            ("2".into(), "routed".into(), "next".into(), 1)
        ]
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM messaging_outbox WHERE status='delivered'",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        2
    );
    Ok(())
}

#[tokio::test]
async fn encrypted_credentials_and_catalog_readiness_survive_reopen() -> Result<()> {
    use variant1_host::{credentials::CredentialStore, gateway::MessagingCredentials};
    let root = tempdir()?;
    let key = root.path().join("key");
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
    let store = Arc::new(CredentialStore::open(&key)?);
    let service = MessagingCredentials::open(root.path(), store)?;
    service.set("discord", "", "fixture-discord")?;
    service.set("slack", "SLACK_BOT_TOKEN", "fixture-slack")?;
    service.set("ntfy", "NTFY_TOKEN", "fixture-optional")?;
    drop(service);
    for after in [false, true] {
        let service =
            MessagingCredentials::open(root.path(), Arc::new(CredentialStore::open(&key)?))?;
        let gw = Gateway::open(root.path())?.with_credentials(service.operator())?;
        assert!(service.resolver()("discord")?.is_some_and(|s| s.as_str() == "fixture-discord"));
        let state = gw
            .handle(&json!({"type":"messaging:get"}), false)
            .await
            .unwrap();
        let adapters = state[0]["adapters"].as_array().unwrap();
        let row = |id: &str| adapters.iter().find(|r| r["id"] == id).unwrap();
        assert_eq!(row("discord")["configured"], true);
        assert_eq!(row("telegram")["configured"], after);
        assert_eq!(row("slack")["configured"], after);
        assert_eq!(
            row("ntfy")["configured_fields"]
                .as_array()
                .unwrap()
                .is_empty(),
            after
        );
        assert!(!json!(state).to_string().contains("fixture-"));
        if !after {
            service.set("telegram", "", "fixture-native")?;
            service.set("slack", "SLACK_APP_TOKEN", "fixture-second")?;
            service.clear("ntfy", "NTFY_TOKEN")?;
        }
    }
    Ok(())
}
