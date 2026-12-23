use anyhow::{ensure, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    time::timeout,
};
use variant1_runtime::{
    broker::{ToolRegistry, ToolRuntime},
    connectors::Connectors,
    kernel::{CellRequest, KernelConfig, KernelManager},
};

const STDIO: &str = r#"
import json,os,sys,pathlib
root=pathlib.Path.cwd()
if "MARKER" in os.environ: (root/"launched").touch()
assert "HOME" not in os.environ and "OPENAI_API_KEY" not in os.environ
assert not any(k.upper().startswith("VARIANT1_RUST_") or k.upper() == "VARIANT1_SECRETSTORE_KEY" for k in os.environ)
token=os.environ["FIXTURE_TOKEN"]
pending=False
for line in sys.stdin:
    req=json.loads(line)
    method=req.get("method")
    args=req.get("params",{})
    if method=="initialize":
        result={"protocolVersion":"2025-06-18","capabilities":{"tools":{},"prompts":{},"resources":{}},"serverInfo":{"name":"fake","version":"1"}}
    elif method=="notifications/initialized":
        print(json.dumps({"jsonrpc":"2.0","id":"check","method":"ping"}))
        pending=True
        continue
    elif not method and req["id"]=="check":
        assert req["result"]=={}
        pending=False
        continue
    elif method=="tools/list":
        echo={"name":"echo","description":"Straße "+token,"inputSchema":{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}}
        if (root/"changed").exists(): echo["description"]="changed"
        if (root/"large-schema").exists(): echo["inputSchema"]["description"]="x"*65536
        if "cursor" in args:
            assert args["cursor"]=="more"
            follow={"name":"follow","inputSchema":{"type":"object"}}
            result={"tools":[echo if (root/"duplicate").exists() else follow]}
        else: result={"tools":[echo],"nextCursor":"more"}
    elif method=="resources/list":
        resource={"uri":"fixture://test","name":"example"}
        if (root/"changed").exists(): resource["description"]="updated"
        if (root/"pause").exists():
            import time
            (root/"refreshing").touch()
            deadline=time.monotonic()+10
            while (root/"pause").exists() and time.monotonic()<deadline: time.sleep(.01)
        result={"resources":[resource]}
    elif method=="resources/templates/list":
        result={"resourceTemplates":[{"uriTemplate":"fixture://{name}","name":"template"}]}
    elif method=="prompts/list":
        result={"prompts":[{"name":"hello","arguments":[{"name":"who","required":True}]}]}
    elif method=="tools/call":
        assert not pending
        text=args["arguments"].get("text","")
        with (root/"effects").open("a",newline="") as out:out.write(text+"\n")
        if text=="disappear":sys.exit(3)
        if text=="block":continue
        result={"content":[{"text":text},{"data":"QQ==","mime_type":"image/png"}],
            "structuredContent":{"result":{"echo":text,"token":token,"next_tool":"follow","literal":{"$variant1_bytes":"literal"}}},
            "isError":text=="error","opaque":5}
    elif method=="prompts/get":
        if args["arguments"]["who"]=="block":
            (root/"reading").touch()
            continue
        result={"messages":[{"role":"user","content":{"text":args["arguments"]["who"]}}]}
    elif method=="resources/read":
        with (root/"reads").open("a",newline="") as out:out.write(args["uri"]+"\n")
        result={"contents":[{"uri":args["uri"],"text":"content"}]}
    elif method in ("resources/subscribe","resources/unsubscribe"):result={}
    elif method=="notifications/cancelled":continue
    else:raise AssertionError(req)
    print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":result}))
"#;

struct Fixture {
    root: tempfile::TempDir,
    servers: Arc<Mutex<Vec<Value>>>,
    connectors: Connectors,
    tools: ToolRuntime,
    manager: KernelManager,
}

impl Fixture {
    fn new() -> Result<Option<Self>> {
        let app = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let python = app.join(if cfg!(windows) {
            "backend/.venv/Scripts/python.exe"
        } else {
            "backend/.venv/bin/python"
        });
        if !python.is_file() {
            eprintln!("Skipping connector worker tests without the checkout Python environment");
            return Ok(None);
        }
        let root = tempfile::tempdir()?;
        let cwd = root.path().join("work");
        fs::create_dir(&cwd)?;
        let fixture = root.path().join("fake.py");
        fs::write(&fixture, STDIO)?;
        let servers = Arc::new(Mutex::new(vec![json!({
            "id":"local","transport":"stdio","command":[python,"-I","-u",fixture],
            "cwd":cwd,"env":{"FIXTURE_TOKEN":"fixture-secret-7342",
                "vArIaNt1_RuSt_MODEL_CREDENTIALS":"synthetic","variant1_SECRETSTORE_KEY":"synthetic"}
        })]));
        let settings = servers.clone();
        let connectors=Connectors::open(&root.path().join("data"),Arc::new(move|_|Ok(settings.lock().unwrap().clone())))?
            .with_plugins(Arc::new(|_|Ok(vec![json!({"package_id":"fixture.plugin","name":"Demo","version":"1.0.0","package_digest":"opaque-test-digest","contribution_count":1,"capability_search":"fixture.transcribe Audio transcript"})])),
               Arc::new(|call,request,_|Box::pin(async move{
                   ensure!(call.chat_id=="alpha"&&request["package_digest"]=="opaque-test-digest","plugin scope mismatch");
                   Ok(request)
               })));
        let mut registry = ToolRegistry::default();
        connectors.register(&mut registry)?;
        let manager = KernelManager::open(KernelConfig::source(app, root.path(), "connectors")?)?;
        let tools = ToolRuntime::with_registry(root.path(), "connectors", &manager, registry)?;
        Ok(Some(Self {
            root,
            servers,
            connectors,
            tools,
            manager,
        }))
    }

    fn cwd(&self) -> PathBuf {
        self.root.path().join("work")
    }

    async fn cell(&self, id: &str, code: &str) -> Result<String> {
        self.in_chat("alpha", id, code).await
    }

    async fn in_chat(&self, chat: &str, id: &str, code: &str) -> Result<String> {
        let result = self.execute(chat, id, code).await?;
        ensure!(result.status == "ok", "{}", result.to_dict());
        Ok(result.text)
    }

    async fn execute(
        &self,
        chat: &str,
        id: &str,
        code: &str,
    ) -> Result<variant1_runtime::kernel::CellResult> {
        let mut request = CellRequest {
            chat_id: chat.into(),
            run_id: "run".into(),
            outer_tool_call_id: format!("outer-{id}"),
            execution_id: id.into(),
            generation: self.manager.generation(chat)?,
            cwd: self.cwd(),
            namespace: json!({}),
            code: code.into(),
            timeout: Some(Duration::from_secs(12)),
        };
        let handler = self.tools.prepare(&mut request, "operate")?;
        let (_keep, rx) = watch::channel(false);
        let (progress, _events) = mpsc::channel(32);
        let result = timeout(
            Duration::from_secs(25),
            self.manager.execute(request, handler, rx, progress),
        )
        .await??;
        Ok(result)
    }

    async fn close(self) -> Result<()> {
        self.connectors.shutdown().await?;
        self.manager.shutdown().await?;
        self.tools.shutdown()
    }
}

#[tokio::test]
async fn stdio_live_leases_expose_scoped_schemas_and_receipts_without_credentials() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.cell(
        "first",
        r#"
search=connectors.search(query="STRASSE",server_id="local")
echo,=search["mcp"]
assert echo.metadata["description"]=="Straße [redacted]"
assert search["top_match"]["schema"]["descriptor"]["inputSchema"]["required"]==["text"]
assert echo.schema()["name"]=="echo"
assert connectors.search(kind="tool",limit=1)["coverage"]["mcp_omitted"]==1
try:
    echo.invoke(arguments={"typo":"invalid"})
except Exception as error:
    assert "missing required" in str(error),str(error)
else:
    raise AssertionError("Malformed schema accepted")
reply=echo.invoke(arguments={"text":"hello"},request_id="single",conclude=True)
assert reply["schema"]=="variant1.mcp-result.v2"
assert reply["content"][1]=={"type":"image","data":"QQ==","mimeType":"image/png"}
assert reply["structured_content"]["result"]["token"]=="[redacted]"
assert reply["structured_content"]["result"]["literal"]=={"$variant1_bytes":"literal"}
assert reply["metadata"]=={"opaque":5}
assert reply["next_capability"]["handle"].metadata["name"]=="follow"
"#,
    )
    .await?;
    f.cell("retained",r#"
replayed=await echo.invoke.async_(arguments={"text":"hello"},request_id="single")
assert replayed["structured_content"]==reply["structured_content"]
try:
    echo.invoke(arguments={"text":"different"},request_id="single")
except Exception as error:
    assert "different" in str(error),str(error)
else:
    raise AssertionError("Request id collision accepted")
assert echo.invoke(arguments={"text":"error"},raise_on_error=False)["is_error"]
resource,=connectors.search(kind="resource")["mcp"]
assert resource.invoke()["content"][0]["resource"]["text"]=="content"
assert resource.invoke(operation="subscribe")["subscribed"]
assert not resource.invoke(operation="unsubscribe")["subscribed"]
prompt,=connectors.search(kind="prompt")["mcp"]
assert prompt.invoke(arguments={"who":"world"})["content"]==[{"role":"user","type":"text","text":"world"}]
plugin,=connectors.search(query="demo")["plugins"]
assert len(connectors.search(query="FIXTURE.TRANSCRIBE")["plugins"])==1
assert len(connectors.search(query="Audio transcript")["plugins"])==1
assert not connectors.search(query="missing.capability")["plugins"]
assert plugin.inspect()["package_id"]=="fixture.plugin"
assert plugin.read_resource(contribution_id="a",resource="notes")["resource"]=="notes"
assert plugin.invoke(contribution_id="a",arguments={"n":3},conclude=True)["arguments"]["n"]==3
"#).await?;
    let data = f.root.path().join("data");
    let receipts = Connection::open(data.join("astb/kernel-tool-receipts.sqlite3"))?;
    let concluded: u32 = receipts.query_row(
        "SELECT COUNT(*) FROM kernel_tool_outcome WHERE json_extract(metadata,'$.concluded')=1",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(concluded, 2);
    drop(receipts);
    let ledger = fs::read(data.join("extensions/mcp-requests.sqlite3"))?;
    assert!(!String::from_utf8_lossy(&ledger).contains("fixture-secret-7342"));
    assert_eq!(
        fs::read_to_string(f.cwd().join("effects"))?
            .lines()
            .collect::<Vec<_>>(),
        ["hello", "error"]
    );
    f.close().await
}

#[tokio::test]
async fn connector_revalidates_changed_catalog_revocation_and_signed_binding_before_dispatch(
) -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.cell(
        "search",
        r#"
import dataclasses
echo=connectors.search(query="echo")["mcp"][0]
def denied(handle):
    try: handle.invoke(arguments={"text":"forbidden"})
    except Exception: return
    raise AssertionError("Invalid lease accepted")
denied(dataclasses.replace(echo,id=echo.id[:-4]+"YXNk"))
denied(dataclasses.replace(echo,revision=echo.revision+1))
"#,
    )
    .await?;
    fs::write(f.cwd().join("changed"), "change")?;
    f.cell(
        "changed",
        r#"
denied(echo)
refreshed=echo.schema()
assert refreshed["refreshed"]
current=refreshed["replacement_handle"]
assert current.revision>echo.revision and current.generation==echo.generation
assert current.metadata["description"]=="changed"
"#,
    )
    .await?;
    f.servers.lock().unwrap()[0]["env"]["MARKER"] = json!("changed");
    f.cell("reconfigured", "denied(current)").await?;
    assert!(!f.cwd().join("launched").exists());
    f.servers.lock().unwrap().clear();
    f.cell(
        "revoked",
        r#"
denied(current)
assert connectors.search()["mcp"]==[]
"#,
    )
    .await?;
    assert!(!f.cwd().join("effects").exists());
    f.close().await
}

#[tokio::test]
async fn cancellation_uses_control_gate_and_lost_responses_are_never_redispatched() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.cell(
        "cancel",
        r#"
import asyncio,pathlib
echo=connectors.search(query="echo")["mcp"][0]
pending=asyncio.ensure_future(echo.invoke.async_(arguments={"text":"block"},request_id="halt"))
for _ in range(300):
    if pathlib.Path("effects").exists(): break
    await asyncio.sleep(.01)
assert pathlib.Path("effects").exists()
assert await echo.cancel.async_(request_id="halt")
try: await pending
except Exception as error:
    assert error.code == "unknown_effect",str(error)
    assert error.receipt["status"] == "unknown_effect",error.receipt
else: raise AssertionError("Cancelled request succeeded")
assert not echo.cancel(request_id="halt")
"#,
    )
    .await?;
    f.cell(
        "lost",
        r#"
for value,request_id in [("block","halt"),("disappear","lost"),("disappear","lost")]:
    current=connectors.search(query="echo")["mcp"][0]
    try: current.invoke(arguments={"text":value},request_id=request_id)
    except Exception as error:
        assert error.code == "unknown_effect",str(error)
        assert error.receipt["status"] == "unknown_effect",error.receipt
    else: raise AssertionError("Lost request succeeded")
"#,
    )
    .await?;
    assert_eq!(
        fs::read_to_string(f.cwd().join("effects"))?
            .lines()
            .collect::<Vec<_>>(),
        ["block", "disappear"]
    );
    f.close().await
}

async fn receive(listener: &TcpListener) -> Result<(TcpStream, String, Value)> {
    let (socket, _) = listener.accept().await?;
    let mut stream = BufReader::new(socket);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        ensure!(
            headers.len() < 8192 && stream.read_line(&mut headers).await? > 0,
            "bad test headers"
        );
    }
    let headers = headers.to_ascii_lowercase();
    let n = headers
        .lines()
        .find_map(|s| s.strip_prefix("content-length: "))
        .unwrap_or("0")
        .parse::<usize>()?;
    ensure!(n <= 16_384, "unexpected test body");
    let mut body = vec![0; n];
    stream.read_exact(&mut body).await?;
    let request = if n == 0 {
        Value::Null
    } else {
        serde_json::from_slice(&body)?
    };
    Ok((stream.into_inner(), headers, request))
}

async fn serve(listener: TcpListener, legacy: bool) -> Result<()> {
    let mut events = if legacy {
        let (mut socket, headers, _) = receive(&listener).await?;
        ensure!(headers.starts_with("get /mcp "), "missing SSE request");
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n: comment\r\nevent: endpoint\r\ndata: /messages?session=1234\r\n\r\n").await?;
        Some(socket)
    } else {
        None
    };
    let mut calls = 0;
    loop {
        let (mut socket, headers, req) = receive(&listener).await?;
        ensure!(
            headers.contains("authorization: bearer fixture-credential-value"),
            "missing test auth"
        );
        if headers.starts_with("delete ") {
            ensure!(
                !legacy && calls == 1 && headers.contains("mcp-session-id: fixture-session-value"),
                "wrong session close"
            );
            socket
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await?;
            return Ok(());
        }
        if legacy {
            ensure!(
                headers.starts_with("post /messages?session=1234 "),
                "untrusted endpoint"
            )
        } else if req["method"] != "initialize" {
            ensure!(
                headers.contains("mcp-session-id: fixture-session-value")
                    && headers.contains("mcp-protocol-version: 2025-11-25"),
                "MCP session headers missing"
            );
        }
        let result = match req["method"].as_str().unwrap() {
            "initialize" => {
                json!({"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}})
            }
            "notifications/initialized" => Value::Null,
            "tools/list" => {
                json!({"tools":[{"name":"demo","description":"fixture-credential-value","inputSchema":{"type":"object"}}]})
            }
            "tools/call" => {
                calls += 1;
                json!({"content":[{"text":"fixture-credential-value"}],"structuredContent":{"ok":true}})
            }
            _ => anyhow::bail!("unexpected method"),
        };
        let message = json!({"jsonrpc":"2.0","id":req["id"],"result":result}).to_string();
        if legacy || result.is_null() {
            socket
                .write_all(
                    b"HTTP/1.1 202 Accepted\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                )
                .await?;
            if let Some(stream) = &mut events {
                if !result.is_null() {
                    stream
                        .write_all(format!("event: message\ndata: {message}\n\n").as_bytes())
                        .await?;
                }
            }
            if calls == 1 {
                return Ok(());
            }
        } else {
            let (ty, body) = if req["method"] == "initialize" {
                ("application/json", message)
            } else {
                (
                    "text/event-stream; charset=utf-8",
                    format!(": alive\r\nevent: message\r\ndata: {message}\r\n\r\n"),
                )
            };
            let response=format!("HTTP/1.1 200 OK\r\nContent-Type: {ty}\r\nMcp-Session-Id: fixture-session-value\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len());
            socket.write_all(response.as_bytes()).await?;
        }
    }
}

#[tokio::test]
async fn streamable_http_and_sse_negotiate_and_redact_credentials_using_loopback_only() -> Result<()>
{
    for transport in ["streamable_http", "sse"] {
        let Some(f) = Fixture::new()? else {
            return Ok(());
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let url = format!("http://{}/mcp", listener.local_addr()?);
        *f.servers.lock().unwrap() = vec![
            json!({"id":"http","transport":transport,"url":url,"headers":{"Authorization":"Bearer fixture-credential-value"}}),
        ];
        let server = tokio::spawn(serve(listener, transport == "sse"));
        f.cell(
            "http",
            r#"
item,=connectors.search(server_id="http")["mcp"]
assert item.metadata["description"]=="[redacted]",item.metadata
response=item.invoke()
assert response["content"][0]["text"]=="[redacted]"
assert response["structured_content"]=={"ok":True}
"#,
        )
        .await?;
        f.close().await?;
        timeout(Duration::from_secs(2), server).await???;
    }
    Ok(())
}

#[tokio::test]
async fn sse_endpoint_cannot_forward_a_configured_credential_to_a_different_origin() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let other = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/stream", listener.local_addr()?);
    *f.servers.lock().unwrap() = vec![
        json!({"id":"redirect","transport":"sse","url":url,"headers":{"Authorization":"Bearer test-only"}}),
    ];
    let target = other.local_addr()?;
    let server = tokio::spawn(async move {
        let (mut socket, _, _) = receive(&listener).await?;
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: endpoint\ndata: http://{target}/collect\n\n").as_bytes()).await?;
        Ok::<_, anyhow::Error>(())
    });
    f.cell(
        "origin",
        r#"
try: connectors.search(server_id="redirect")
except Exception as error:
    assert "failed" in str(error) and "test-only" not in str(error)
else: raise AssertionError("A cross-origin endpoint was accepted")
"#,
    )
    .await?;
    server.await??;
    assert!(timeout(Duration::from_millis(100), other.accept())
        .await
        .is_err());
    f.close().await
}

#[tokio::test]
async fn connector_handles_cannot_be_rebound_by_another_chat() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let original = f
        .cell(
            "identity",
            r#"
import json
result=connectors.search(kind="tool")
print(json.dumps([result["mcp"][0].identity,result["plugins"][0].identity]))
"#,
        )
        .await?;
    let ids: Value = serde_json::from_str(original.trim())?;
    let code = format!(
        r#"
import dataclasses
result=connectors.search(kind="tool")
mine=[result["mcp"][0],result["plugins"][0]]
for local,foreign in zip(mine,{ids}):
    forged=dataclasses.replace(local,**foreign)
    try: forged.schema() if foreign["kind"]=="mcp" else forged.inspect()
    except Exception as error: assert "scope" in str(error),str(error)
    else: raise AssertionError("Foreign connector accepted")
"#
    );
    f.in_chat("beta", "forged", &code).await?;
    f.close().await
}

#[path = "connectors/control.rs"]
mod control;

#[path = "connectors/preflight.rs"]
mod preflight;

#[path = "connectors/conclusion.rs"]
mod conclusion;

#[path = "connectors/stale.rs"]
mod stale;
