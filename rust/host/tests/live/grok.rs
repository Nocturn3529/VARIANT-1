use super::*;
use futures_util::{SinkExt, StreamExt};
use rusqlite::Connection;
use tokio::net::TcpStream;
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

struct View {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    chat: String,
}

impl View {
    async fn frame(&mut self, kind: &str) -> Value {
        timeout(Duration::from_secs(10), async {
            loop {
                let message = self.ws.next().await.unwrap().unwrap();
                if let Message::Text(data) = message {
                    let row: Value = serde_json::from_str(&data).unwrap();
                    if row["type"] == kind {
                        return row;
                    }
                }
            }
        })
        .await
        .unwrap()
    }

    async fn send(&mut self, msg: Value) {
        self.ws.send(Message::text(msg.to_string())).await.unwrap();
    }

    async fn open(server: &Server, pinned: Option<&str>) -> Self {
        let suffix = pinned
            .map(|id| format!("&view_role=detached_chat&view_chat_id={id}"))
            .unwrap_or_default();
        let url = format!(
            "{}/ws?token={}{suffix}",
            server.base.replacen("http:", "ws:", 1),
            server.token
        );
        let (ws, _) = connect_async(url).await.unwrap();
        let mut view = Self {
            ws,
            chat: String::new(),
        };
        view.frame("hello").await;
        view.chat = if let Some(chat) = pinned {
            chat.to_string()
        } else {
            view.send(json!({"type":"chat:sessions"})).await;
            view.frame("chat:sessions").await["active_id"]
                .as_str()
                .unwrap()
                .to_string()
        };
        view.send(json!({"type":"chat:session:get","id":view.chat}))
            .await;
        assert_eq!(view.frame("chat:session").await["session"]["id"], view.chat);
        view
    }

    async fn ask(&mut self, op: &str, mut msg: Value) -> Value {
        msg["type"] = format!("peers:grok:{op}").into();
        msg["chat_id"] = self.chat.clone().into();
        msg["request_id"] = format!("test-{op}").into();
        self.send(msg).await;
        let row = self.frame("peers:result").await;
        assert_eq!(row["operation"], format!("grok:{op}"));
        assert_eq!(row["chat_id"], self.chat);
        assert_eq!(row["request_id"], format!("test-{op}"));
        row
    }
}

#[tokio::test]
#[ignore = "uses a temporary local peer harness and a private loopback host"]
async fn operator_observes_only_current_inbox_leases_and_can_disable_legacy_wake() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().canonicalize().unwrap();
    let dir = profile.join("registry");
    let server = Server::start(&profile, true).await;
    let mut main = View::open(&server, None).await;
    let status = main.ask("status", json!({})).await;
    assert_eq!(status["result"]["bridge_only"], true);
    assert_eq!(status["result"]["items"], json!([]));
    let id = status["result"]["profile_id"].as_str().unwrap();
    let connect = || Client::start(harness(&profile, "local-test", false), id, Some(&dir));
    let mut first = connect();
    assert_eq!(
        first.call("peers_connection", json!({})).await["peer_id"],
        "grok:local-test"
    );
    let db = Connection::open(profile.join("data/astb/astb.sqlite3")).unwrap();
    db.execute("INSERT INTO peer_delivery_preference VALUES ('grok:local-test','agent_context_prompt',1,1)",[]).unwrap();
    let status = main.ask("status", json!({})).await;
    let item = &status["result"]["items"][0];
    assert_eq!(status["result"]["guarded_delivery"], true);
    assert_eq!(item["review_id"].as_str().unwrap().len(), 64);
    assert_eq!(item["viewer_chat_id"], main.chat);
    assert_eq!(item["status"], "connected");
    assert_eq!(item["preferred_delivery_mode"], "agent_context_prompt");
    assert_eq!(item["delivery_mode"], "inbox");
    assert_eq!(item["automatic_wake_available"], false);
    for private in [
        "process_id",
        "runtime_id",
        "connection_id",
        "metadata",
        "leader_socket",
        "cwd",
        "token",
    ] {
        assert!(item.get(private).is_none());
    }
    let delivery = |expected: &str, mode: &str| {
        json!({"peer_id":"grok:local-test","expected_delivery_mode":expected,"delivery_mode":mode,
        "expected_connection_epoch":item["connection_epoch"],"expected_revision":item["revision"],
        "expected_profile_id":id,"expected_review_id":item["review_id"]})
    };
    let disable = delivery("agent_context_prompt", "inbox");
    for (key, wrong) in [
        ("expected_profile_id", json!("a".repeat(32))),
        ("expected_review_id", json!("b".repeat(64))),
        ("expected_connection_epoch", json!(0)),
        ("expected_revision", json!(2)),
    ] {
        let mut input = disable.clone();
        input[key] = wrong;
        assert_eq!(main.ask("delivery", input.clone()).await["ok"], false);
        input.as_object_mut().unwrap().remove(key);
        assert_eq!(main.ask("delivery", input).await["ok"], false);
    }
    let mut pinned = View::open(&server, Some(&main.chat)).await;
    assert_eq!(
        pinned.ask("delivery", disable.clone()).await["error"]["code"],
        "peer_view_required"
    );
    drop(pinned);
    assert_eq!(
        main.ask("delivery", delivery("inbox", "agent_context_prompt"))
            .await["error"]["code"],
        "grok_wake_unavailable"
    );
    assert_eq!(
        main.ask("delivery", delivery("inbox", "inbox")).await["error"]["code"],
        "peer_delivery_preference_changed"
    );
    let mut other = connect();
    assert_eq!(
        other.call("peers_connection", json!({})).await["status"],
        "conflicted"
    );
    let conflict = main.ask("status", json!({})).await;
    assert_eq!(conflict["result"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(conflict["result"]["items"][0]["status"], "conflicted");
    assert!(conflict["result"]["items"][0]["review_id"].is_null());
    assert_eq!(main.ask("delivery", disable.clone()).await["ok"], false);
    other.close().await;
    let receipt = main.ask("delivery", disable.clone()).await;
    assert_eq!(
        receipt["result"]["preferred_delivery_mode"], "inbox",
        "{receipt}"
    );
    assert_eq!(receipt["result"]["review_id"], item["review_id"]);
    assert_eq!(receipt["result"]["profile_id"], id);
    assert_eq!(
        receipt["result"]["connection_epoch"],
        item["connection_epoch"]
    );
    assert!(receipt["result"]["revision"].as_i64().unwrap() > item["revision"].as_i64().unwrap());
    assert_eq!(main.ask("delivery", disable.clone()).await["ok"], false);
    assert_eq!(
        main.ask("status", json!({})).await["result"]["items"][0]["revision"],
        receipt["result"]["revision"]
    );
    first.close().await;
    assert_eq!(
        main.ask("status", json!({})).await["result"]["items"],
        json!([])
    );
    assert_eq!(main.ask("delivery", disable).await["ok"], false);
    let mode: String = db
        .query_row(
            "SELECT mode FROM peer_delivery_preference WHERE peer_id='grok:local-test'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(mode, "inbox");
    assert_eq!(
        db.query_row("SELECT count(*) FROM peer_message", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(db);
    drop(main);
    server.close().await;
    let restarted = Server::start(&profile, false).await;
    let mut view = View::open(&restarted, None).await;
    let inactive = view.ask("status", json!({})).await;
    assert_eq!(inactive["result"]["published"], false);
    assert_eq!(inactive["result"]["items"], json!([]));
    drop(view);
    restarted.close().await;
}
