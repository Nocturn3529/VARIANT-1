mod adapter;
mod bundle;
mod helpers;
mod native;
mod profile_owner;
mod routes;

use adapter::Adapter;
use anyhow::{bail, ensure, Context, Result};
use native::Native;
use serde_json::Value;
use std::env;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::process::Child;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use variant1_host::identity::{self, Owner};
use variant1_host::sessions::SessionReader;
use variant1_host::workspace::WorkReader;

const RUNTIME_HEADER: &str = "x-variant1-runtime";

struct Config {
    root: PathBuf,
    packaged: bool,
    packaged_trial: bool,
    port_file: PathBuf,
    port: u16,
    previous_record: Option<String>,
}

impl Config {
    fn parse(args: &[String]) -> Result<Self> {
        let mut port_file = None;
        let mut root = None;
        let mut port = None;
        let mut previous_record = None;
        let mut trial = None;
        for pair in args.chunks(2) {
            let [flag, value] = pair else {
                bail!("expected a value for each host argument")
            };
            ensure!(!value.is_empty(), "empty host argument");
            match flag.as_str() {
                "--port-file" if port_file.is_none() => {
                    let path = PathBuf::from(value);
                    ensure!(path.is_absolute(), "--port-file must be absolute");
                    port_file = Some(path);
                }
                "--port" if port.is_none() => port = Some(value.parse::<u16>()?),
                "--trial-profile" if trial.is_none() => trial = Some(PathBuf::from(value)),
                "--recover-record"
                    if previous_record.is_none() && identity::record_digest(value) =>
                {
                    previous_record = Some(value.clone());
                }
                "--app-root" if root.is_none() => {
                    let path = PathBuf::from(value);
                    ensure!(path.is_absolute(), "--app-root must be absolute");
                    root = Some(path);
                }
                _ => bail!("unsupported or repeated host option"),
            }
        }
        let packaged = match env::var_os("VARIANT1_RUST_PACKAGED") {
            None => false,
            Some(value) if value == "0" => false,
            Some(value) if value == "1" => true,
            _ => bail!("invalid packaged host selector"),
        };
        if packaged {
            ensure!(
                root.is_some() && env::var("VARIANT1_RUST_HOST_MODE").as_deref() == Ok("native"),
                "packaged host requires explicit native mode and --app-root"
            );
        }
        if let Some(path) = &trial {
            ensure!(
                packaged
                    && path.is_absolute()
                    && path.symlink_metadata().is_ok_and(|m| m.is_dir())
                    && env::var_os("VARIANT1_DATA_DIR").as_deref() == Some(path.as_os_str())
                    && port_file.as_ref() == Some(&path.join("backend.json")),
                "packaged trial requires the selected existing profile and its port file"
            );
        }
        let root = root.unwrap_or(env::current_dir()?).canonicalize()?;
        Ok(Self {
            root,
            packaged,
            packaged_trial: trial.is_some(),
            port_file: port_file.context("missing --port-file")?,
            port: port.unwrap_or(0),
            previous_record,
        })
    }
}

struct Host {
    runtime: Runtime,
    peer_bridge: Option<variant1_host::peers::bridge::PeerBridge>,
    token: String,
    instance: String,
    version: String,
    shutdown: watch::Sender<bool>,
    work: WorkReader,
}

#[derive(PartialEq)]
enum Mode {
    Adapter,
    Native,
    Trial,
}

enum Runtime {
    Attached {
        service: Adapter,
        sessions: Box<SessionReader>,
    },
    Native(Arc<Native>),
}

impl Host {
    fn begin_shutdown(&self) {
        self.shutdown.send_replace(true);
        if let Runtime::Native(native) = &self.runtime {
            native.begin_shutdown();
        }
    }
}

async fn service_exit(host: &Host, child: &mut Option<Child>) -> Result<()> {
    match (&host.runtime, child) {
        (Runtime::Attached { .. }, Some(process)) => {
            bail!("service unexpectedly exited ({})", process.wait().await?)
        }
        (Runtime::Native(native), None) => {
            native.wait_for_stop().await;
            ensure!(
                *host.shutdown.borrow(),
                "native service stopped unexpectedly"
            );
            Ok(())
        }
        _ => bail!("service ownership mismatch"),
    }
}

fn secret() -> Result<String> {
    let mut bytes = [0_u8; 24];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("no system randomness available"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

async fn termination(owner: Owner) -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = signal(SignalKind::terminate())?;
        let mut hangup = signal(SignalKind::hangup())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        tokio::select! {
            _ = terminate.recv() => {},
            _ = hangup.recv() => {},
            _ = interrupt.recv() => {},
            _ = wait_for_desktop(owner) => {},
        }
    }
    #[cfg(windows)]
    tokio::select! {
        result = tokio::signal::ctrl_c() => result?,
        _ = wait_for_desktop(owner) => {},
    }
    Ok(())
}

async fn wait_for_desktop(owner: Owner) {
    while !owner.desktop_gone() {
        sleep(Duration::from_millis(500)).await;
    }
}

fn run(config: Config) -> Result<ExitCode> {
    let owner = Owner::current()?;
    let version = serde_json::from_str::<Value>(include_str!("../../../package.json"))?["version"]
        .as_str()
        .context("missing app version")?
        .to_owned();
    let data = env::var_os("VARIANT1_DATA_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| config.root.clone());
    ensure!(
        !config.packaged || owner.ui_pid.is_some(),
        "packaged host requires a desktop owner"
    );
    let mode = match env::var("VARIANT1_RUST_HOST_MODE")
        .unwrap_or_default()
        .as_str()
    {
        "" | "adapter" => Mode::Adapter,
        "native" if config.packaged_trial => Mode::Trial,
        "native" => Mode::Native,
        "native-trial" => Mode::Trial,
        _ => bail!("unsupported VARIANT1_RUST_HOST_MODE"),
    };
    if mode == Mode::Trial {
        ensure!(
            config.port_file == data.join("backend.json"),
            "trial record must belong to the selected copy"
        );
        let checkout = (!config.packaged).then_some(config.root.as_path());
        variant1_workbench_files::profile::validate_trial(&data, checkout)
            .map_err(anyhow::Error::msg)?;
        profile_owner::trial_storage(&data)?;
    }
    if !config.packaged {
        let backend = config.root.join("backend");
        let script = |name: &str| {
            backend
                .join(name)
                .metadata()
                .is_ok_and(|info| info.is_file() && info.len() > 0)
        };
        match mode {
            Mode::Adapter => ensure!(
                script("server.py"),
                "provide the checkout with --app-root for the Python adapter"
            ),
            Mode::Native | Mode::Trial => ensure!(
                script("kernel_runtime/worker_main.py")
                    && script("kernel_runtime/mutation_worker.py"),
                "provide the checkout with --app-root including the Python worker scripts"
            ),
        }
        source_python(&config.root)?;
    }
    let worker = if config.packaged {
        Some(bundle::worker(
            &config.root,
            &data,
            &config.port_file,
            &version,
        )?)
    } else {
        None
    };
    let native = mode != Mode::Adapter;
    if native {
        ensure!(
            data.is_absolute() && data.canonicalize()? != config.root,
            "native mode requires its own absolute VARIANT1_DATA_DIR"
        );
    }
    if config.previous_record.is_some() {
        ensure!(
            owner.ui_pid.is_some()
                && data.is_absolute()
                && config.port_file == data.join("backend.json"),
            "record recovery requires a desktop-owned profile"
        );
    }
    let _ownership = profile_owner::acquire(&data, native)?;
    if native
        && variant1_host::check_native_databases(&data, &config.port_file, config.packaged).is_err()
    {
        eprintln!(
            "Check the native database locations. Use separate files inside the selected profile without links."
        );
        return Ok(ExitCode::from(78));
    }
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()?
        .block_on(serve(config, owner, version, data, worker, mode));
    match result {
        Ok(()) => Ok(ExitCode::SUCCESS),
        #[cfg(unix)]
        Err(error) if native && error.is::<native::ProfilePermissions>() => {
            eprintln!("{}", native::ProfilePermissions);
            Ok(ExitCode::from(77))
        }
        Err(error) => Err(error),
    }
}

async fn serve(
    config: Config,
    owner: Owner,
    version: String,
    data: PathBuf,
    worker: Option<PathBuf>,
    mode: Mode,
) -> Result<()> {
    let token = secret()?;
    let instance = env::var("VARIANT1_BACKEND_INSTANCE_ID")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let instance = if instance.is_empty() {
        secret()?
    } else {
        instance
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, config.port)).await?;
    let port = listener.local_addr()?.port();
    let record = owner.publish_checked(
        &config.port_file,
        port,
        &token,
        &version,
        &instance,
        config.previous_record.as_deref(),
    )?;
    let signal = termination(owner);
    tokio::pin!(signal);
    let startup = async {
        if mode != Mode::Adapter {
            let host = Native::open(
                &config.root,
                &data,
                &instance,
                &version,
                worker,
                mode == Mode::Trial,
            )
            .await?;
            Ok::<_, anyhow::Error>((Runtime::Native(host), None))
        } else {
            let (service, child) =
                Adapter::start(&config.root, port, &token, &instance, &version).await?;
            Ok((
                Runtime::Attached {
                    service,
                    sessions: Box::new(SessionReader::from_profile(&data)),
                },
                Some(child),
            ))
        }
    };
    let (runtime, mut child) = tokio::select! {
        biased;
        result = &mut signal => return result,
        result = timeout(Duration::from_secs(42), startup) => result.context("service readiness timed out")??,
    };
    let (shutdown, mut requested) = watch::channel(false);
    let peer_bridge = if let Runtime::Native(native) = &runtime {
        match native.peer_bridge(&data, port, config.packaged).await {
            Ok(bridge) => bridge,
            Err(error) => {
                let _ = native.stop().await;
                return Err(error);
            }
        }
    } else {
        None
    };
    let host = Arc::new(Host {
        runtime,
        peer_bridge,
        token,
        instance,
        version,
        shutdown,
        work: WorkReader::from_profile(data),
    });
    let app = routes::router(host.clone());
    let mut stop = host.shutdown.subscribe();
    let serve = axum::serve(listener, app).with_graceful_shutdown(async move {
        let _ = stop.wait_for(|value| *value).await;
    });
    let mut listening = tokio::spawn(async move { serve.await });
    eprintln!("[variant1-backend] listening on 127.0.0.1:{port}");
    let outcome = tokio::select! {
        result = &mut signal => result,
        _ = requested.wait_for(|value| *value) => Ok(()),
        result = service_exit(&host, &mut child) => result,
        result = &mut listening => match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(err.into()),
            Err(err) => Err(err.into()),
        },
    };
    host.begin_shutdown();
    if host.peer_bridge.is_some() {
        let state = host.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(bridge) = &state.peer_bridge {
                bridge.close();
            }
        })
        .await;
    }
    if !listening.is_finished()
        && timeout(Duration::from_millis(700), &mut listening)
            .await
            .is_err()
    {
        listening.abort();
    }
    match (&host.runtime, child.as_mut()) {
        (Runtime::Attached { service, .. }, Some(child)) => {
            if child.try_wait()?.is_none() {
                service.stop(child, &host.token).await?;
            }
        }
        (Runtime::Native(native), _) => native.stop().await?,
        _ => {}
    }
    drop(record);
    outcome
}

fn source_python(root: &Path) -> Result<PathBuf> {
    let path = root.join(if cfg!(windows) {
        "backend/.venv/Scripts/python.exe"
    } else {
        "backend/.venv/bin/python"
    });
    let usable = path.metadata().is_ok_and(|info| {
        #[cfg(unix)]
        if !variant1_workbench_files::bundle_executable(&path, &info) {
            return false;
        }
        info.is_file() && info.len() > 0
    });
    ensure!(
        usable,
        "Missing or unusable Python interpreter in backend/.venv. See docs/SETUP.md"
    );
    Ok(path)
}

fn main() -> Result<ExitCode> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let Some(code) = helpers::helper(&args) {
        std::process::exit(code);
    }
    let args: Vec<String> = args
        .into_iter()
        .map(|arg| {
            arg.into_string()
                .map_err(|_| anyhow::anyhow!("expected UTF-8 host arguments"))
        })
        .collect::<Result<_>>()?;
    if args.first().is_some_and(|arg| arg == "--peer-bridge") {
        variant1_host::peers::bridge::run_stdio(&args[1..])?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(code) = identity::helper(&args) {
        std::process::exit(code);
    }
    run(Config::parse(&args)?)
}
