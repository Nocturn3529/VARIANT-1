use super::{required, MAX_FRAME};
use anyhow::{anyhow, bail, ensure, Context, Result};
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE},
    Client, Response, Url,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, io::ErrorKind, path::Path, time::Duration};
use tokio::time::{sleep, timeout};
use variant1_execution_hosts::{Process, SpawnSpec, Stream, Transport};
use variant1_kernel_supervisor::bridge::{canonicalize, parse_payload};

#[derive(Debug)]
pub(super) struct Rejected;

impl std::fmt::Display for Rejected {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str("MCP remote request rejected")
    }
}

impl std::error::Error for Rejected {}

pub(super) struct Wire {
    channel: Channel,
    redactions: Vec<String>,
}

enum Channel {
    Pipe {
        process: Box<Process>,
        pending: Lines,
    },
    Http(Box<Http>),
}

struct Http {
    client: Client,
    endpoint: Url,
    legacy: Option<Events>,
    session: Option<HeaderValue>,
    protocol: Option<HeaderValue>,
}

#[derive(Default)]
struct Lines {
    data: Vec<u8>,
    start: usize,
    scanned: usize,
}

impl Lines {
    fn push(&mut self, more: &[u8]) -> Result<()> {
        self.data.drain(..self.start);
        self.start = 0;
        ensure!(
            self.data.len() + more.len() <= MAX_FRAME,
            "MCP frame too large"
        );
        self.data.extend_from_slice(more);
        Ok(())
    }

    fn line(&mut self) -> Result<Option<&str>> {
        let left = &self.data[self.start..];
        let Some(n) = left[self.scanned..].iter().position(|&byte| byte == b'\n') else {
            self.scanned = left.len();
            return Ok(None);
        };
        let n = n + self.scanned;
        self.start += n + 1;
        self.scanned = 0;
        Ok(Some(
            std::str::from_utf8(&left[..n])?.trim_end_matches('\r'),
        ))
    }
}

struct Events {
    response: Response,
    pending: Lines,
}

impl Events {
    fn from(response: Response) -> Result<Self> {
        ensure!(
            content_type(&response) == "text/event-stream",
            "expected MCP event stream"
        );
        Ok(Self {
            response,
            pending: Lines::default(),
        })
    }

    async fn next(&mut self) -> Result<(String, String)> {
        let mut event = String::new();
        let mut data = String::new();
        loop {
            while let Some(line) = self.pending.line()? {
                if line.is_empty() {
                    if !data.is_empty() {
                        data.pop();
                        return Ok((event, data));
                    }
                    event.clear();
                    continue;
                }
                let (field, value) = line.split_once(':').unwrap_or((line, ""));
                let value = value.strip_prefix(' ').unwrap_or(value);
                match field {
                    "event" => event = value.into(),
                    "data" => {
                        ensure!(data.len() + value.len() < MAX_FRAME, "MCP event too large");
                        data.push_str(value);
                        data.push('\n')
                    }
                    _ => {}
                }
            }
            self.pending.push(
                &self
                    .response
                    .chunk()
                    .await?
                    .context("MCP event stream closed")?,
            )?;
        }
    }

    async fn message(&mut self) -> Result<Value> {
        loop {
            let (event, data) = self.next().await?;
            if (event.is_empty() || event == "message") && !data.trim().is_empty() {
                return Ok(parse_payload(data.as_bytes())?);
            }
        }
    }
}

fn content_type(response: &Response) -> &str {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
}

fn settings(spec: &Value, key: &str) -> Result<BTreeMap<String, String>> {
    match spec.get(key) {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(v) => serde_json::from_value(v.clone()).map_err(|_| anyhow!("invalid MCP settings")),
    }
}

fn sensitive(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "token",
        "secret",
        "key",
        "password",
        "passwd",
        "credential",
        "authorization",
        "cookie",
        "auth",
    ]
    .iter()
    .any(|s| key.contains(s))
}

pub(super) fn redact_value(value: &mut Value, redactions: &[String]) -> Result<()> {
    let clean = |text: &mut String| -> Result<()> {
        for fragment in redactions {
            if !fragment.is_empty() && text.contains(fragment) {
                ensure!(text.len() <= MAX_FRAME, "connector response too large");
                *text = text.replace(fragment, "[redacted]");
            }
        }
        Ok(())
    };
    match value {
        Value::String(text) => clean(text)?,
        Value::Array(items) => {
            for item in items {
                redact_value(item, redactions)?
            }
        }
        Value::Object(map) => {
            ensure!(
                !map.contains_key("$variant1_handle")
                    && map.get("schema") != Some(&json!("variant1.browser-observation-wire.v1")),
                "connector returned reserved host data"
            );
            if redactions.is_empty() {
                return map
                    .values_mut()
                    .try_for_each(|item| redact_value(item, redactions));
            }
            for (mut key, mut item) in std::mem::take(map) {
                clean(&mut key)?;
                redact_value(&mut item, redactions)?;
                ensure!(
                    map.insert(key, item).is_none(),
                    "ambiguous connector response"
                );
            }
        }
        _ => {}
    }
    Ok(())
}

fn command(
    row: &Value,
    spec: &Value,
    cwd: &Path,
    redactions: &mut Vec<String>,
) -> Result<SpawnSpec> {
    let mut env = settings(spec, "env")?;
    env.retain(|key, _| variant1_execution_hosts::child_variable(key));
    for (key, value) in &env {
        if sensitive(key) {
            redactions.push(value.clone())
        }
    }
    let mut argv: Vec<String> = serde_json::from_value(spec["command"].clone())?;
    let executable = Path::new(argv.first().context("missing MCP command")?);
    let root = row["package_root"].as_str().map(Path::new);
    let configured = spec["cwd"].as_str().map(Path::new);
    let directory = match (root, configured) {
        (Some(base), Some(dir)) => {
            let dir = base.join(dir).canonicalize()?;
            ensure!(
                dir.starts_with(base.canonicalize()?),
                "MCP directory outside package"
            );
            dir
        }
        _ => root.or(configured).unwrap_or(cwd).to_path_buf(),
    };
    ensure!(
        directory.is_absolute() && directory.is_dir(),
        "invalid MCP working directory"
    );
    if !executable.is_absolute() {
        let mut resolved = None;
        if root.is_some() || configured.is_some() {
            let candidate = directory.join(executable);
            if candidate.is_file() {
                let path = candidate.canonicalize()?;
                ensure!(
                    path.starts_with(root.unwrap_or(&directory).canonicalize()?),
                    "MCP command escapes package"
                );
                resolved = Some(path);
            }
        }
        if resolved.is_none() && executable.components().count() == 1 {
            if let Some(path) = env.get("PATH") {
                resolved = std::env::split_paths(path)
                    .filter(|dir| dir.is_absolute())
                    .map(|dir| dir.join(executable))
                    .find(|file| file.is_file());
            }
        }
        argv[0] = resolved
            .context("MCP requires an explicit executable")?
            .to_str()
            .context("invalid MCP path")?
            .to_owned();
    }
    Ok(SpawnSpec {
        argv,
        cwd: directory.to_str().context("invalid MCP path")?.into(),
        env,
        shell: false,
        transport: Transport::Pipe,
        cols: 80,
        rows: 24,
    })
}

impl Wire {
    pub(super) fn live(&self) -> bool {
        match &self.channel {
            Channel::Pipe { process, .. } => matches!(process.try_wait(), Ok(None)),
            Channel::Http(_) => true,
        }
    }

    pub(super) async fn open(row: &Value, cwd: &Path) -> Result<Self> {
        let spec = row.get("descriptor").unwrap_or(row);
        let mut redactions = Vec::new();
        let channel = match spec["transport"].as_str().unwrap_or("stdio") {
            "stdio" => {
                let spec = command(row, spec, cwd, &mut redactions)?;
                let process = tokio::task::spawn_blocking(move || Process::spawn(spec)).await??;
                Channel::Pipe {
                    process: Box::new(process),
                    pending: Lines::default(),
                }
            }
            transport @ ("streamable_http" | "http" | "streamable-http" | "sse" | "legacy_sse") => {
                let mut endpoint = Url::parse(required(spec, "url")?)?;
                check_url(&endpoint)?;
                redactions.extend(endpoint.query_pairs().map(|(_, value)| value.into_owned()));
                let mut headers = HeaderMap::new();
                for (key, value) in settings(spec, "headers")? {
                    let name = HeaderName::from_bytes(key.as_bytes())?;
                    ensure!(
                        !matches!(
                            name.as_str(),
                            "host"
                                | "connection"
                                | "content-length"
                                | "transfer-encoding"
                                | "proxy-authorization"
                                | "mcp-protocol-version"
                                | "mcp-session-id"
                                | "content-type"
                                | "accept"
                        ),
                        "reserved MCP header"
                    );
                    let mut header = HeaderValue::from_str(&value)?;
                    header.set_sensitive(true);
                    headers.insert(name, header);
                    let private = spec["_private_headers"]
                        .as_array()
                        .is_some_and(|names| names.iter().any(|name| name == &key));
                    let scheme = value.split_once(' ').filter(|(prefix, _)| {
                        matches!(
                            prefix.to_ascii_lowercase().as_str(),
                            "bearer" | "basic" | "token"
                        )
                    });
                    if private || private_name(&key) || scheme.is_some() {
                        if let Some((_, token)) = value.split_once(' ') {
                            redactions.push(token.to_owned());
                        }
                        redactions.push(value);
                    }
                }
                let client = Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .default_headers(headers)
                    .connect_timeout(Duration::from_secs(10))
                    .build()?;
                let legacy = if matches!(transport, "sse" | "legacy_sse") {
                    let response = client
                        .get(endpoint.clone())
                        .header("accept", "text/event-stream")
                        .send()
                        .await?;
                    ensure!(response.status().is_success(), "MCP event stream rejected");
                    let mut events = Events::from(response)?;
                    let (kind, target) = events.next().await?;
                    ensure!(kind == "endpoint", "expected MCP endpoint event");
                    let target = endpoint.join(&target)?;
                    check_url(&target)?;
                    ensure!(
                        endpoint.origin() == target.origin(),
                        "MCP endpoint origin mismatch"
                    );
                    redactions.extend(target.query_pairs().map(|(_, value)| value.into_owned()));
                    endpoint = target;
                    Some(events)
                } else {
                    None
                };
                Channel::Http(Box::new(Http {
                    client,
                    endpoint,
                    legacy,
                    session: None,
                    protocol: None,
                }))
            }
            _ => bail!("unsupported MCP transport"),
        };
        redactions.retain(|value| !value.is_empty());
        redactions.sort_by_key(|key| std::cmp::Reverse(key.len()));
        redactions.dedup();
        Ok(Self {
            channel,
            redactions,
        })
    }

    pub(super) fn version(&mut self, version: &str) -> Result<()> {
        if let Channel::Http(http) = &mut self.channel {
            http.protocol = Some(HeaderValue::from_str(version)?);
        }
        Ok(())
    }

    async fn send(&mut self, payload: Value) -> Result<Option<Events>> {
        let mut body = serde_json::to_vec(&payload)?;
        ensure!(body.len() < MAX_FRAME, "MCP request too large");
        match &mut self.channel {
            Channel::Pipe { process, .. } => {
                body.push(b'\n');
                let mut bytes = body.as_slice();
                while !bytes.is_empty() {
                    drain(process)?;
                    match process.write(bytes) {
                        Ok(0) => bail!("MCP input closed"),
                        Ok(n) => bytes = &bytes[n..],
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            sleep(Duration::from_millis(2)).await
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                Ok(None)
            }
            Channel::Http(http) => {
                let response = http
                    .request(reqwest::Method::POST)
                    .header(CONTENT_TYPE, "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .body(body)
                    .send()
                    .await?;
                ensure!(response.status().is_success(), "MCP HTTP request failed");
                if let Some(id) = response.headers().get("mcp-session-id") {
                    if payload["method"] == "initialize" {
                        ensure!(!id.is_empty() && id.len() <= 4096, "invalid MCP session");
                        let mut id = id.clone();
                        id.set_sensitive(true);
                        http.session = Some(id);
                    } else {
                        ensure!(Some(id) == http.session.as_ref(), "MCP session mismatch")
                    }
                }
                if http.legacy.is_some()
                    || payload.get("method").is_none()
                    || payload.get("id").is_none()
                {
                    return Ok(None);
                }
                match content_type(&response) {
                    "application/json" => Ok(Some(Events {
                        response,
                        pending: Lines::default(),
                    })),
                    _ => Ok(Some(Events::from(response)?)),
                }
            }
        }
    }

    async fn receive(&mut self, stream: &mut Option<Events>) -> Result<Value> {
        match &mut self.channel {
            Channel::Pipe { process, pending } => {
                let mut buf = [0u8; 16384];
                loop {
                    if let Some(line) = pending.line()? {
                        return Ok(parse_payload(line.as_bytes())?);
                    }
                    drain(process)?;
                    match process.read(Stream::Stdout, &mut buf) {
                        Ok(0) => bail!("MCP output closed"),
                        Ok(n) => pending.push(&buf[..n])?,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            sleep(Duration::from_millis(2)).await
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
            }
            Channel::Http(http) => {
                let events = http
                    .legacy
                    .as_mut()
                    .or(stream.as_mut())
                    .context("MCP response missing")?;
                if content_type(&events.response) == "application/json" {
                    let mut body = Vec::new();
                    while let Some(chunk) = events.response.chunk().await? {
                        ensure!(
                            body.len() + chunk.len() <= MAX_FRAME,
                            "MCP response too large"
                        );
                        body.extend_from_slice(&chunk);
                    }
                    Ok(parse_payload(&body)?)
                } else {
                    events.message().await
                }
            }
        }
    }

    pub(super) async fn rpc(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
    ) -> Result<Option<Value>> {
        let mut stream = self
            .send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        for _ in 0..4096 {
            let mut msg = self.receive(&mut stream).await?;
            ensure!(msg["jsonrpc"] == "2.0", "invalid MCP message");
            if let Some(name) = msg["method"].as_str() {
                if let Some(request) = msg.get("id") {
                    let reply = if name == "ping" {
                        json!({"jsonrpc":"2.0","id":request,"result":{}})
                    } else {
                        json!({"jsonrpc":"2.0","id":request,"error":{"code":-32601,"message":"Unsupported client method"}})
                    };
                    self.send(reply).await?;
                }
                continue;
            }
            ensure!(msg["id"] == id, "MCP request mismatch");
            if let Some(error) = msg.get("error") {
                if error["code"] == -32601 {
                    return Ok(None);
                }
                ensure!(error["code"].is_i64(), "invalid MCP error");
                return Err(Rejected.into());
            }
            let mut result = msg["result"].take();
            ensure!(result.is_object(), "invalid MCP result");
            canonicalize(&mut result)?;
            if let Channel::Http(http) = &self.channel {
                if let Some(id) = http.session.as_ref().and_then(|v| v.to_str().ok()) {
                    redact_value(&mut result, &[id.to_owned()])?;
                }
            }
            redact_value(&mut result, &self.redactions)?;
            return Ok(Some(result));
        }
        bail!("too many unsolicited MCP messages")
    }

    pub(super) async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(json!({"jsonrpc":"2.0","method":method,"params":params}))
            .await?;
        Ok(())
    }

    pub(super) async fn close(self) {
        match self.channel {
            Channel::Http(mut http) => {
                if let Some(cleanup) = http.cleanup() {
                    let _ = cleanup.await;
                }
            }
            Channel::Pipe { process, .. } => {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = process.close_input();
                    drop(process);
                })
                .await;
            }
        }
    }
}

impl Http {
    fn cleanup(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        self.session.as_ref()?;
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        let request = self.request(reqwest::Method::DELETE);
        self.session = None;
        Some(runtime.spawn(async move {
            let _ = timeout(Duration::from_millis(500), request.send()).await;
        }))
    }

    fn request(&self, method: reqwest::Method) -> reqwest::RequestBuilder {
        let mut request = self.client.request(method, self.endpoint.clone());
        if let Some(version) = &self.protocol {
            request = request.header("mcp-protocol-version", version)
        }
        if let Some(id) = &self.session {
            request = request.header("mcp-session-id", id)
        }
        request
    }
}

impl Drop for Http {
    fn drop(&mut self) {
        drop(self.cleanup());
    }
}

fn private_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    sensitive(&name) || name == "sid" || name.contains("session") || name.contains("signature")
}

fn check_url(url: &Url) -> Result<()> {
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "invalid MCP endpoint"
    );
    Ok(())
}

fn drain(process: &Process) -> Result<()> {
    let mut buf = [0u8; 8192];
    for _ in 0..8 {
        match process.read(Stream::Stderr, &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
