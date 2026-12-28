use super::{assets::WhisperFiles, engines::child_env, fallback, field, Assets};
use anyhow::{anyhow, bail, ensure, Result};
use serde_json::Value;
use std::net::{IpAddr, TcpListener};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use variant1_execution_hosts::{Process, SpawnSpec, Stream, Transport};

#[derive(Clone)]
enum Phase {
    Starting,
    Ready(String, Option<Weak<Process>>),
    Failed(String),
    Closed,
}

impl Phase {
    fn live(&self) -> bool {
        match self {
            Self::Ready(_, Some(proc)) => proc
                .upgrade()
                .is_some_and(|proc| matches!(proc.try_wait(), Ok(None))),
            Self::Ready(_, None) => true,
            _ => false,
        }
    }
}

struct Generation {
    model: std::path::PathBuf,
    phase: watch::Receiver<Phase>,
    stop: watch::Sender<bool>,
    owner: JoinHandle<Result<()>>,
}

#[derive(Default)]
struct Server {
    generation: Option<Generation>,
    stopped: bool,
}

pub(super) struct Whisper {
    assets: Assets,
    config: Value,
    server: Mutex<Server>,
}

impl Whisper {
    pub fn new(assets: Assets, config: Value) -> Self {
        Self {
            assets,
            config,
            server: Mutex::default(),
        }
    }

    pub fn files(&self, cfg: &Value) -> WhisperFiles {
        let mut files = self.assets.whisper(&self.config);
        let selected = field(&cfg["stt"]["local"], "model_file");
        if !selected.is_empty() {
            // Explicit selection is confined to the managed folder. A
            // missing/renamed model must never fall back to another file.
            let candidate = files.drop_dir.join(selected);
            files.model = if selected.ends_with(".bin")
                && !selected.starts_with('.')
                && selected.len() <= 255
                && selected
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))
                && self.config["autostart"] != false
                && candidate
                    .symlink_metadata()
                    .is_ok_and(|meta| meta.is_file())
                && candidate.canonicalize().ok().is_some_and(|p| {
                    self.assets
                        .root
                        .canonicalize()
                        .is_ok_and(|root| p == root.join("models/speech/whisper").join(selected))
                }) {
                candidate
            } else {
                std::path::PathBuf::new()
            };
        }
        files
    }

    pub fn language(&self) -> &str {
        fallback(field(&self.config, "language"), "auto")
    }

    pub fn ready(&self, files: &WhisperFiles) -> bool {
        self.server.lock().is_ok_and(|state| {
            state
                .generation
                .as_ref()
                .is_some_and(|g| g.model == files.model && g.phase.borrow().live())
        })
    }

    pub async fn stop(&self) -> Result<()> {
        let generation = {
            let mut server = self
                .server
                .lock()
                .map_err(|_| anyhow!("Whisper startup unavailable."))?;
            server.stopped = true;
            server.generation.take()
        };
        if let Some(generation) = generation {
            generation.stop.send_replace(true);
            generation.owner.await??;
        }
        Ok(())
    }

    fn start(&self, previous: Option<Generation>, files: WhisperFiles) -> Generation {
        let (tx, phase) = watch::channel(Phase::Starting);
        let (stop, shutdown) = watch::channel(false);
        let model = files.model.clone();
        let config = self.config.clone();
        let owner = tokio::task::spawn(async move {
            if let Some(previous) = previous {
                previous.stop.send_replace(true);
                previous.owner.await??;
            }
            tokio::task::spawn_blocking(move || {
                let result = serve(files, config, &shutdown, &tx);
                tx.send_replace(match &result {
                    Ok(()) => Phase::Closed,
                    Err(err) => Phase::Failed(err.to_string()),
                });
                if *shutdown.borrow() {
                    result
                } else {
                    Ok(())
                }
            })
            .await?
        });
        Generation {
            phase,
            stop,
            owner,
            model,
        }
    }

    pub async fn ensure(&self, cfg: &Value) -> Result<String> {
        let files = self.files(cfg);
        ensure!(
            !files.model.as_os_str().is_empty(),
            "Selected Whisper model is unavailable."
        );
        let mut phase = {
            let mut server = self
                .server
                .lock()
                .map_err(|_| anyhow!("Whisper startup unavailable."))?;
            ensure!(!server.stopped, "Whisper shut down.");
            let replace = server.generation.as_ref().is_none_or(|generation| {
                let phase = generation.phase.borrow();
                generation.model != files.model
                    || generation.owner.is_finished()
                    || !(matches!(*phase, Phase::Starting) || phase.live())
            });
            if replace {
                let previous = server.generation.take();
                server.generation = Some(self.start(previous, files));
            }
            server.generation.as_ref().unwrap().phase.clone()
        };
        loop {
            let current = phase.borrow_and_update().clone();
            match current {
                Phase::Starting => phase
                    .changed()
                    .await
                    .map_err(|_| anyhow!("Whisper startup failed."))?,
                Phase::Ready(ref base, _) if current.live() => return Ok(base.clone()),
                Phase::Failed(message) => bail!(message),
                _ => bail!("whisper-server not ready"),
            }
        }
    }
}

fn command(files: &WhisperFiles, config: &Value, host: &str, port: u16) -> Result<SpawnSpec> {
    let mut argv = vec![
        files.binary.to_string_lossy().into_owned(),
        "-m".into(),
        files.model.to_string_lossy().into_owned(),
        "--host".into(),
        host.into(),
        "--port".into(),
        port.to_string(),
    ];
    if let Some(threads) = config["threads"].as_u64().filter(|n| *n > 0) {
        argv.extend(["-t".into(), threads.to_string()]);
    }
    if let Some(args) = config["extra_args"].as_array() {
        for value in args {
            let arg = value
                .as_str()
                .ok_or_else(|| anyhow!("Invalid whisper-server argument."))?;
            ensure!(
                !matches!(
                    arg.split('=').next(),
                    Some("--host" | "--port" | "-m" | "--model")
                ),
                "Invalid whisper-server listener or model override."
            );
            argv.push(arg.into());
        }
    }
    Ok(SpawnSpec {
        argv,
        cwd: files.binary.parent().unwrap().display().to_string(),
        env: child_env(),
        shell: false,
        transport: Transport::Pipe,
        cols: 0,
        rows: 0,
    })
}

fn serve(
    files: WhisperFiles,
    config: Value,
    stop: &watch::Receiver<bool>,
    phase: &watch::Sender<Phase>,
) -> Result<()> {
    let stopped = || *stop.borrow() || stop.has_changed().is_err();
    if stopped() {
        return Ok(());
    }
    ensure!(
        files.available(),
        "whisper not installed (need binary {} + model {})",
        files.binary.display(),
        files.model.display()
    );
    let host = match field(&config, "host") {
        "" | "localhost" => "127.0.0.1",
        other => other.trim_matches(['[', ']']),
    };
    let ip = host
        .parse::<IpAddr>()
        .map_err(|_| anyhow!("Invalid Whisper host."))?;
    ensure!(ip.is_loopback(), "Local Whisper requires a loopback host.");
    let managed = config["autostart"].as_bool().unwrap_or(true);
    let wanted = u16::try_from(config["port"].as_u64().unwrap_or(8081))?;
    let port = if managed {
        TcpListener::bind((ip, wanted))
            .or_else(|_| TcpListener::bind((ip, 0)))?
            .local_addr()?
            .port()
    } else {
        wanted
    };
    let address = std::net::SocketAddr::new(ip, port);
    let base = format!("http://{address}");
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()?;
    let process = if managed {
        let proc = Process::spawn(command(&files, &config, host, port)?)
            .map_err(|_| anyhow!("could not launch whisper-server"))?;
        proc.close_input()?;
        Some(Arc::new(proc))
    } else {
        None
    };
    let deadline = Instant::now() + Duration::from_secs(if managed { 120 } else { 10 });
    let mut next = Instant::now();
    let mut ready = false;
    let mut buf = [0u8; 16384];
    while !stopped() {
        if let Some(proc) = &process {
            if let Some(code) = proc.try_wait()? {
                ensure!(ready || stopped(), "whisper-server exited (code {code})");
                break;
            }
            for stream in [Stream::Stdout, Stream::Stderr] {
                for _ in 0..8 {
                    match proc.read(stream, &mut buf) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(err)
                            if matches!(
                                err.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::BrokenPipe
                            ) =>
                        {
                            break
                        }
                        Err(err) => return Err(err.into()),
                    }
                }
            }
        }
        if !ready && Instant::now() >= next {
            ensure!(
                Instant::now() < deadline,
                "whisper-server did not become healthy in time"
            );
            if client
                .get(&base)
                .send()
                .is_ok_and(|r| matches!(r.status().as_u16(), 200 | 404))
                && !stopped()
            {
                phase.send_replace(Phase::Ready(
                    base.clone(),
                    process.as_ref().map(Arc::downgrade),
                ));
                ready = true;
            }
            next = Instant::now() + Duration::from_millis(400);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if let Some(proc) = process {
        proc.terminate(true)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn explicit_model_never_silently_falls_back_to_discovery() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let folder = root.join("models/speech/whisper");
        std::fs::create_dir_all(&folder)?;
        for name in ["a.bin", "b.bin"] {
            std::fs::write(folder.join(name), b"synthetic")?;
        }
        let whisper = Whisper::new(
            Assets {
                app: root.into(),
                root: root.into(),
            },
            json!({}),
        );
        let chosen = |model: &str| {
            whisper
                .files(&json!({"stt":{"local":{"model_file":model}}}))
                .model
        };
        assert_eq!(chosen(""), folder.join("a.bin").canonicalize()?);
        assert_eq!(chosen("b.bin"), folder.join("b.bin"));
        for name in ["missing.bin", "../a.bin", "a.bin/../b.bin"] {
            assert!(chosen(name).as_os_str().is_empty());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(folder.join("b.bin"), folder.join("link.bin"))?;
            assert!(chosen("link.bin").as_os_str().is_empty());
        }
        Ok(())
    }
}
