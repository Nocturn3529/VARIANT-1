use super::*;
use crate::{
    credentials::CredentialStore,
    gateway::{
        config, ingress,
        links::{store, stored, Link, ONLINE},
        MessagingCredentials,
    },
};
use sha2::{Digest, Sha256};
use std::fs;
use tokio::sync::{watch, Mutex};

const READ: &str = "8c31f710-19c1-4892-ac04-4e62f590d958";
const DECISION: &str = "ad37d0c4-c63c-4401-897b-058db117889a";

struct Fixture {
    dir: tempfile::TempDir,
    gateway: Gateway,
    credentials: MessagingCredentials,
    connections: Connections,
    proof: Option<ConnectionReview>,
}

#[test]
fn live_count_only_samples_registered_transports() -> Result<()> {
    use crate::gateway::links::{FAILED, RETRY, STARTING};
    let tmp = tempfile::tempdir()?;
    let gateway = Gateway::open(tmp.path())?;
    assert_eq!(gateway.active_adapter_count(), Some(0));
    assert!(fs::read_dir(tmp.path())?.next().is_none());
    {
        let _state = gateway.state.lock().unwrap();
        assert_eq!(gateway.active_adapter_count(), None);
    }
    let a = gateway.transport("telegram", &[1; 32])?;
    let b = gateway.transport("discord", &[2; 32])?;
    fs::write(tmp.path().join("config/messaging.json"), b"broken")?;
    assert_eq!(gateway.active_adapter_count(), Some(0));
    a.binding.health.set(STARTING);
    assert_eq!(gateway.active_adapter_count(), Some(1));
    a.binding.health.set(ONLINE);
    b.binding.health.set(RETRY);
    assert_eq!(gateway.active_adapter_count(), Some(2));
    a.binding.health.disable();
    assert_eq!(gateway.active_adapter_count(), Some(2));
    b.binding.health.set(FAILED);
    assert_eq!(gateway.active_adapter_count(), Some(1));
    drop(a);
    assert_eq!(gateway.active_adapter_count(), Some(0));
    Ok(())
}

fn inert() -> Router {
    Router {
        create: Arc::new(|_| panic!("Unexpected session")),
        dispatch: Arc::new(|_| panic!("Unexpected model turn")),
        lookup: Arc::new(|_| panic!("Unexpected reconciliation")),
    }
}

fn unexpected(_: Link, _: String, _: String) -> Current {
    panic!("Unexpected connection")
}

fn mock(link: Link, id: String, bot: String) -> Current {
    let binding = Arc::downgrade(&link.transport.binding);
    let slots = link.transport.gateway.slots.clone();
    {
        let mut state = link.transport.gateway.state.lock().unwrap();
        let permit = link.transport.binding.approval.as_ref().unwrap();
        permit.before_contact(&state).unwrap();
        permit.verify(&mut state, &bot).unwrap();
        permit.check(&state).unwrap();
        link.health().set(ONLINE);
    }
    let (stop, mut receiver) = watch::channel(false);
    let task = tokio::spawn(async move {
        let _ = receiver.changed().await;
        drop(link);
    });
    let links = Links {
        stop,
        tasks: Mutex::new(vec![task]),
        slots,
        authority: Mutex::new(None),
    };
    Current {
        binding,
        links,
        id,
        bot,
    }
}

fn decide(row: &Value) -> Value {
    let mut v = json!({"type":DECIDE,"client_request_id":DECISION,"approved":true});
    for k in ["action", "adapter", "connection_id", "bot_id", "review_id"] {
        v[k] = row[k].clone();
    }
    v
}

impl Fixture {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let key = dir.path().join("key");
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
            MessagingCredentials::open(dir.path(), Arc::new(CredentialStore::open(&key)?))?;
        let gateway = Gateway::open(dir.path())?.with_credentials(credentials.operator())?;
        for name in ["telegram", "discord"] {
            credentials.set(name, "", "synthetic-bot-value")?;
        }
        let path = dir.path().join("config/messaging.json");
        let mut cfg = config::load(&path)?;
        cfg["enabled"] = true.into();
        cfg["adapters"] = json!({"telegram":{"enabled":true,"allowed_users":["7"]},
            "discord":{"enabled":true,"allow_all":true,"mention_only":true}});
        config::save(&path, &cfg)?;
        Ok(Self {
            dir,
            gateway,
            credentials,
            connections: Connections::default(),
            proof: None,
        })
    }

    async fn review(&mut self, adapter: &str, bot: &str) -> Value {
        let request =
            json!({"type":REVIEW,"client_request_id":READ,"adapter":adapter,"bot_id":bot});
        let data = self
            .connections
            .handle(&self.gateway, &request, &mut self.proof, inert(), || true)
            .await;
        assert!(!data.to_string().contains("synthetic"));
        data
    }

    async fn refuse(&mut self, request: &Value) {
        let verdict = self
            .connections
            .decide(
                &self.gateway,
                request,
                self.proof.take(),
                inert(),
                || true,
                unexpected,
            )
            .await;
        assert!(verdict.is_err());
    }

    async fn accept(&mut self, request: &Value) -> Result<Value> {
        self.connections
            .decide(
                &self.gateway,
                request,
                self.proof.take(),
                inert(),
                || true,
                mock,
            )
            .await
    }

    fn seed_queue(&self) -> Result<()> {
        drop(self.gateway.transport("telegram", &[3; 32])?);
        let mut state = self.gateway.state.lock().unwrap();
        let mut cfg = config::load(&state.config)?;
        cfg["sessions"]["telegram:42"] = "sess-42".into();
        config::save(&state.config, &cfg)?;
        store(&state.writer()?.db, "telegram", "bot_user_id", &json!("19"))?;
        for (mid, status) in [
            ("1", "admitted"),
            ("2", "routing"),
            ("3", "routed"),
            ("4", "routed"),
            ("5", "routed"),
        ] {
            let msg = json!({"conversation_id":"42","message_id":mid,"user_id":"7","text":"synthetic inbound"});
            let ticket = ingress::receive(&mut state, "telegram", &msg, None)?
                .id
                .ticket_id();
            let db = &state.writer()?.db;
            db.execute(
                "UPDATE messaging_ingress SET status=? WHERE message_id=?",
                [status, mid],
            )?;
            if status == "admitted" {
                continue;
            }
            db.execute("INSERT INTO messaging_native_ticket SELECT ?,request_fingerprint,'telegram:42','sess-42' FROM messaging_ingress WHERE message_id=?",
                [ticket.as_str(),mid])?;
            if status == "routing" {
                continue;
            }
            db.execute(
                "UPDATE messaging_ingress SET reply='synthetic reply' WHERE message_id=?",
                [mid],
            )?;
            let out = match mid {
                "3" => "pending",
                "4" => "unknown_effect",
                _ => "delivered",
            };
            db.execute("INSERT INTO messaging_outbox(adapter,conversation_id,message_id,reply,status,created_at,updated_at)
                VALUES('telegram','42',?,'synthetic reply',?,1,1)",[mid,out])?;
            if mid == "4" {
                db.execute("INSERT INTO messaging_native_delivery VALUES('hold',?,0,15,'opaque','awaiting_proof','',1)",[ticket])?;
            }
        }
        Ok(())
    }
}

#[tokio::test]
async fn first_use_requires_a_public_id_and_cannot_claim_an_unidentified_account() -> Result<()> {
    let mut f = Fixture::new()?;
    for name in ["telegram", "discord"] {
        assert_eq!(f.review(name, "").await["status"], "bot_id_required");
        for input in [
            "-1",
            "01",
            "0",
            "+1",
            " 7",
            "7 ",
            "18446744073709551616",
            "api-key",
        ] {
            assert_eq!(f.review(name, input).await["status"], "unavailable");
        }
        let max = if name == "telegram" {
            "9223372036854775807"
        } else {
            "18446744073709551615"
        };
        let data = f.review(name, max).await;
        assert_eq!(data["status"], "review");
        assert_eq!(data["prior_identity"], false);
        assert_eq!(data["bot_id"], max);
    }
    assert_eq!(
        f.review("telegram", "9223372036854775808").await["status"],
        "unavailable"
    );
    assert!(!f.dir.path().join("config/messaging.sqlite3").exists());
    drop(f.gateway.transport("discord", &[2; 32])?);
    {
        let mut state = f.gateway.state.lock().unwrap();
        store(
            &state.writer()?.db,
            "discord",
            "session_id",
            &json!("synthetic"),
        )?;
        ingress::advance(&state.writer()?.db, "telegram", Some(6))?;
    }
    for name in ["telegram", "discord"] {
        for bot in ["", "9"] {
            assert_eq!(f.review(name, bot).await["status"], "unavailable");
        }
    }
    Ok(())
}

#[tokio::test]
async fn start_is_bound_to_authority_snapshot_and_exact_decision() -> Result<()> {
    let mut f = Fixture::new()?;
    for (key, value) in [
        ("client_request_id", json!(READ)),
        ("bot_id", json!("31")),
        ("connection_id", json!("a".repeat(64))),
        ("action", json!("stop")),
        ("adapter", json!("discord")),
        ("approved", json!("true")),
        ("extra", json!(false)),
    ] {
        let mut command = decide(&f.review("telegram", "30").await);
        command[key] = value;
        f.refuse(&command).await;
    }
    let first = decide(&f.review("telegram", "30").await);
    let second = decide(&f.review("telegram", "30").await);
    f.refuse(&first).await;
    f.refuse(&second).await;
    let old = decide(&f.review("telegram", "30").await);
    f.proof.as_mut().unwrap().expires = Instant::now();
    f.refuse(&old).await;
    let old = decide(&f.review("telegram", "30").await);
    f.credentials.set("telegram", "", "synthetic-changed")?;
    f.refuse(&old).await;
    let old = decide(&f.review("telegram", "30").await);
    f.gateway.state.lock().unwrap().policy_revision += 1;
    f.refuse(&old).await;
    assert!(!f.dir.path().join("config/messaging.sqlite3").exists());
    Ok(())
}

#[tokio::test]
async fn provider_identity_must_match_before_any_pin_and_is_rechecked() -> Result<()> {
    for name in ["telegram", "discord"] {
        let mut f = Fixture::new()?;
        assert_eq!(f.review(name, "19").await["status"], "review");
        let proof = f.proof.take().unwrap();
        let link =
            launch::prepare(&f.gateway, proof.grant.unwrap(), inert(), proof.expires).await?;
        let permit = link.transport.binding.approval.as_ref().unwrap();
        let mut state = f.gateway.state.lock().unwrap();
        permit.before_contact(&state)?;
        assert!(permit.verify(&mut state, "20").is_err());
        assert!(stored(&state.writer()?.db, name, "bot_user_id")?.is_null());
        store(&state.writer()?.db, name, "bot_user_id", &json!("20"))?;
        assert!(permit.before_contact(&state).is_err());
        assert!(permit.verify(&mut state, "19").is_err());
        assert_eq!(stored(&state.writer()?.db, name, "bot_user_id")?, "20");
    }
    Ok(())
}

#[tokio::test]
async fn only_the_reviewed_link_starts_and_stop_still_works_after_broken_settings() -> Result<()> {
    let mut f = Fixture::new()?;
    let prior = f.review("discord", "72").await;
    let other = f.proof.take();
    let first = decide(&f.review("telegram", "19").await);
    assert_eq!(f.accept(&first).await?["status"], "starting");
    assert_eq!(f.connections.active.len(), 1);
    f.proof = other;
    f.refuse(&decide(&prior)).await;
    let row = f.review("telegram", "").await;
    assert_eq!(row["phase"], "connected");
    assert_eq!(row["connection_id"], first["connection_id"]);
    assert_eq!(row["action"], "stop");
    let mut wrong = decide(&row);
    wrong["connection_id"] = json!("1".repeat(64));
    f.refuse(&wrong).await;
    let path = f.dir.path().join("config/messaging.json");
    let original = fs::read(&path)?;
    fs::write(&path, b"{")?;
    f.credentials.clear("telegram", "")?;
    let stop = decide(&f.review("telegram", "").await);
    assert_eq!(f.accept(&stop).await?["status"], "stopped");
    fs::write(&path, original)?;
    f.credentials.set("telegram", "", "synthetic-readded")?;
    assert_eq!(f.review("telegram", "22").await["status"], "unavailable");
    let launch = f.review("telegram", "").await;
    assert_eq!(launch["prior_identity"], true);
    assert_eq!(launch["bot_id"], "19");
    assert_ne!(launch["connection_id"], first["connection_id"]);
    assert_eq!(f.accept(&decide(&launch)).await?["status"], "starting");
    f.refuse(&stop).await;
    f.connections.shutdown().await?;
    assert!(f.connections.active.is_empty());
    Ok(())
}

#[tokio::test]
async fn queue_read_is_exact_and_delivery_evidence_is_preserved() -> Result<()> {
    let mut f = Fixture::new()?;
    f.seed_queue()?;
    let review = f.review("telegram", "").await;
    assert_eq!(
        review["queue"],
        json!({"model_turns":1,"reconcile":1,"queued_replies":1,"unconfirmed_sends":1,"held":0})
    );
    let ticket = crate::gateway::MessageId {
        adapter: "telegram".into(),
        conversation_id: "42".into(),
        message_id: "3".into(),
    }
    .ticket_id();
    {
        let mut s = f.gateway.state.lock().unwrap();
        let db = &s.writer()?.db;
        db.execute(
            "UPDATE messaging_outbox SET updated_at=3 WHERE message_id='3'",
            [],
        )?;
    }
    f.refuse(&decide(&review)).await;
    {
        let mut s = f.gateway.state.lock().unwrap();
        let db = &s.writer()?.db;
        let hash = format!("{:x}", Sha256::digest(b"synthetic"));
        db.execute(
            "INSERT INTO messaging_native_delivery VALUES('prior',?,0,9,?,'confirmed','ack',1)",
            [ticket, hash],
        )?;
    }
    assert_eq!(f.review("telegram", "").await["status"], "unavailable");
    {
        let mut s = f.gateway.state.lock().unwrap();
        s.writer()?.db.execute(
            "UPDATE messaging_outbox SET confirmed_chars=9 WHERE message_id='3'",
            [],
        )?;
    }
    let review = f.review("telegram", "").await;
    assert_eq!(review["queue"]["queued_replies"], 1);
    assert_eq!(f.accept(&decide(&review)).await?["status"], "starting");
    f.connections.shutdown().await?;
    let mut s = f.gateway.state.lock().unwrap();
    let db = &s.writer()?.db;
    let mut statement = db.prepare(
        "SELECT message_id,status,confirmed_chars FROM messaging_outbox ORDER BY message_id",
    )?;
    let after = statement
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        after,
        vec![
            ("3".to_owned(), "pending".to_owned(), 9),
            ("4".to_owned(), "unknown_effect".to_owned(), 0),
            ("5".to_owned(), "delivered".to_owned(), 0)
        ]
    );
    Ok(())
}

#[tokio::test]
async fn stale_backlog_while_verifying_cannot_authorize_processing() -> Result<()> {
    let mut f = Fixture::new()?;
    f.seed_queue()?;
    assert_eq!(f.review("telegram", "").await["status"], "review");
    let proof = f.proof.take().unwrap();
    let link = launch::prepare(&f.gateway, proof.grant.unwrap(), inert(), proof.expires).await?;
    let permit = link.transport.binding.approval.as_ref().unwrap();
    let mut state = f.gateway.state.lock().unwrap();
    permit.before_contact(&state)?;
    let updated = state.writer()?.db.execute(
        "UPDATE messaging_outbox SET available_at=available_at+1 WHERE message_id='3'",
        [],
    )?;
    assert_eq!(updated, 1);
    assert!(permit.verify(&mut state, "19").is_err());
    assert_eq!(
        stored(&state.writer()?.db, "telegram", "bot_user_id")?,
        "19"
    );
    assert!(!link.health().snapshot().1);
    Ok(())
}

#[tokio::test]
async fn reviewed_access_ends_when_an_approved_sender_or_key_changes() -> Result<()> {
    for key_change in [false, true] {
        let mut f = Fixture::new()?;
        let read = f.review("telegram", "19").await;
        assert_eq!(f.accept(&decide(&read)).await?["status"], "starting");
        let binding = f.connections.active["telegram"].binding.upgrade().unwrap();
        {
            let state = f.gateway.state.lock().unwrap();
            let permit = binding.approval.as_ref().unwrap();
            permit.check(&state)?;
            if key_change {
                f.credentials.set("telegram", "", "synthetic-replacement")?;
            } else {
                let mut cfg = config::load(&state.config)?;
                cfg["pairing"]["approved"] = json!([{"platform":"telegram","user_id":"42"}]);
                config::save(&state.config, &cfg)?;
            }
            assert!(permit.check(&state).is_err());
        }
        drop(binding);
        let end = f.review("telegram", "").await;
        assert_eq!(end["action"], "stop");
        assert_eq!(f.accept(&decide(&end)).await?["status"], "stopped");
    }
    Ok(())
}

#[tokio::test]
async fn prior_unsent_attempt_needs_a_matching_part_and_no_unknown_effect() -> Result<()> {
    let mut f = Fixture::new()?;
    f.seed_queue()?;
    let gateway = f.gateway.clone();
    let update = |sql: &str| -> Result<()> {
        let mut state = gateway.state.lock().unwrap();
        state.writer()?.db.execute_batch(sql)?;
        Ok(())
    };
    update("UPDATE messaging_outbox SET attempts=1,last_error='not sent' WHERE message_id='3'")?;
    assert_eq!(f.review("telegram", "").await["status"], "unavailable");
    let digest = format!("{:x}", Sha256::digest(b"synthetic reply"));
    update(&format!(
        "INSERT INTO messaging_native_delivery
        SELECT 'retry',ticket_id,0,15,'{digest}','not_sent','',1 FROM messaging_native_ticket
        JOIN messaging_ingress USING(request_fingerprint) WHERE message_id='3'"
    ))?;
    assert_eq!(f.review("telegram", "").await["queue"]["queued_replies"], 1);
    update(
        "UPDATE messaging_native_delivery SET status='awaiting_proof' WHERE delivery_id='retry'",
    )?;
    assert_eq!(f.review("telegram", "").await["status"], "unavailable");
    update("UPDATE messaging_native_delivery SET status='not_sent',digest='wrong' WHERE delivery_id='retry'")?;
    assert_eq!(f.review("telegram", "").await["status"], "unavailable");
    Ok(())
}

#[tokio::test]
async fn loss_of_owner_during_start_cannot_spawn_or_claim_a_bot() -> Result<()> {
    let mut f = Fixture::new()?;
    let start = decide(&f.review("telegram", "19").await);
    let result = f
        .connections
        .decide(
            &f.gateway,
            &start,
            f.proof.take(),
            inert(),
            || false,
            unexpected,
        )
        .await;
    assert!(result.is_err());
    assert!(f.connections.active.is_empty());
    assert_eq!(f.gateway.active_adapter_count(), Some(0));
    f.refuse(&start).await;
    assert_eq!(f.review("telegram", "").await["status"], "bot_id_required");
    Ok(())
}

#[tokio::test]
async fn orphan_send_evidence_disallows_claiming_an_unused_account() -> Result<()> {
    let mut f = Fixture::new()?;
    drop(f.gateway.transport("telegram", &[3; 32])?);
    {
        let mut state = f.gateway.state.lock().unwrap();
        state.writer()?.db.execute(
            "INSERT INTO messaging_native_delivery VALUES('d','missing',0,1,'unknown','awaiting_proof','',1)", []
        )?;
    }
    for bot in ["", "19"] {
        assert_eq!(f.review("telegram", bot).await["status"], "unavailable");
    }
    Ok(())
}
