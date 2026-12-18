use serde_json::{json, Value};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    time::timeout,
};

const HOST: &str = env!("CARGO_BIN_EXE_variant1-host");

struct Client {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
    serial: u32,
}

fn isolated(executable: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(executable);
    cmd.kill_on_drop(true)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env("PYTHONDONTWRITEBYTECODE", "1");
    for key in [
        "SystemRoot",
        "SYSTEMROOT",
        "WINDIR",
        "PATH",
        "COMSPEC",
        "PATHEXT",
        "LANG",
        "LC_ALL",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd
}

impl Client {
    fn start(mut cmd: Command, profile: &str, root: Option<&Path>) -> Self {
        cmd.args([
            "--peer-bridge",
            "--harness",
            "grok",
            "--profile-id",
            profile,
        ]);
        if let Some(root) = root {
            cmd.arg("--discovery-dir").arg(root);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Self {
            child,
            lines,
            serial: 0,
        }
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.serial += 1;
        let request = json!({"jsonrpc":"2.0","method":method,"id":self.serial,"params":params});
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let line = timeout(Duration::from_secs(18), self.lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let mut data: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(data["id"], self.serial);
        assert!(data["error"].is_null(), "{data}");
        data["result"].take()
    }

    async fn call(&mut self, name: &str, args: Value) -> Value {
        let result = self
            .rpc("tools/call", json!({"name":name,"arguments":args}))
            .await;
        let payload: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            result["isError"],
            payload.get("code").is_some(),
            "{payload}"
        );
        payload
    }

    async fn close(mut self) {
        drop(self.child.stdin.take());
        assert!(timeout(Duration::from_secs(6), self.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success());
    }
}

#[tokio::test]
async fn offline_stdio_discovers_tools_without_creating_a_profile() {
    let tmp = tempfile::tempdir().unwrap();
    let mut client = Client::start(isolated(Path::new(HOST), tmp.path()), &"a".repeat(32), None);
    let hello = client
        .rpc("initialize", json!({"protocolVersion":"2025-06-18"}))
        .await;
    assert_eq!(hello["protocolVersion"], "2025-06-18");
    assert_eq!(hello["serverInfo"]["name"], "variant1-peers");
    let list = client.rpc("tools/list", json!({})).await;
    assert_eq!(list["tools"].as_array().unwrap().len(), 7);
    assert_eq!(client.rpc("ping", json!({})).await, json!({}));
    let result = client.call("peers_connection", json!({})).await;
    assert_eq!(result["code"], "service_offline");
    assert_eq!(result["commit_state"], "not_committed");
    client.close().await;
    assert!(!tmp.path().join("data").exists());
    assert!(!tmp.path().join("config").exists());
}

#[cfg(unix)]
mod live {
    mod grok;

    use super::*;
    use reqwest::Client as Http;
    use sha2::{Digest, Sha256};
    use std::fs;
    use tokio::time::sleep;

    fn app() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
    }

    fn harness(home: &Path, id: &str, legacy: bool) -> Command {
        let path = home.join("grok");
        if !path.exists() {
            use std::io::Write;
            let mut compiler = std::process::Command::new("rustc")
                .arg("-o")
                .arg(&path)
                .arg("-")
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            compiler
                .stdin
                .take()
                .unwrap()
                .write_all(
                    br#"
                fn main() {
                    let mut args = std::env::args_os().skip(1);
                    let status = std::process::Command::new(args.next().unwrap())
                        .args(args).status().unwrap();
                    std::process::exit(status.code().unwrap_or(1));
                }
            "#,
                )
                .unwrap();
            assert!(compiler.wait().unwrap().success());
        }
        let mut cmd = isolated(&path, home);
        cmd.env("GROK_SESSION_ID", id);
        if legacy {
            cmd.arg(app().join("backend/.venv/bin/python"))
                .arg(app().join("backend/server.py"));
        } else {
            cmd.arg(HOST);
        }
        cmd
    }

    struct Server {
        child: Child,
        http: Http,
        base: String,
        token: String,
    }

    impl Server {
        async fn start(profile: &Path, enabled: bool) -> Self {
            let config = profile.join("config");
            fs::create_dir_all(&config).unwrap();
            fs::copy(
                app().join("config/llm_config.default.json"),
                config.join("llm_config.json"),
            )
            .unwrap();
            let record = profile.join("backend.json");
            let mut cmd = isolated(Path::new(HOST), profile);
            cmd.arg("--app-root")
                .arg(app())
                .arg("--port-file")
                .arg(&record)
                .env("VARIANT1_DATA_DIR", profile)
                .env("VARIANT1_UI_PID", std::process::id().to_string())
                .env("VARIANT1_RUST_HOST_MODE", "native")
                .env("VARIANT1_CUA_DRIVER", "disabled");
            if enabled {
                cmd.env("VARIANT1_RUST_PEER_DISCOVERY", profile.join("registry"));
            }
            let mut child = cmd.spawn().unwrap();
            let http = Http::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(4))
                .build()
                .unwrap();
            let (base, token) = timeout(Duration::from_secs(48), async {
                loop {
                    assert!(child.try_wait().unwrap().is_none(), "host failed to start");
                    if let Ok(raw) = fs::read(&record) {
                        let fields: Value = serde_json::from_slice(&raw).unwrap();
                        let base = format!("http://127.0.0.1:{}", fields["port"].as_u64().unwrap());
                        if let Ok(response) = http.get(format!("{base}/health")).send().await {
                            let health = response.json::<Value>().await.unwrap();
                            if health["ready"] == true {
                                assert_eq!(health["service_runtime"], "native");
                                break (base, fields["token"].as_str().unwrap().to_owned());
                            }
                        }
                    }
                    sleep(Duration::from_millis(40)).await;
                }
            })
            .await
            .unwrap();
            Self {
                child,
                http,
                base,
                token,
            }
        }

        async fn post(&self, token: &str, payload: &Value) -> reqwest::Response {
            self.http
                .post(format!("{}/peers/bridge", self.base))
                .bearer_auth(token)
                .json(payload)
                .send()
                .await
                .unwrap()
        }
        async fn close(mut self) {
            let reply = self
                .http
                .post(format!("{}/shutdown", self.base))
                .bearer_auth(&self.token)
                .send()
                .await
                .unwrap();
            assert_eq!(reply.status(), 202);
            assert!(timeout(Duration::from_secs(15), self.child.wait())
                .await
                .unwrap()
                .unwrap()
                .success());
        }
    }

    #[tokio::test]
    #[ignore = "uses the source backend Python environment and a private loopback host"]
    async fn compiled_host_and_legacy_stdio_fence_owner_delivery_and_restart() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().canonicalize().unwrap();
        let dir = profile.join("registry");
        let id =
            format!("{:x}", Sha256::digest(profile.to_str().unwrap().as_bytes()))[..32].to_owned();
        let off = Server::start(&profile, false).await;
        assert_eq!(off.post(&off.token, &json!({})).await.status(), 404);
        assert!(!dir.exists());
        off.close().await;
        let server = Server::start(&profile, true).await;
        let record = || {
            fs::read_dir(dir.join(&id))
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path()
        };
        let path = record();
        let publication: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let token = publication["token"].as_str().unwrap();
        assert_eq!(server.post(&server.token, &json!({})).await.status(), 401);
        let client = |who: &str, legacy: bool| {
            Client::start(harness(&profile, who, legacy), &id, Some(&dir))
        };
        let mut first = client("alpha", false);
        let owner = first.call("peers_connection", json!({})).await;
        assert_eq!(owner["peer_id"], "grok:alpha", "{owner}");
        assert_eq!(owner["delivery_mode"], "inbox");
        assert_eq!(owner["automatic_wake_available"], false);
        let mut second = client("beta", true);
        let identity = second.call("peers_connection", json!({})).await;
        assert_eq!(identity["peer_id"], "grok:beta", "{identity}");
        let list = first
            .call("peers_list", json!({"kind":"external_harness"}))
            .await;
        assert_eq!(list["items"].as_array().unwrap().len(), 2);
        let mut args = json!({"peer_id":"grok:beta","text":"नमस्ते 東京","request_id":"once"});
        assert_eq!(
            first.call("peers_send", args.clone()).await["code"],
            "peer_delivery_unavailable"
        );
        args["message_kind"] = "notice".into();
        args["sender_peer_id"] = "chat:forged".into();
        assert_eq!(
            first.call("peers_send", args.clone()).await["code"],
            "peer_tool_arguments_invalid"
        );
        args.as_object_mut().unwrap().remove("sender_peer_id");
        let sent = first.call("peers_send", args.clone()).await;
        assert_eq!(sent["origin"]["authority"], "peer", "{sent}");
        assert_eq!(sent["sender_peer_id"], "grok:alpha");
        assert_eq!(sent["schema"], "variant1.peer-message.v2");
        assert_eq!(
            first.call("peers_send", args.clone()).await["message_id"],
            sent["message_id"]
        );
        let mut edited = args.clone();
        edited["text"] = "different".into();
        assert_eq!(
            first.call("peers_send", edited).await["code"],
            "peer_request_conflict"
        );
        let page = second.call("peers_inbox", json!({})).await;
        assert_eq!(page["messages"].as_array().unwrap().len(), 1);
        assert_eq!(page["messages"][0]["content"], "नमस्ते 東京");
        let parent = json!({"message_id":sent["message_id"]});
        let answer = second
            .call(
                "peers_reply",
                json!({"message_id":sent["message_id"],"text":"yes","request_id":"response"}),
            )
            .await;
        assert_eq!(answer["message_kind"], "result");
        assert_eq!(answer["target_peer_id"], "grok:alpha");
        assert_eq!(answer["exchange_id"], sent["message_id"]);
        let receipt = first
            .call("peers_inspect_request", json!({"request_id":"once"}))
            .await;
        assert_eq!(receipt["state"], "replied");
        let mut stranger = client("gamma", false);
        assert_eq!(
            stranger.call("peers_inspect", parent.clone()).await["code"],
            "peer_message_forbidden"
        );
        stranger.close().await;
        let mut duplicate = client("alpha", false);
        assert_eq!(
            duplicate.call("peers_connection", json!({})).await["status"],
            "conflicted"
        );
        assert_eq!(
            first.call("peers_send", args.clone()).await["code"],
            "peer_connection_conflicted"
        );
        duplicate.close().await;
        let active = first.call("peers_connection", json!({})).await;
        assert_eq!(active["status"], "active", "{active}");
        let stale = json!({"operation":"call","connection_id":owner["connection_id"],"epoch":owner["connection_epoch"],"name":"peers_inbox"});
        second.close().await;
        server.close().await;
        assert!(!path.exists());
        let restarted = Server::start(&profile, true).await;
        let new: Value = serde_json::from_slice(&fs::read(record()).unwrap()).unwrap();
        assert_eq!(restarted.post(token, &stale).await.status(), 401);
        let rejected = restarted
            .post(new["token"].as_str().unwrap(), &stale)
            .await
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(rejected["error"]["commit_state"], "not_committed");
        assert_eq!(
            first.call("peers_send", args).await["message_id"],
            sent["message_id"]
        );
        assert_eq!(
            first.call("peers_inspect", parent).await["state"],
            "replied"
        );
        first.close().await;
        restarted.close().await;
    }
}
