mod bundle;
mod helpers;
mod native;
mod profile_owner;
mod routes;
#[cfg(test)]
mod startup_tests;

use anyhow::{bail, ensure, Context, Result};
use native::Native;
use serde_json::Value;
use std::env;
use std::ffi::OsString;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use variant1_host::identity::{self, Owner};

struct Config {
    root: PathBuf,
    packaged: bool,
    trial: bool,
    data: PathBuf,
    port_file: PathBuf,
    port: u16,
    previous_record: Option<String>,
}

impl Config {
    fn parse(args: &[String], variable: impl Fn(&str) -> Option<OsString>) -> Result<Self> {
        let mut port_file = None;
        let mut root = None;
        let mut port = None;
        let mut previous_record = None;
        let mut trial = None;
        for pair in args.chunks(2) {
            if pair[0] == "--host-adapter" {
                bail!("the Python service adapter has been retired");
            }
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
        let packaged = match variable("VARIANT1_RUST_PACKAGED") {
            None => false,
            Some(value) if value == "0" => false,
            Some(value) if value == "1" => true,
            _ => bail!("invalid packaged host selector"),
        };
        let mode = variable("VARIANT1_RUST_HOST_MODE");
        if packaged {
            ensure!(
                root.is_some() && mode.as_deref() == Some(std::ffi::OsStr::new("native")),
                "packaged host requires explicit native mode and --app-root"
            );
        }
        let source_trial = match mode.as_deref() {
            None => false,
            Some(value) if value == "native" => false,
            Some(value) if value == "native-trial" => true,
            Some(value) if value == "adapter" || value == "python" => {
                bail!("the Python service adapter has been retired. Unset VARIANT1_RUST_HOST_MODE or use native or native-trial")
            }
            _ => bail!("unsupported VARIANT1_RUST_HOST_MODE. Use native or native-trial"),
        };
        let data = variable("VARIANT1_DATA_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .context("native mode requires its own absolute VARIANT1_DATA_DIR")?;
        if let Some(path) = &trial {
            ensure!(
                packaged
                    && path.is_absolute()
                    && path.symlink_metadata().is_ok_and(|m| m.is_dir())
                    && data.as_os_str() == path.as_os_str()
                    && port_file.as_ref() == Some(&path.join("backend.json")),
                "packaged trial requires the selected existing profile and its port file"
            );
        }
        let root = root.unwrap_or(env::current_dir()?).canonicalize()?;
        Ok(Self {
            root,
            packaged,
            trial: source_trial || trial.is_some(),
            data,
            port_file: port_file.context("missing --port-file")?,
            port: port.unwrap_or(0),
            previous_record,
        })
    }
}

struct Host {
    native: Arc<Native>,
    peer_bridge: Option<variant1_host::peers::bridge::PeerBridge>,
    token: String,
    instance: String,
    version: String,
    shutdown: watch::Sender<bool>,
}

impl Host {
    fn begin_shutdown(&self) {
        self.shutdown.send_replace(true);
        self.native.begin_shutdown();
    }

    async fn service_exit(&self) -> Result<()> {
        self.native.wait_for_stop().await;
        ensure!(
            *self.shutdown.borrow(),
            "native service stopped unexpectedly"
        );
        Ok(())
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
    let data = &config.data;
    ensure!(
        !config.packaged || owner.ui_pid.is_some(),
        "packaged host requires a desktop owner"
    );
    if config.trial {
        ensure!(
            config.port_file == data.join("backend.json"),
            "trial record must belong to the selected copy"
        );
        let checkout = (!config.packaged).then_some(config.root.as_path());
        variant1_workbench_files::profile::validate_trial(data, checkout)
            .map_err(anyhow::Error::msg)?;
        profile_owner::trial_storage(data)?;
    }
    if !config.packaged {
        check_source_worker(&config.root)?;
    }
    let worker = if config.packaged {
        Some(bundle::worker(
            &config.root,
            data,
            &config.port_file,
            &version,
        )?)
    } else {
        None
    };
    ensure!(
        data.canonicalize()? != config.root,
        "native mode requires its own absolute VARIANT1_DATA_DIR"
    );
    if config.previous_record.is_some() {
        ensure!(
            owner.ui_pid.is_some() && config.port_file == data.join("backend.json"),
            "record recovery requires a desktop-owned profile"
        );
    }
    let _ownership = profile_owner::acquire(data)?;
    if variant1_host::check_native_databases(data, &config.port_file, config.packaged).is_err() {
        eprintln!(
            "Check the native database locations. Use separate files inside the selected profile without links."
        );
        return Ok(ExitCode::from(78));
    }
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()?
        .block_on(serve(config, owner, version, worker));
    match result {
        Ok(()) => Ok(ExitCode::SUCCESS),
        #[cfg(unix)]
        Err(error) if error.is::<native::ProfilePermissions>() => {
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
    worker: Option<PathBuf>,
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
    let startup = Native::open(
        &config.root,
        &config.data,
        &instance,
        &version,
        worker,
        config.trial,
    );
    let native = tokio::select! {
        biased;
        result = &mut signal => return result,
        result = timeout(Duration::from_secs(42), startup) => result.context("service readiness timed out")??,
    };
    let (shutdown, mut requested) = watch::channel(false);
    let peer_bridge = match native
        .peer_bridge(&config.data, port, config.packaged)
        .await
    {
        Ok(bridge) => bridge,
        Err(error) => {
            let _ = native.stop().await;
            return Err(error);
        }
    };
    let host = Arc::new(Host {
        native,
        peer_bridge,
        token,
        instance,
        version,
        shutdown,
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
        result = host.service_exit() => result,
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
    host.native.stop().await?;
    drop(record);
    outcome
}

fn check_source_worker(root: &Path) -> Result<()> {
    let kernel = root.join("worker/kernel_runtime");
    for script in ["worker_main.py", "mutation_worker.py"] {
        ensure!(
            kernel
                .join(script)
                .metadata()
                .is_ok_and(|info| info.is_file() && info.len() > 0),
            "provide the checkout with --app-root including the Python worker scripts"
        );
    }
    let path = root.join(if cfg!(windows) {
        "worker/.venv/Scripts/python.exe"
    } else {
        "worker/.venv/bin/python"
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
        "Missing or unusable Python interpreter in worker/.venv. See docs/SETUP.md"
    );
    Ok(())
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
    run(Config::parse(&args, |name| env::var_os(name))?)
}
