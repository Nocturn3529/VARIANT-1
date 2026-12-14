use super::*;
use crate::sessions::SessionStore;
use axum::body::Body;
use std::fs;
use tempfile::TempDir;

struct Profile {
    root: TempDir,
    peers: PeerService,
    chat: String,
}

impl Profile {
    fn new() -> Self {
        assert!(std::env::var_os("VARIANT1_CONVERSATION_DB").is_none());
        let root = tempfile::tempdir().unwrap();
        let sessions = SessionStore::open(root.path()).unwrap();
        let chat = sessions.create("Tokyo 東京", "test").unwrap().session_id;
        let peers = PeerService::open(root.path(), &sessions).unwrap();
        Self { root, peers, chat }
    }
    fn bridge(&self) -> PeerBridge {
        PeerBridge::publish(
            self.root.path(),
            5666,
            self.peers.clone(),
            Some(&self.root.path().join("discovery")),
        )
        .unwrap()
    }
}

fn lease(session: &str, runtime: u32, epoch: i64) -> Lease {
    Lease {
        owner: Owner {
            session: session.into(),
            pid: runtime + 1,
            start: 1500.,
            runtime,
            launched: 1400.,
        },
        epoch,
        expires: 1015.,
    }
}

#[test]
fn private_publication_scopes_collisions_replacements_and_revocation() {
    let f = Profile::new();
    let other = tempfile::tempdir().unwrap();
    assert!(PeerBridge::publish(f.root.path(), 4567, f.peers.clone(), None).is_err());
    assert!(PeerBridge::publish(other.path(), 4567, f.peers.clone(), Some(other.path())).is_err());
    let bridge = f.bridge();
    let registry = &bridge.0.publication;
    let resolve = || discovery::resolve(&registry.profile, Some(&registry.root));
    assert!(resolve().is_ok());
    assert!(discovery::resolve("../foreign", Some(&registry.root)).is_err());
    let other = f.bridge();
    let duplicate = resolve().err().unwrap();
    assert_eq!(
        duplicate.downcast_ref::<Failure>().unwrap().code,
        "service_ambiguous"
    );
    other.close();
    let desc = resolve().unwrap();
    let record = registry
        .root
        .join(&registry.profile)
        .join(format!("{}.json", desc.instance));
    let mut invalid: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    invalid["url"] = "http://127.0.0.1:5666/peers/bridge?extra=1".into();
    fs::write(&record, serde_json::to_vec(&invalid).unwrap()).unwrap();
    assert!(!registry.valid());
    assert!(resolve().is_err());
    bridge.close();
    assert!(record.exists());
}

#[cfg(unix)]
#[test]
fn symlinked_publication_directory_rejected() {
    let f = Profile::new();
    let other = tempfile::tempdir().unwrap();
    let root = f.root.path().join("discovery");
    std::os::unix::fs::symlink(other.path(), &root).unwrap();
    assert!(PeerBridge::publish(f.root.path(), 5666, f.peers, Some(&root)).is_err());
    assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn require_single_publication_bearer_before_peer_service_access() {
    let f = Profile::new();
    let bridge = f.bridge();
    let auth = format!("Bearer {}", bridge.0.publication.token.as_str());
    let request = |headers: &[&str], body: Vec<u8>| {
        let mut b = Request::builder().method("POST").uri("/peers/bridge");
        for header in headers {
            b = b.header("authorization", *header);
        }
        bridge.handle(b.body(Body::from(body)).unwrap(), vec![])
    };
    for headers in [
        vec![],
        vec!["Bearer unknown"],
        vec![auth.as_str(), auth.as_str()],
    ] {
        assert_eq!(
            request(&headers, vec![]).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        request(&[&auth], vec![0; MAX_REQUEST + 1]).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    for payload in [
        json!([]),
        json!({"operation":"register","connection_id":"mcp","epoch":1,
        "harness":"grok","native_session_id":"other","process_id":"1"}),
        json!({"operation":"call","connection_id":"mcp","epoch":1,"name":"peers_inbox","arguments":{}}),
    ] {
        let response = request(&[&auth], serde_json::to_vec(&payload).unwrap()).await;
        let body = to_bytes(response.into_body(), MAX_RESPONSE).await.unwrap();
        let row: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(row["ok"], false);
        assert_eq!(row["error"]["commit_state"], "not_committed");
    }
    assert!(f.peers.writer.lock().unwrap().is_none());
    bridge.close();
    assert_eq!(
        request(&[&auth], vec![]).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[test]
fn conflict_expiry_and_epoch_replacement_fence_delivery_claims() {
    let f = Profile::new();
    let mut writer = Writer::open(&f.peers.database).unwrap();
    let db = writer.db.transaction().unwrap();
    let actor = lease("owner", 10, 1);
    let joined = actor.register(&db, "a", 1000., "a").unwrap();
    assert_eq!(joined["delivery_owner"], true);
    assert!(lease("other", 10, 1)
        .register(&db, "a", 1001., "b")
        .is_err());
    assert!(lease("owner", 20, 1)
        .register(&db, "a", 1001., "b")
        .is_err());
    db.execute("INSERT INTO peer_message(message_id,exchange_id,sender_peer_id,target_peer_id,content,delivery,state,
        request_id,claim_connection_id,claim_connection_epoch,revision,created_at,updated_at) VALUES
        ('claimed','claimed','chat:test','grok:owner','already sent','follow_up','transport_written','once','a',1,1,1000,1000)",[]).unwrap();
    let competitor = lease("owner", 20, 1);
    let other = competitor.register(&db, "b", 1002., "b").unwrap();
    assert_eq!(other["status"], "conflicted");
    assert_eq!(other["conflict_runtime_ids"].as_array().unwrap().len(), 2);
    let view = Snapshot::new(Some(&db), &f.peers.sessions, &[]).unwrap();
    let request = json!({"name":"peers_send","arguments":{"peer_id":format!("chat:{}",f.chat),
        "text":"ignored","message_kind":"notice","request_id":"once"}});
    let err = contract::call(&view, &other, &request).unwrap_err();
    assert_eq!(
        err.downcast_ref::<Failure>().unwrap().code,
        "peer_connection_conflicted"
    );
    assert!(contract::call(&view, &other, &json!({"name":"peers_inbox"})).is_ok());
    let fenced = view.for_peer("grok:owner", "claimed").unwrap();
    assert_eq!(fenced["state"], "unknown");
    assert_eq!(fenced["claim_connection_epoch"], 0);
    assert_eq!(
        competitor.close(&db, "b", 1003.).unwrap()["status"],
        "closed"
    );
    assert_eq!(actor.touch(&db, "a", 1004.).unwrap()["status"], "active");
    assert_eq!(
        competitor.register(&db, "b", 1005., "b").unwrap()["error"]["next_epoch"],
        2
    );
    leases::expire(&db, 1019.).unwrap();
    assert!(actor.touch(&db, "a", 1019.).is_err());
    let new = lease("owner", 10, 2);
    assert_eq!(new.register(&db, "a", 1020., "c").unwrap()["epoch"], 2);
    assert!(actor.close(&db, "a", 1020.).is_err());
    assert!(actor.touch(&db, "a", 1021.).is_err());
    db.commit().unwrap();
}

#[test]
fn bridge_notice_only_invalidates_the_target_on_the_first_insert() {
    let f = Profile::new();
    let mut writer = Writer::open(&f.peers.database).unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let events = seen.clone();
    let chat = f.chat.clone();
    f.peers
        .on_change(move |change| {
            assert_eq!(change.for_chat("owner"), None);
            events.lock().unwrap().push(change.for_chat(&chat).unwrap());
        })
        .unwrap();
    let actor = lease("owner", 10, 1);
    let tx = writer.db.transaction().unwrap();
    let row = actor.register(&tx, "a", now().unwrap(), "a").unwrap();
    let request = json!({"name":"peers_send","arguments":{"peer_id":format!("chat:{}",f.chat),
        "text":"private","message_kind":"notice","request_id":"once"}});
    let send = |db: &rusqlite::Connection| {
        let view = Snapshot::new(Some(db), &f.peers.sessions, &[]).unwrap();
        contract::call(&view, &row, &request).unwrap()
    };
    let (result, fresh) = send(&tx);
    assert!(fresh);
    tx.commit().unwrap();
    f.peers.changed(&result);
    let tx = writer.db.transaction().unwrap();
    let (again, fresh) = send(&tx);
    tx.commit().unwrap();
    assert!(!fresh);
    assert_eq!(result["message_id"], again["message_id"]);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![json!({"type":"peer:changed","chat_id":f.chat,
        "peer_id":format!("chat:{}",f.chat),"message_id":result["message_id"],"revision":result["revision"]})]
    );
}
