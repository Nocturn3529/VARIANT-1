use super::receive;
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::{io::AsyncWriteExt, net::TcpListener, time::timeout};
use variant1_runtime::{
    bridge::Cancellation,
    connectors::Connectors,
    mcp_registry::{spec_digest, McpRegistry},
};

const PRIVATE: &str = "synthetic-preflight-private-value";
const SAFE: &str = "demo://active";
const UNSAFE: &str = "demo://item?token=synthetic-private-query";
const LIMIT: Duration = Duration::from_secs(8);

fn fixture(root: &std::path::Path, listener: &TcpListener) -> Result<(Connectors, Value)> {
    let registry = McpRegistry::open(root)?.with_credentials(Arc::new(|req| {
        ensure!(
            req.server_id == "demo" && req.name == "X-Custom",
            "unexpected key"
        );
        Ok(Some(PRIVATE.into()))
    }));
    let api = Connectors::open(root, Arc::new(|_| Ok(vec![])))?.with_registry(registry)?;
    let spec = json!({"transport":"http","url":format!("http://{}/mcp",listener.local_addr()?),
        "headers":{"X-Version":"1","X-Empty":"","X-Public":"demo"},
        "credential_refs":{"headers":{"X-Custom":{"reference":"test","prefix":"Bearer "}}}});
    let request = json!({"type":"mcp-v2:server","chat_id":"one","server_id":"demo","action":"connect",
        "request_id":"setup","approved_spec_digest":spec_digest("demo",&spec)?,"spec":spec});
    Ok((api, request))
}

async fn expect_delete(listener: &TcpListener) -> Result<()> {
    let (mut socket, headers, _) = receive(listener).await?;
    ensure!(
        headers.starts_with("delete ") && headers.contains("mcp-session-id: cleanup-fixture"),
        "expected session cleanup"
    );
    socket
        .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
        .await?;
    ensure!(
        timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err(),
        "unexpected duplicate request"
    );
    Ok(())
}

async fn serve(listener: TcpListener) -> Result<Vec<String>> {
    let mut changes = Vec::new();
    loop {
        let (mut socket, headers, request) = receive(&listener).await?;
        ensure!(
            headers.contains("x-version: 1")
                && headers.contains(&format!("x-custom: bearer {PRIVATE}")),
            "missing headers"
        );
        let method = request["method"].as_str().context("missing method")?;
        let result = match method {
            "initialize" => {
                json!({"protocolVersion":"2025-11-25","capabilities":{"resources":{}},"serverInfo":{"name":"demo","version":"1"}})
            }
            "notifications/initialized" => {
                socket
                    .write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await?;
                continue;
            }
            "resources/list" => json!({"resources":[
                {"uri":SAFE,"name":"demo1","description":format!("demo 1 {PRIVATE} Bearer {PRIVATE}")},
                {"uri":UNSAFE,"name":"invalid"}
            ]}),
            "resources/templates/list" => json!({"resourceTemplates":[]}),
            "resources/subscribe" | "resources/unsubscribe" => {
                ensure!(
                    request["params"]["uri"] == SAFE,
                    "unexpected subscription URI"
                );
                changes.push(method.to_owned());
                json!({})
            }
            "ping" => json!({}),
            _ => anyhow::bail!("unexpected method"),
        };
        let body = json!({"jsonrpc":"2.0","id":request["id"],"result":result}).to_string();
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: cleanup-fixture\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await?;
        if method == "ping" {
            expect_delete(&listener).await?;
            return Ok(changes);
        }
    }
}

#[tokio::test]
async fn validates_before_receipts_and_rpc_and_keeps_public_protocol_values() -> Result<()> {
    let root = tempfile::tempdir()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (api, request) = fixture(root.path(), &listener)?;
    let server = tokio::spawn(serve(listener));
    let cancel = Cancellation::default();
    timeout(LIMIT, api.control("one", root.path(), &request, &cancel)).await??;
    let rows = api.cached_catalog("one")?;
    assert!(!serde_json::to_string(&rows)?.contains(PRIVATE));
    let row = |uri: &str| rows.iter().find(|r| r["name"] == uri).unwrap();
    assert_eq!(
        row(SAFE)["descriptor"]["description"],
        "demo 1 [redacted] [redacted]"
    );
    let message = |op: &str, uri: &str, key: &str| json!({"type":"mcp-v2:invoke","operation":op,"lease":row(uri)["lease"],"chat_id":"one","request_id":key});
    let sub = message("subscribe", SAFE, "initial");
    let call =
        async |msg: &Value| timeout(LIMIT, api.control("one", root.path(), msg, &cancel)).await?;
    let original = call(&sub).await?;
    assert_eq!(original["subscribed"], true);
    let invalid = message("subscribe", UNSAFE, "invalid");
    assert!(call(&invalid).await.is_err());
    let remove = message("unsubscribe", SAFE, "remove");
    assert_eq!(call(&remove).await?["subscribed"], false);
    let db = Connection::open(api.registry()?.database())?;
    db.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1024)
         INSERT INTO mcp_chat_subscription_v2(server_id,chat_id,uri,descriptor_digest,active,updated_at)
         SELECT 'demo','one','demo://filler/'||i,?1,1,unixepoch() FROM n",
        [api.registry()?.stored_spec_digest("demo")?],
    )?;
    let full = message("subscribe", SAFE, "full");
    assert!(call(&full).await.unwrap_err().to_string().contains("limit"));
    assert_eq!(call(&sub).await?, original);
    let count: i64 = db.query_row("SELECT count(*) FROM mcp_request_v2", [], |row| row.get(0))?;
    assert_eq!(count, 2);
    let ping = json!({"type":"mcp-v2:server","action":"ping","server_id":"demo","chat_id":"one","request_id":"ping"});
    call(&ping).await?;
    api.shutdown().await?;
    assert_eq!(
        timeout(LIMIT, server).await???,
        ["resources/subscribe", "resources/unsubscribe"]
    );
    Ok(())
}

#[tokio::test]
async fn cancelled_initialization_discards_negotiated_http_session_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (api, request) = fixture(root.path(), &listener)?;
    let cancel = Cancellation::default();
    let trigger = cancel.clone();
    let server = tokio::spawn(async move {
        let (mut socket, _, _) = receive(&listener).await?;
        let body = json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{},"serverInfo":{"name":"demo","version":"1"}}}).to_string();
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: cleanup-fixture\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await?;
        let (_held, _, req) = receive(&listener).await?;
        ensure!(
            req["method"] == "notifications/initialized",
            "expected initialized"
        );
        trigger.cancel();
        expect_delete(&listener).await
    });
    assert!(
        timeout(LIMIT, api.control("one", root.path(), &request, &cancel))
            .await?
            .is_err()
    );
    api.shutdown().await?;
    timeout(LIMIT, server).await???;
    Ok(())
}
