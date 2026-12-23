use super::Native;
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::task::JoinHandle;
use variant1_runtime::execution::AdmissionLimits;
use variant1_runtime::kernel::KernelConfig;

fn seconds(settings: &Value, key: &str, default: Duration) -> Result<Duration> {
    let Some(value) = settings.get(key) else {
        return Ok(default);
    };
    let value = value
        .as_f64()
        .filter(|v| *v >= 0.0 && *v <= u32::MAX as f64)
        .with_context(|| format!("invalid kernel {key}"))?;
    Ok(Duration::try_from_secs_f64(value)?)
}

fn option<T>(settings: &Value, key: &str, default: T) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    match settings.get(key) {
        None => Ok(default),
        Some(value) => {
            serde_json::from_value(value.clone()).with_context(|| format!("invalid kernel {key}"))
        }
    }
}

fn worker_override(settings: &Value, packaged: bool) -> Result<Option<&str>> {
    let Some(command) = settings.get("worker_executable") else {
        return Ok(None);
    };
    let path = command
        .as_str()
        .context("invalid worker executable")?
        .trim();
    if path.is_empty() {
        return Ok(None);
    }
    ensure!(!packaged, "packaged mode requires the installed worker");
    Ok(Some(path))
}

impl Native {
    pub(crate) fn check_kernel_settings(surface: &Value) -> Result<bool> {
        Policy::defaults(surface)?;
        let settings = &surface["kernel"];
        let fanout = Fanout::read(settings)?;
        KernelConfig::check_settings(|config| {
            config.fanout = fanout.local.max(fanout.cloud);
            configure_limits(config, settings)
        })?;
        Ok(worker_override(settings, false)?.is_some())
    }

    pub(crate) fn check_session_controls(db: &Connection) -> Result<()> {
        Controls::stored(db, Controls::default()).map(|_| ())
    }

    pub(crate) fn check_installed_worker(profile: &Path) -> Result<()> {
        let settings = super::catalog::document::load(&profile.join("config"))?;
        worker_override(&settings["action_surface"]["kernel"], true)?;
        Ok(())
    }
}

fn configure(cfg: &mut KernelConfig, settings: &Value, packaged: bool) -> Result<()> {
    configure_limits(cfg, settings)?;
    if let Some(path) = worker_override(settings, packaged)? {
        let worker = Path::new(path);
        ensure!(
            worker.is_absolute() && worker.is_file(),
            "worker executable must be an existing absolute path"
        );
        cfg.command = vec![path.into()];
    }
    Ok(())
}

fn configure_limits(cfg: &mut KernelConfig, settings: &Value) -> Result<()> {
    ensure!(
        settings.is_object() || settings.is_null(),
        "invalid kernel settings"
    );
    cfg.boot_timeout = seconds(settings, "boot_timeout_s", cfg.boot_timeout)?;
    cfg.bridge_timeout = seconds(settings, "bridge_timeout_s", cfg.bridge_timeout)?;
    cfg.interrupt_grace = seconds(settings, "interrupt_grace_s", cfg.interrupt_grace)?;
    cfg.shutdown_grace = seconds(settings, "shutdown_grace_s", cfg.shutdown_grace)?;
    cfg.cell_timeout = seconds(settings, "cell_timeout_s", cfg.cell_timeout)?;
    cfg.idle_lifetime = seconds(settings, "idle_lifetime_s", cfg.idle_lifetime)?;
    cfg.absolute_lifetime = seconds(settings, "absolute_lifetime_s", cfg.absolute_lifetime)?;
    cfg.max_bridge_bytes = option(settings, "bridge_max_frame_bytes", cfg.max_bridge_bytes)?;
    cfg.max_live_kernels = option(settings, "max_live_kernels", cfg.max_live_kernels)?;
    cfg.max_boot_concurrency = option(settings, "max_boot_concurrency", cfg.max_boot_concurrency)?;
    cfg.worker_stream_chunk_bytes = option(
        settings,
        "worker_stream_chunk_bytes",
        cfg.worker_stream_chunk_bytes,
    )?;
    cfg.worker_stream_cell_bytes = option(
        settings,
        "worker_stream_cell_bytes",
        cfg.worker_stream_cell_bytes,
    )?;
    cfg.worker_rich_message_bytes = option(
        settings,
        "worker_rich_message_bytes",
        cfg.worker_rich_message_bytes,
    )?;
    if let Some(value) = settings.get("runtime_profile") {
        cfg.profile = match value {
            Value::Null => "core.v1".to_owned(),
            Value::String(name) if name.is_empty() => "core.v1".to_owned(),
            Value::String(name) => name.trim().to_ascii_lowercase(),
            _ => anyhow::bail!("invalid kernel runtime_profile"),
        };
        ensure!(
            matches!(cfg.profile.as_str(), "core.v1" | "data.v1"),
            "unknown kernel runtime profile"
        );
    }
    let limit = &mut cfg.job_limits;
    limit.max_processes = option(settings, "max_processes", limit.max_processes)?;
    limit.process_memory_bytes =
        option(settings, "process_memory_bytes", limit.process_memory_bytes)?;
    limit.job_memory_bytes = option(settings, "job_memory_bytes", limit.job_memory_bytes)?;
    limit.cpu_percent = option(settings, "cpu_percent", limit.cpu_percent)?;
    ensure!(limit.cpu_percent <= 100, "invalid kernel CPU percentage");
    let policy = &settings["checkpoint"];
    ensure!(
        policy.is_object() || policy.is_null(),
        "invalid checkpoint settings"
    );
    cfg.checkpoint_enabled = option(policy, "enabled", false)?;
    cfg.restore_on_boot = option(policy, "restore_on_boot", false)?;
    if let Some(reasons) = option::<Option<Vec<String>>>(policy, "reasons", None)? {
        cfg.checkpoint_reasons = Some(
            reasons
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
        );
    }
    Ok(())
}

#[derive(Clone, Copy, Deserialize, Default, PartialEq)]
#[serde(default)]
struct Controls {
    stop_new_kernels: bool,
    freeze_mutation: bool,
    #[serde(skip)]
    revision: i64,
    #[serde(skip)]
    updated_at: f64,
}

impl Controls {
    fn read(db: &Path, defaults: Self) -> Result<Self> {
        if !db.try_exists()? {
            return Ok(defaults);
        }
        ensure!(db.symlink_metadata()?.is_file(), "invalid control database");
        let db = Connection::open_with_flags(
            db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_secs(1))?;
        Self::stored(&db, defaults)
    }

    fn stored(db: &Connection, defaults: Self) -> Result<Self> {
        let found:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='session_control')",[],|r|r.get(0))?;
        if !found {
            return Ok(defaults);
        }
        let (data,revision,updated_at)=db.query_row("SELECT state_json,revision,updated_at FROM session_control WHERE singleton=1 AND length(state_json)<=65536",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,f64>(2)?))).optional()?.context("missing control record")?;
        let state: Value = serde_json::from_str(&data)?;
        ensure!(
            state.is_object() && revision > 0 && updated_at.is_finite(),
            "invalid control record"
        );
        Ok(Self {
            stop_new_kernels: option(&state, "stop_new_kernels", defaults.stop_new_kernels)?,
            freeze_mutation: option(&state, "freeze_mutation", defaults.freeze_mutation)?,
            revision,
            updated_at,
        })
    }
}

struct Fanout {
    local: usize,
    cloud: usize,
}

impl Fanout {
    fn read(settings: &Value) -> Result<Self> {
        let limit = |key: &str, default: usize| -> Result<usize> {
            let value = option(settings, key, default)?;
            ensure!((1..=64).contains(&value), "invalid kernel {key}");
            Ok(value.min(8))
        };
        Ok(Self {
            local: limit("local_fanout", 1)?,
            cloud: limit("cloud_fanout", 8)?,
        })
    }

    fn for_route(&self, route: &Value) -> usize {
        match route["mode"].as_str() {
            Some("local") => self.local,
            Some("cloud") => self.cloud,
            _ => 1,
        }
    }
}

#[cfg(test)]
#[test]
fn concurrency_follows_the_current_route_and_never_exceeds_the_broker() {
    let defaults = Fanout::read(&Value::Null).unwrap();
    let local = json!({"mode":"local"});
    let cloud = json!({"mode":"cloud"});
    assert_eq!(defaults.for_route(&local), 1);
    assert_eq!(defaults.for_route(&cloud), 8);
    let chosen = Fanout::read(&json!({"local_fanout":12,"cloud_fanout":2})).unwrap();
    assert_eq!(chosen.for_route(&local), 8);
    assert_eq!(chosen.for_route(&cloud), 2);
    assert_eq!(chosen.for_route(&json!({})), 1);
    for settings in [
        json!({"local_fanout":0}),
        json!({"cloud_fanout":65}),
        json!({"cloud_fanout":true}),
    ] {
        assert!(Fanout::read(&settings).is_err());
    }
}

pub(super) struct Policy {
    fanout: Fanout,
    pub(super) execution: AdmissionLimits,
    path: PathBuf,
    defaults: Controls,
    current: RwLock<Controls>,
    timer: Mutex<Option<JoinHandle<()>>>,
    reap: bool,
}

impl Policy {
    fn defaults(surface: &Value) -> Result<(AdmissionLimits, Controls)> {
        #[derive(Default, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Limits {
            total: Option<usize>,
            per_chat: Option<usize>,
        }
        let limits = option(surface, "execution_limits", Limits::default())?;
        let defaults = if surface.is_null() {
            Controls::default()
        } else {
            serde_json::from_value(surface.clone())?
        };
        Ok((
            AdmissionLimits {
                total: limits.total,
                per_chat: limits.per_chat,
            },
            defaults,
        ))
    }

    pub(super) fn load(cfg: &mut KernelConfig, surface: &Value, packaged: bool) -> Result<Self> {
        let (execution, defaults) = Self::defaults(surface)?;
        let path = cfg.root.join("astb.sqlite3");
        let controls = Controls::read(&path, defaults)?;
        configure(cfg, &surface["kernel"], packaged)?;
        let fanout = Fanout::read(&surface["kernel"])?;
        cfg.fanout = fanout.local.max(fanout.cloud);
        cfg.stop_new_kernels = controls.stop_new_kernels;
        Ok(Self {
            fanout,
            execution,
            path,
            defaults,
            current: RwLock::new(controls),
            timer: Mutex::new(None),
            reap: !cfg.idle_lifetime.is_zero() || !cfg.absolute_lifetime.is_zero(),
        })
    }

    pub(super) fn fanout(&self, route: &Value) -> usize {
        self.fanout.for_route(route)
    }

    pub(super) fn mutation_allowed(&self) -> bool {
        !self.current.read().unwrap().freeze_mutation
    }

    pub(super) fn snapshot(&self) -> Value {
        let c = *self.current.read().unwrap();
        json!({"schema":"variant1.astb.controls.v2","stop_new_kernels":c.stop_new_kernels,
          "freeze_mutation":c.freeze_mutation,"revision":c.revision,"updated_at":c.updated_at})
    }

    pub(super) async fn stop(&self) -> Result<()> {
        let task = self.timer.lock().unwrap().take();
        if let Some(task) = task {
            task.await?
        }
        Ok(())
    }
}

impl Native {
    fn refresh_policy(&self) -> Result<()> {
        let observed = Controls::read(&self.policy.path, self.policy.defaults);
        let prior = *self.policy.current.read().unwrap();
        let current = match observed {
            Ok(c) if c.revision >= prior.revision => c,
            _ => Controls {
                stop_new_kernels: true,
                freeze_mutation: true,
                ..prior
            },
        };
        if prior != current {
            self.kernels
                .set_new_kernel_allowed(!current.stop_new_kernels);
            if prior.freeze_mutation != current.freeze_mutation {
                self.tools.set_mutation_allowed(!current.freeze_mutation)?;
            }
            *self.policy.current.write().unwrap() = current;
        }
        Ok(())
    }

    pub(super) fn start_policy(self: &Arc<Self>) {
        let mut stopping = self.stopping.subscribe();
        let weak = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {_=stopping.changed()=>break, _=tokio::time::sleep(Duration::from_secs(1))=>{}}
                let Some(host) = weak.upgrade() else { break };
                let check = host.clone();
                if !matches!(
                    tokio::task::spawn_blocking(move || check.refresh_policy()).await,
                    Ok(Ok(()))
                ) {
                    host.kernels.set_new_kernel_allowed(false);
                    host.begin_shutdown();
                    host.cancel_owned(None);
                    break;
                }
                if host.policy.reap && host.kernels.reap_idle().await.is_err() {
                    eprintln!("[op] level=warn source=kernel event=idle_cleanup_failed");
                }
            }
        });
        *self.policy.timer.lock().unwrap() = Some(task);
    }
}

#[cfg(test)]
#[test]
fn legacy_profiles_are_canonical_before_resolving_the_worker_and_digest() -> Result<()> {
    let executable = std::env::current_exe()?;
    let mut cfg = KernelConfig::packaged(&executable, Path::new("fixture"), "owner")?;
    for installed in [true, false] {
        for (settings, expected) in [
            (json!({"runtime_profile":"\tData.V1  "}), "data.v1"),
            (json!({}), "data.v1"),
            (json!({"runtime_profile":"CORE.V1"}), "core.v1"),
            (json!({"runtime_profile":"data.v1"}), "data.v1"),
            (json!({"runtime_profile":""}), "core.v1"),
            (json!({"runtime_profile":null}), "core.v1"),
        ] {
            configure(&mut cfg, &settings, installed)?;
            assert_eq!(cfg.profile, expected);
        }
        for value in [
            json!(" "),
            json!("core"),
            json!("data.v2"),
            json!("../custom"),
            json!(false),
            json!(0),
            json!({}),
        ] {
            assert!(configure(&mut cfg, &json!({"runtime_profile":value}), installed).is_err());
        }
    }
    Ok(())
}
