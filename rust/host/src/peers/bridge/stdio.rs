use super::{
    contract,
    discovery::{self, Descriptor},
    failure,
    identity::Owner,
    parse_payload, Failure, MAX_REQUEST, MAX_RESPONSE,
};
use anyhow::{ensure, Context, Result};
use reqwest::{redirect::Policy, Client};
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, Write},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{runtime::Builder, sync::Mutex};
use variant1_kernel_supervisor::repl::read_frame;

pub(super) struct Arguments {
    pub harness: String,
    pub profile: String,
    pub root: Option<PathBuf>,
}

impl Arguments {
    pub fn parse(args: &[String]) -> Result<Self> {
        let (pairs, extra) = args.as_chunks::<2>();
        ensure!(extra.is_empty(), "missing peer bridge argument");
        let (mut harness, mut profile, mut root) = (None, None, None);
        for [name, value] in pairs {
            ensure!(!value.is_empty(), "empty peer bridge option");
            match name.as_str() {
                "--harness" if harness.is_none() => harness = Some(value.clone()),
                "--profile-id" if profile.is_none() => profile = Some(value.clone()),
                "--discovery-dir" if root.is_none() => {
                    let path = PathBuf::from(value);
                    ensure!(
                        path.is_absolute(),
                        "peer discovery requires an absolute directory"
                    );
                    root = Some(path);
                }
                _ => anyhow::bail!("invalid or repeated peer bridge option"),
            }
        }
        Ok(Self {
            harness: harness.context("missing harness")?,
            profile: profile.context("missing profile")?,
            root,
        })
    }
}

struct Session {
    args: Arguments,
    http: Client,
    connection: String,
    instance: String,
    epoch: i64,
    active: bool,
}

impl Session {
    fn new(args: Arguments) -> Result<Self> {
        Ok(Self {
            args,
            http: Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .retry(reqwest::retry::never())
                .http1_only()
                .pool_max_idle_per_host(0)
                .build()?,
            connection: format!("mcp_{}", discovery::random::<16>()?),
            instance: String::new(),
            epoch: 0,
            active: false,
        })
    }

    async fn post(&self, server: &Descriptor, mut payload: Value, seconds: u64) -> Result<Value> {
        payload["connection_id"] = self.connection.clone().into();
        payload["epoch"] = self.epoch.into();
        let body = serde_json::to_vec(&payload)?;
        ensure!(body.len() <= MAX_REQUEST, "oversized peer call");
        let mut response = self
            .http
            .post(&server.url)
            .timeout(Duration::from_secs(seconds))
            .bearer_auth(server.token.as_str())
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await?;
        ensure!(response.status().is_success(), "peer request rejected");
        let mut raw = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                chunk.len() <= MAX_RESPONSE - raw.len(),
                "oversized peer response"
            );
            raw.extend_from_slice(&chunk);
        }
        let reply = parse_payload(&raw)?;
        ensure!(
            reply["ok"].is_boolean()
                && if reply["ok"] == true {
                    reply.get("result").is_some()
                } else {
                    reply["error"].is_object()
                },
            "invalid peer response"
        );
        Ok(reply)
    }

    async fn register(&mut self) -> Result<Descriptor> {
        let server = discovery::resolve(&self.args.profile, self.args.root.as_deref())?;
        if self.instance != server.instance {
            self.active = false;
            self.epoch = self.epoch.checked_add(1).context("peer epoch exhausted")?;
            self.instance = server.instance.clone();
        }
        if !self.active {
            let mut payload = Owner::local(&self.args.harness)?;
            payload["operation"] = "register".into();
            for attempt in 0..2 {
                let reply = self.post(&server, payload.clone(), 15).await?;
                if reply["ok"] == true {
                    ensure!(
                        reply["result"]["epoch"] == self.epoch
                            && reply["result"]["connection_id"] == self.connection
                            && reply["result"]["native_session_id"] == payload["native_session_id"],
                        "invalid registration"
                    );
                    self.active = true;
                    break;
                }
                if attempt == 0 && reply["error"]["code"] == "peer_connection_epoch_expired" {
                    if let Some(next) = reply["error"]["next_epoch"]
                        .as_i64()
                        .filter(|v| *v > self.epoch)
                    {
                        self.epoch = next;
                        continue;
                    }
                }
                return Err(failure("connection_failed", "Peer registration failed."));
            }
        }
        Ok(server)
    }

    async fn heartbeat(&mut self) -> Result<()> {
        let server = self.register().await?;
        let reply = self
            .post(&server, json!({"operation":"heartbeat"}), 3)
            .await?;
        ensure!(reply["ok"] == true, "peer heartbeat rejected");
        Ok(())
    }

    async fn disconnect(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        if let Ok(server) = discovery::resolve(&self.args.profile, self.args.root.as_deref()) {
            if server.instance == self.instance {
                let _ = self
                    .post(&server, json!({"operation":"disconnect"}), 2)
                    .await;
            }
        }
    }

    async fn call(&mut self, params: &Value) -> Value {
        let mut entered = false;
        let result: Result<Value> = async {
            let server = self.register().await?;
            let request = json!({"operation":"call","name":params["name"],
                "arguments":params.get("arguments").cloned().unwrap_or_else(||json!({}))});
            entered = true;
            self.post(&server, request, 15).await
        }
        .await;
        let (value, error) = match result {
            Ok(mut row) if row["ok"] == true => (row["result"].take(), false),
            Ok(mut row) => {
                if matches!(
                    row["error"]["code"].as_str(),
                    Some("peer_connection_stale" | "peer_connection_not_found")
                ) {
                    self.active = false;
                }
                (row["error"].take(), true)
            }
            Err(err) => {
                self.active = false;
                let body = if let Some(f) = err.downcast_ref::<Failure>() {
                    json!({"code":f.code,"message":f.message,"commit_state":f.commit_state})
                } else {
                    json!({"code":"bridge_confirmation_unavailable","message":"Peer confirmation unavailable.",
                        "commit_state":if entered {"unknown"}else{"not_committed"}})
                };
                (body, true)
            }
        };
        json!({"content":[{"type":"text","text":value.to_string()}],"isError":error})
    }
}

fn write(out: &mut impl Write, reply: Value) -> Result<()> {
    serde_json::to_writer(&mut *out, &reply)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn serve(args: Arguments, mut input: impl BufRead, mut out: impl Write) -> Result<()> {
    let rt = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let client = Arc::new(Mutex::new(Session::new(args)?));
    let mut heartbeat = None;
    let mut buf = Vec::new();
    let result = (|| -> Result<()> {
        while read_frame(&mut input, &mut buf, MAX_REQUEST - 1)? {
            let request = match parse_payload(&buf) {
                Ok(value) if value.is_object() => value,
                _ => {
                    write(
                        &mut out,
                        json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Invalid JSON"}}),
                    )?;
                    continue;
                }
            };
            let id = &request["id"];
            if id.is_null() {
                continue;
            }
            let params = &request["params"];
            let result = match request["method"].as_str() {
                Some("initialize") => {
                    if heartbeat.is_none() {
                        let service = client.clone();
                        heartbeat = Some(rt.spawn(async move {
                            loop {
                                {
                                    let mut session = service.lock().await;
                                    if session.heartbeat().await.is_err() {
                                        session.active = false;
                                    }
                                }
                                tokio::time::sleep(Duration::from_secs(3)).await;
                            }
                        }));
                    }
                    contract::initialize(&params["protocolVersion"])
                }
                Some("tools/list") => json!({"tools":*contract::TOOLS}),
                Some("ping") => json!({}),
                Some("tools/call") => rt.block_on(async { client.lock().await.call(params).await }),
                _ => {
                    write(
                        &mut out,
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unknown method"}}),
                    )?;
                    continue;
                }
            };
            write(&mut out, json!({"jsonrpc":"2.0","id":id,"result":result}))?;
        }
        Ok(())
    })();
    if let Some(task) = heartbeat {
        task.abort();
    }
    rt.block_on(async {
        client.lock().await.disconnect().await;
    });
    result
}

pub fn run_stdio(args: &[String]) -> Result<()> {
    serve(
        Arguments::parse(args)?,
        io::stdin().lock(),
        io::stdout().lock(),
    )
}

#[cfg(test)]
#[tokio::test]
async fn uncertain_confirmation_never_repeats_a_call_or_follows_redirects() {
    use axum::{response::Redirect, routing::post, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let root = tempfile::tempdir().unwrap();
    let discovery = root.path().join("registry");
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let publication = discovery::Publication::new(
        root.path(),
        &discovery,
        listener.local_addr().unwrap().port(),
    )
    .unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    let router = Router::new().route(
        "/peers/bridge",
        post(move || async move {
            observed.fetch_add(1, Ordering::Relaxed);
            Redirect::temporary("/peers/bridge")
        }),
    );
    let service = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut session = Session::new(Arguments {
        harness: "grok".into(),
        profile: publication.profile.clone(),
        root: Some(discovery),
    })
    .unwrap();
    session.instance = discovery::resolve(&session.args.profile, session.args.root.as_deref())
        .unwrap()
        .instance;
    session.epoch = 1;
    session.active = true;
    let result = session
        .call(
            &json!({"name":"peers_send","arguments":{"peer_id":"chat:test","text":"once",
        "request_id":"original","message_kind":"notice"}}),
        )
        .await;
    assert_eq!(result["isError"], true);
    let error: Value =
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(error["commit_state"], "unknown");
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert!(!session.active);
    service.abort();
}
