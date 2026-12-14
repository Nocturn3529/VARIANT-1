use anyhow::{bail, ensure, Context, Result};
use reqwest::{Client, Method, RequestBuilder};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::{
    client_async,
    tungstenite::{client::IntoClientRequest, Error as WsError},
    WebSocketStream,
};

use super::{secret, RUNTIME_HEADER};

#[cfg(unix)]
type LocalStream = tokio::net::UnixStream;
#[cfg(windows)]
type LocalStream = tokio::net::TcpStream;

#[derive(Deserialize)]
struct Startup {
    pid: u32,
    port: u16,
    instance_id: String,
    version: String,
}

pub struct Adapter {
    http: Client,
    #[cfg(unix)]
    directory: tempfile::TempDir,
    #[cfg(windows)]
    port: u16,
    #[cfg(windows)]
    redirected: Option<variant1_workbench_files::windows::VenvChild>,
    origin: String,
    pub key: String,
}

fn interpreter(root: &Path) -> Result<PathBuf> {
    let path = root.join(if cfg!(windows) {
        "backend/.venv/Scripts/python.exe"
    } else {
        "backend/.venv/bin/python"
    });
    ensure!(
        path.is_file(),
        "backend environment is missing; run npm run setup:backend"
    );
    Ok(path)
}

impl Adapter {
    pub async fn start(
        root: &Path,
        port: u16,
        token: &str,
        instance: &str,
        version: &str,
    ) -> Result<(Self, Child)> {
        let key = secret()?;
        let http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(2));
        #[cfg(unix)]
        let directory = {
            use std::os::unix::fs::PermissionsExt;
            tempfile::Builder::new()
                .permissions(std::fs::Permissions::from_mode(0o700))
                .prefix("v1-")
                .tempdir_in("/tmp")?
        };
        #[cfg(unix)]
        let socket = directory.path().join("service.sock");
        #[cfg(unix)]
        let http = http.unix_socket(socket.clone());
        #[cfg(windows)]
        let socket: Option<PathBuf> = None;
        let http = http.build()?;
        let python = interpreter(root)?;
        let mut command = Command::new(&python);
        command
            .arg("-u")
            .arg(root.join("backend/server.py"))
            .arg("--host-adapter")
            .env("VARIANT1_BACKEND_INSTANCE_ID", instance)
            .env_remove("VARIANT1_RUST_HOST")
            .env_remove("VARIANT1_RUST_HOST_MODE")
            .env_remove("VARIANT1_RUST_PROVISION_CREDENTIALS")
            .env_remove("VARIANT1_RUST_MODEL_CREDENTIALS")
            .env_remove("VARIANT1_RUST_SERVICE_CREDENTIALS")
            .env_remove("VARIANT1_RUST_GOOGLE_OAUTH_CLIENT")
            .env_remove("VARIANT1_RUST_GROK_HOME")
            .env_remove("VARIANT1_RUST_GROK_EXECUTABLE")
            .env_remove("VARIANT1_RUST_MESSAGING")
            .env_remove("VARIANT1_RUST_MESSAGING_PLUGINS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let mut child = command
            .spawn()
            .context("starting the Python service runtime")?;
        let launcher = child.id().context("missing Python launcher identity")?;
        let mut config = serde_json::to_vec(&json!({
            "port": port, "token": token, "host_pid": std::process::id(),
            "launcher_pid": launcher, "private_key": key, "instance_id": instance, "socket": socket,
        }))?;
        config.push(b'\n');
        let mut input = child.stdin.take().context("missing service control pipe")?;
        input.write_all(&config).await?;
        drop(input);
        let output = child.stdout.take().context("missing service status pipe")?;
        let mut response = String::new();
        BufReader::new(output.take(4096))
            .read_line(&mut response)
            .await?;
        let handshake: Startup =
            serde_json::from_str(&response).context("service startup failed")?;
        ensure!(
            handshake.instance_id == instance && handshake.version == version,
            "unexpected service identity or version"
        );
        #[cfg(unix)]
        ensure!(handshake.pid == launcher, "unexpected service process");
        #[cfg(windows)]
        let redirected = if handshake.pid == launcher {
            None
        } else {
            Some(
                variant1_workbench_files::windows::venv_child(launcher, handshake.pid, &python)
                    .context("unexpected service process")?,
            )
        };
        #[cfg(unix)]
        ensure!(handshake.port == 0, "unexpected service listener");
        #[cfg(windows)]
        ensure!(handshake.port > 0, "missing service listener");
        let service = Self {
            http,
            key,
            #[cfg(unix)]
            directory,
            #[cfg(windows)]
            port: handshake.port,
            #[cfg(windows)]
            redirected,
            origin: format!("127.0.0.1:{}", handshake.port.max(1)),
        };
        loop {
            if let Some(status) = child.try_wait()? {
                bail!("service exited during startup ({status})");
            }
            service.check_process()?;
            if let Ok(health) = service.health().await {
                ensure!(
                    health["instance_id"] == instance && health["version"] == version,
                    "service identity mismatch"
                );
                if health["status"] == "ok" && health["ready"] == true {
                    break;
                }
                ensure!(health["status"] != "error", "service startup failed");
            }
            sleep(Duration::from_millis(50)).await;
        }
        Ok((service, child))
    }

    fn check_process(&self) -> std::io::Result<()> {
        #[cfg(windows)]
        if self.redirected.as_ref().is_some_and(|pair| !pair.is_live()) {
            return Err(std::io::Error::other("Python service no longer available"));
        }
        Ok(())
    }

    pub fn request(&self, method: Method, target: &str) -> Result<RequestBuilder> {
        self.check_process()?;
        Ok(self
            .http
            .request(method, format!("http://{}{target}", self.origin))
            .header(RUNTIME_HEADER, &self.key))
    }

    pub async fn health(&self) -> Result<Value> {
        Ok(self
            .request(Method::GET, "/health")?
            .timeout(Duration::from_millis(1200))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    pub async fn connect(&self, target: &str) -> Result<WebSocketStream<LocalStream>, WsError> {
        self.check_process()?;
        #[cfg(unix)]
        let stream = LocalStream::connect(self.directory.path().join("service.sock")).await?;
        #[cfg(windows)]
        let stream = LocalStream::connect((std::net::Ipv4Addr::LOCALHOST, self.port)).await?;
        self.check_process()?;
        let mut request = format!("ws://{}{target}", self.origin).into_client_request()?;
        request
            .headers_mut()
            .insert(RUNTIME_HEADER, self.key.parse()?);
        let (websocket, _) = client_async(request, stream).await?;
        Ok(websocket)
    }

    pub async fn stop(&self, child: &mut Child, token: &str) -> Result<()> {
        if let Ok(shutdown) = self.request(Method::POST, "/shutdown") {
            let _ = shutdown
                .bearer_auth(token)
                .timeout(Duration::from_millis(900))
                .send()
                .await;
        }
        if let Ok(result) = timeout(Duration::from_secs(5), child.wait()).await {
            let status = result?;
            ensure!(status.success(), "service exited with {status}");
        } else {
            child.kill().await?;
            bail!("service did not stop before its shutdown deadline");
        }
        Ok(())
    }
}
