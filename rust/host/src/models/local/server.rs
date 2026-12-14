use super::super::attachment::SingleConnection;
use super::{
    library::{key, Selection, Stamp},
    options::Options,
};
use anyhow::{ensure, Context, Result};
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::io::ErrorKind;
use std::net::TcpListener;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};
use std::time::{Duration, Instant};
use tokio::{
    sync::OwnedMutexGuard,
    task::{spawn_blocking, JoinHandle},
    time::{sleep, timeout},
};
use variant1_execution_hosts::{
    bounded::{run_bounded, Limits},
    Process, SpawnSpec, Stream, Transport,
};

const DEFAULT_WAIT: Duration = Duration::from_secs(180);

fn spec(options: &Options, argv: Vec<String>) -> Result<SpawnSpec> {
    let cwd = options
        .binary
        .parent()
        .and_then(|p| p.to_str())
        .context("invalid local runtime directory")?;
    let mut env = BTreeMap::new();
    #[cfg(unix)]
    env.insert(
        "PATH".to_owned(),
        "/usr/bin:/bin:/usr/sbin:/sbin".to_owned(),
    );
    #[cfg(windows)]
    for name in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Ok(value) = std::env::var(name) {
            env.insert(name.into(), value);
        }
    }
    Ok(SpawnSpec {
        argv,
        cwd: cwd.into(),
        env,
        shell: false,
        transport: Transport::Pipe,
        cols: 0,
        rows: 0,
    })
}

struct Probe(Arc<AtomicBool>);

impl Drop for Probe {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release)
    }
}

async fn flags(options: &Options, guard: OwnedMutexGuard<()>) -> Result<HashSet<String>> {
    let probe = Probe(Arc::default());
    let cancel = probe.0.clone();
    let command = spec(
        options,
        vec![
            options
                .binary
                .to_str()
                .context("invalid llama binary")?
                .into(),
            "--help".into(),
        ],
    )?;
    let result = spawn_blocking(move || {
        let _probe = guard;
        run_bounded(
            command,
            &[],
            &Limits {
                timeout: Duration::from_secs(10),
                max_stdout_bytes: 1024 * 1024,
                max_stderr_bytes: 1024 * 1024,
                terminate_on_overflow: true,
            },
            || cancel.load(Ordering::Acquire),
        )
    })
    .await??;
    ensure!(
        !result.timed_out && !result.cancelled && !result.output_limit_exceeded(),
        "llama-server help unavailable"
    );
    let mut flags = HashSet::new();
    for bytes in [result.stdout, result.stderr] {
        let text = String::from_utf8_lossy(&bytes);
        flags.extend(
            text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .filter(|s| s.starts_with('-') && s.len() > 1)
                .map(str::to_owned),
        );
    }
    Ok(flags)
}

struct Owner {
    child: Arc<Process>,
    exited: Arc<OnceLock<Instant>>,
    drain: JoinHandle<()>,
    alias: String,
}

impl Owner {
    fn spawn(options: &Options, args: Vec<String>, alias: String) -> Result<Self> {
        let child = Arc::new(Process::spawn(spec(options, args)?)?);
        child.close_input()?;
        let exited = Arc::new(OnceLock::new());
        let observed = exited.clone();
        let owner = Arc::downgrade(&child);
        let drain = tokio::spawn(async move {
            let mut buf = vec![0; 32 * 1024];
            loop {
                let active = {
                    let Some(child) = owner.upgrade() else { return };
                    let state = child.try_wait();
                    if !matches!(state, Ok(None)) {
                        if matches!(state, Ok(Some(_))) {
                            observed.get_or_init(Instant::now);
                        }
                        let _ = spawn_blocking(move || child.terminate(true)).await;
                        return;
                    }
                    let mut active = false;
                    for stream in [Stream::Stdout, Stream::Stderr] {
                        for _ in 0..16 {
                            match child.read(stream, &mut buf) {
                                Ok(0) => break,
                                Ok(_) => active = true,
                                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                                Err(_) => break,
                            }
                        }
                    }
                    active
                };
                if active {
                    tokio::task::yield_now().await;
                } else {
                    sleep(Duration::from_millis(20)).await;
                }
            }
        });
        Ok(Self {
            child,
            exited,
            drain,
            alias,
        })
    }

    async fn stop(&self) -> Result<()> {
        let process = self.child.clone();
        spawn_blocking(move || {
            let _ = process.terminate(false);
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(500) && process.try_wait()?.is_none() {
                std::thread::sleep(Duration::from_millis(15));
            }
            process.terminate(true)?;
            let end = Instant::now() + Duration::from_secs(3);
            while process.active_process_count()? != 0 || process.try_wait()?.is_none() {
                ensure!(Instant::now() < end, "local runtime did not exit");
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        })
        .await?
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.drain.abort()
    }
}

async fn get(client: &Client, base: &str, path: &str) -> Result<Value> {
    let mut res = client
        .get(format!("{base}{path}"))
        .timeout(Duration::from_secs(2))
        .send()
        .await?;
    ensure!(res.status() == 200, "local runtime unavailable");
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await? {
        ensure!(
            body.len() + chunk.len() <= 2 * 1024 * 1024,
            "oversized local metadata"
        );
        body.extend_from_slice(&chunk);
    }
    super::super::parse_json(std::str::from_utf8(&body)?).context("invalid local response")
}

fn loaded_context(props: &Value) -> Option<i64> {
    [
        &props["default_generation_settings"],
        &props["generation_settings"],
        &props["slot"],
        &props["slots"][0],
        props,
    ]
    .into_iter()
    .find_map(|entry| {
        ["n_ctx", "ctx_size", "context_size"]
            .iter()
            .find_map(|name| {
                entry[*name]
                    .as_i64()
                    .or_else(|| entry[*name].as_str()?.parse().ok())
                    .filter(|v| *v >= 2048)
            })
    })
}

pub(super) struct Server {
    owner: Option<Owner>,
    pub(super) borrowed: Option<SingleConnection>,
    pub base: String,
    pub status: Value,
    pub(super) client: Client,
    pub(super) stamps: Vec<Stamp>,
    pub(super) started_at: f64,
}

impl Server {
    pub(super) fn instance_id(&self) -> Option<String> {
        use sha2::{Digest, Sha256};
        Some(format!(
            "{:x}",
            Sha256::digest(self.owner.as_ref()?.alias.as_bytes())
        ))
    }

    pub(super) fn exited_at(&self) -> Option<Instant> {
        let owner = self.owner.as_ref()?;
        if let Some(at) = owner.exited.get() {
            return Some(*at);
        }
        owner.child.try_wait().ok()??;
        Some(*owner.exited.get_or_init(Instant::now))
    }

    pub fn alive(&self) -> bool {
        self.borrowed.as_ref().is_none_or(SingleConnection::live)
            && self
                .owner
                .as_ref()
                .is_none_or(|p| matches!(p.child.try_wait(), Ok(None)))
    }

    async fn identify(&self, selected: &Selection, props: Option<&Value>) -> Result<()> {
        ensure!(
            self.alive() && selected.stamps()? == self.stamps,
            "local selection changed"
        );
        match &self.owner {
            Some(owner) => {
                let models = get(&self.client, &self.base, "/v1/models").await?;
                ensure!(
                    models["data"]
                        .as_array()
                        .is_some_and(|rows| rows.iter().any(|row| row["id"] == owner.alias)),
                    "llama-server identity unavailable"
                );
            }
            None => {
                let current;
                let props = if let Some(props) = props {
                    props
                } else {
                    current = get(&self.client, &self.base, "/props").await?;
                    &current
                };
                ensure!(
                    props["model_path"]
                        .as_str()
                        .is_some_and(|path| key(path) == key(&selected.path)),
                    "the external local server uses a different model"
                );
            }
        }
        ensure!(self.alive(), "local runtime exited");
        Ok(())
    }

    pub async fn verify(&self, selected: &Selection) -> Result<()> {
        self.identify(selected, None).await
    }

    pub async fn start(
        options: &Options,
        selection: &Selection,
        probe: OwnedMutexGuard<()>,
    ) -> Result<Self> {
        let stamps = selection.stamps()?;
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(2))
            .build()?;
        let mut address = options.address;
        let (owner, status) = if options.managed {
            let stamp = options.executable()?;
            let supported = flags(options, probe).await?;
            ensure!(
                options.executable()? == stamp && selection.stamps()? == stamps,
                "local runtime changed before launch"
            );
            let listener =
                TcpListener::bind(address).or_else(|_| TcpListener::bind((address.ip(), 0)))?;
            address = listener.local_addr()?;
            let mut nonce = [0u8; 16];
            getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("randomness unavailable"))?;
            let alias = format!("variant1-{:032x}", u128::from_be_bytes(nonce));
            let (args, mut status) = options.launch(selection, address, &alias, &supported)?;
            drop(listener);
            let process = Owner::spawn(options, args, alias)?;
            status["pid"] = process.child.pid().into();
            (Some(process), status)
        } else {
            (None, options.status())
        };
        let mut server = Self {
            owner,
            borrowed: None,
            started_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs_f64(),
            base: format!("http://{address}"),
            client,
            status,
            stamps,
        };
        let wait = if options.managed {
            DEFAULT_WAIT
        } else {
            Duration::from_secs(15)
        };
        timeout(wait, async {
            loop {
                ensure!(server.alive(), "local runtime exited before readiness");
                if get(&server.client, &server.base, "/health")
                    .await
                    .is_ok_and(|body| body["status"] == "ok")
                {
                    break;
                }
                sleep(Duration::from_millis(100)).await;
            }
            let props = if options.managed {
                get(&server.client, &server.base, "/props").await.ok()
            } else {
                let pin = SingleConnection::new();
                server.client = pin.client()?;
                let props = get(&server.client, &server.base, "/props").await?;
                server.borrowed = Some(pin);
                Some(props)
            };
            server.identify(selection, props.as_ref()).await?;
            if let Some(data) = &props {
                let template = data.to_string().to_lowercase();
                server.status["supports_reasoning"] = json!([
                    "reasoning",
                    "thinking",
                    "<think",
                    "enable_thinking",
                    "channel"
                ]
                .iter()
                .any(|marker| template.contains(marker)));
            }
            if options.context == 0 {
                let context = props.as_ref().and_then(loaded_context);
                server.status["effective_context"] = context.unwrap_or(options.floor).into();
                server.status["effective_context_source"] = if context.is_some() {
                    "llama_props_loaded_slot"
                } else {
                    "conservative_fit_floor"
                }
                .into();
            }
            server.status["ready"] = true.into();
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("local runtime readiness timed out")??;
        Ok(server)
    }

    pub async fn stop(&self) -> Result<()> {
        if let Some(pin) = &self.borrowed {
            pin.revoke();
        }
        if let Some(owner) = &self.owner {
            owner.stop().await?;
        }
        Ok(())
    }
}
