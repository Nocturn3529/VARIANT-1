use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;
use variant1_host::{
    peers::{read_descriptor, PeerService},
    sessions::SessionStore,
};
use variant1_runtime::catalog::Catalog;

struct Fixture {
    peers: PeerService,
    sessions: SessionStore,
    a: String,
    b: String,
    c: String,
    profile: TempDir,
}

impl Fixture {
    fn new() -> Self {
        assert!(std::env::var_os("VARIANT1_CONVERSATION_DB").is_none());
        let profile = tempfile::tempdir().unwrap();
        let sessions = SessionStore::open(profile.path()).unwrap();
        let a = sessions.create("Straße", "a").unwrap().session_id;
        let b = sessions.create("Alpha", "b").unwrap().session_id;
        let c = sessions.create("Tokyo 東京", "c").unwrap().session_id;
        let peers = PeerService::open(profile.path(), &sessions).unwrap();
        Self {
            peers,
            sessions,
            a,
            b,
            c,
            profile,
        }
    }

    fn path(&self) -> std::path::PathBuf {
        self.profile.path().join("data/astb/astb.sqlite3")
    }

    async fn call(&self, chat: &str, operation: &str, mut args: Value) -> Value {
        args["type"] = format!("peers:{operation}").into();
        args["chat_id"] = chat.into();
        if args.get("request_id").is_none() {
            args["request_id"] = "test".into();
        }
        let reply = self
            .peers
            .handle(&args, Some(chat), std::slice::from_ref(&self.b))
            .await
            .unwrap();
        assert_eq!(reply["type"], "peers:result");
        assert_eq!(reply["operation"], operation);
        assert_eq!(reply["chat_id"], chat);
        assert_eq!(reply["request_id"], args["request_id"]);
        reply
    }

    async fn ok(&self, chat: &str, operation: &str, args: Value) -> Value {
        let reply = self.call(chat, operation, args).await;
        assert_eq!(reply["ok"], true, "{reply}");
        reply["result"].clone()
    }

    async fn notice(&self, sender: &str, recipient: &str, id: &str) -> Value {
        self.ok(sender,"send",json!({
            "peer_id":format!("chat:{recipient}"),"message_kind":"notice","request_id":id,
            "text":format!("  hello {id} 🪴  "),"sender_peer_id":"chat:spoof","evidence":{"sender_kind":"fake"}
        })).await
    }
}

#[tokio::test]
async fn discovery_and_unsupported_actions_never_create_a_peer_store() {
    let f = Fixture::new();
    f.sessions.set_flag(&f.c, None, Some(true)).unwrap();
    let list = f.ok(&f.a, "list", json!({"limit":1})).await;
    assert_eq!(list["has_more"], true);
    assert_eq!(list["next_offset"], 1);
    assert_eq!(list["items"][0]["chat_id"], f.b);
    assert_eq!(list["items"][0]["status"], "busy");
    assert_eq!(list["items"][0]["capabilities"]["live_ingress"], false);
    let found = f
        .ok(&f.a, "list", json!({"query":"STRASSE","status":"idle"}))
        .await;
    assert_eq!(found["items"][0]["peer_id"], format!("chat:{}", f.a));
    let next = f.ok(&f.b, "list", json!({"offset":2,"limit":1})).await;
    assert_eq!(next["items"][0]["archived"], true);
    assert_eq!(next["next_offset"], Value::Null);
    let inbox = f.ok(&f.a, "inbox", json!({"after":62,"newest":true})).await;
    assert_eq!(
        inbox,
        json!({"peer_id":format!("chat:{}",f.a),"cursor":62,"revision":0,"direction":"incoming","messages":[],"has_more":false,"next_before":null})
    );
    let target = format!("chat:{}", f.b);
    for (op, args) in [
        ("list", json!({"query":false})),
        ("inbox", json!({"after":1.5})),
        ("list", json!({"limit":false})),
        ("list", json!({"offset":-1})),
        ("list", json!({"request_id":"x".repeat(513)})),
        ("history", json!({"other_peer_id":"chat:missing"})),
        ("inbox", json!({"direction":"oops"})),
        ("grok:launch", json!({})),
        ("send", json!({"text":"go","peer_id":target})),
        (
            "send",
            json!({"text":"a","peer_id":target,"message_kind":"notice","delivery":"steer"}),
        ),
        (
            "send",
            json!({"text":"a","peer_id":target,"message_kind":"invalid"}),
        ),
        (
            "send",
            json!({"text":"x".repeat(80001),"peer_id":target,"message_kind":"result"}),
        ),
    ] {
        let err = f.call(&f.a, op, args).await;
        assert_eq!(err["ok"], false, "{err}");
        assert_eq!(err["error"]["commit_state"], "not_committed");
    }
    let denied = f
        .peers
        .handle(
            &json!({"type":"peers:inbox","chat_id":f.b,"request_id":"f"}),
            Some(&f.a),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(denied["error"], "detached_chat_owner_mismatch");
    assert!(f
        .peers
        .handle(&json!({"type":"chat"}), None, &[])
        .await
        .is_none());
    assert!(!f.path().exists());
}

#[tokio::test]
async fn inbox_commit_is_idempotent_scoped_and_survives_restart() {
    let mut f = Fixture::new();
    let a = format!("chat:{}", f.a);
    let b = format!("chat:{}", f.b);
    let c = format!("chat:{}", f.c);
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let service = f.peers.clone();
        let msg = json!({"type":"peers:send","request_id":"r","chat_id":f.a,"peer_id":b,
            "sender_peer_id":c,"message_kind":"notice","text":"  hello r 🪴  "});
        tasks.spawn(async move { service.handle(&msg, None, &[]).await.unwrap() });
    }
    let first = f.notice(&f.a, &f.b, "r").await;
    while let Some(result) = tasks.join_next().await {
        let item = result.unwrap();
        assert_eq!(item["result"], first, "{item}");
    }
    assert_eq!(first["sender_peer_id"], a);
    assert_eq!(first["state"], "queued");
    assert_eq!(first["content"], "hello r 🪴");
    assert_eq!(first["evidence"]["sender_kind"], "variant_chat");
    assert_eq!(first["revision"], 2);
    let id = &first["message_id"];
    let conflict = f
        .call(
            &f.a,
            "send",
            json!({"request_id":"r","peer_id":c,"text":"changed"}),
        )
        .await;
    assert_eq!(conflict["error"]["code"], "peer_request_conflict");
    let denied = f.call(&f.c, "inspect", json!({"message_id":id})).await;
    assert_eq!(denied["error"]["code"], "peer_message_forbidden");
    assert_eq!(
        f.call(&f.b, "inspect", json!({"lookup_request_id":"r"}))
            .await["error"]["code"],
        "peer_request_not_found"
    );
    assert_eq!(
        f.call(&f.a, "reply", json!({"message_id":id,"text":"spoof"}))
            .await["error"]["code"],
        "peer_reply_direction_invalid"
    );
    let wrong = f
        .call(
            &f.b,
            "send",
            json!({"peer_id":c,"in_reply_to":id,"text":"redirect","message_kind":"notice"}),
        )
        .await;
    assert_eq!(wrong["error"]["code"], "peer_reply_target_invalid");
    let reply = f
        .ok(
            &f.b,
            "reply",
            json!({"request_id":"r","message_id":id,"text":"result"}),
        )
        .await;
    assert_eq!(reply["revision"], 5);
    assert_eq!(reply["target_peer_id"], a);
    assert_eq!(reply["message_kind"], "result");
    assert_eq!(reply["exchange_id"], first["exchange_id"]);
    assert_ne!(reply["message_id"], *id);
    f.peers = PeerService::open(f.profile.path(), &f.sessions).unwrap();
    let original = f
        .ok(&f.a, "inspect", json!({"lookup_request_id":"r"}))
        .await;
    assert_eq!(original["state"], "replied");
    assert_eq!(original["revision"], 4);
    assert_eq!(f.notice(&f.a, &f.b, "r").await, original);
    assert_eq!(
        f.ok(&f.a, "inbox", json!({"direction":"all"})).await["messages"],
        json!([original, reply])
    );
}

#[tokio::test]
async fn exact_pair_paging_and_agent_read_methods_respect_caller() {
    let f = Fixture::new();
    let a = format!("chat:{}", f.a);
    let b = format!("chat:{}", f.b);
    let c = format!("chat:{}", f.c);
    let first = f.notice(&f.b, &f.a, "first").await;
    let private = f.notice(&f.b, &f.c, "private").await;
    f.notice(&f.a, &f.c, "second").await;
    let last = f.notice(&f.a, &f.b, "third").await;
    let page = f
        .ok(
            &f.a,
            "inbox",
            json!({"direction":"all","newest":true,"limit":2}),
        )
        .await;
    assert_eq!(page["cursor"], 4);
    assert_eq!(page["next_before"], 3);
    let older = f
        .ok(
            &f.a,
            "inbox",
            json!({"direction":"all","newest":true,"before":page["next_before"]}),
        )
        .await;
    assert_eq!(older["messages"], json!([first]));
    assert_eq!(older["has_more"], false);
    let pair = f
        .ok(
            &f.a,
            "history",
            json!({"other_peer_id":b,"after":1,"limit":1}),
        )
        .await;
    assert_eq!(pair["messages"], json!([last]));
    let catalog = Catalog::open(f.profile.path(), vec![read_descriptor()]).unwrap();
    let mount = catalog.mount(&f.a, "operate", 1).unwrap();
    assert_eq!(
        mount.document["mounted_objects"]["peers"]["method_count"],
        7
    );
    let invoke = |args: Value| f.peers.read_for_chat(&f.a, &args, &[]);
    assert_eq!(invoke(json!({"operation":"self"})).unwrap()["peer_id"], a);
    assert_eq!(
        invoke(json!({"operation":"list"}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        invoke(json!({"operation":"get","peer_id":c})).unwrap()["is_self"],
        false
    );
    assert_eq!(
        invoke(json!({"operation":"inbox"})).unwrap()["messages"],
        json!([first])
    );
    assert_eq!(
        invoke(json!({"operation":"history","other_peer_id":b,"after":1,"limit":1})).unwrap(),
        pair
    );
    assert_eq!(
        invoke(json!({"operation":"inspect_message","message_id":first["message_id"]})).unwrap()
            ["sender_peer_id"],
        b
    );
    assert_eq!(
        invoke(json!({"operation":"inspect_request","request_id":"third"})).unwrap(),
        last
    );
    for args in [
        json!({"operation":"inspect_message","message_id":private["message_id"]}),
        json!({"operation":"inspect_request","request_id":"first"}),
        json!({"operation":"inbox","chat_id":f.b}),
        json!({"operation":"inbox","peer_id":c}),
        json!({"operation":"send","text":"replay","target_peer_id":b}),
    ] {
        assert!(invoke(args).is_err())
    }
    let db = Connection::open(f.path()).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM peer_message", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        4
    );
}
