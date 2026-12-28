#![forbid(unsafe_code)]

mod driver;
mod install;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::verify_driver_signature;
mod operations;
mod projection;
#[cfg(any(target_os = "macos", all(test, unix)))]
mod protocol;

use anyhow::{anyhow, Result};
use install::{Config, Installation};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
    thread::JoinHandle,
};
#[cfg(any(target_os = "macos", test))]
use {anyhow::ensure, std::thread};

pub const DRIVER_VERSION: &str =
    include_str!("../../../scripts/driver/cua-driver.version").trim_ascii();

#[derive(Copy, Clone, Default, PartialEq, Debug)]
struct Grants {
    accessibility: Option<bool>,
    recording: Option<bool>,
}

#[cfg(any(target_os = "macos", test))]
impl Grants {
    fn complete(self) -> bool {
        self.accessibility == Some(true) && self.recording == Some(true)
    }
}

#[derive(Default)]
struct State {
    probed: Option<Installation>,
    grants: Grants,
    waiting: bool,
    error: Option<&'static str>,
}

#[derive(Default)]
struct Shared {
    closed: AtomicBool,
    state: Mutex<State>,
}
impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
    fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

pub struct DesktopControl {
    config: Config,
    shared: Arc<Shared>,
    worker: Mutex<Option<JoinHandle<()>>>,
    access: Mutex<operations::Access>,
    birth: Option<operations::Birth>,
}

impl DesktopControl {
    pub fn new(app_root: &Path, data_root: &Path, packaged: bool) -> Self {
        Self::from_config(Config::new(app_root, data_root, packaged))
    }
    fn from_config(config: Config) -> Self {
        Self {
            config,
            shared: Arc::default(),
            worker: Mutex::new(None),
            access: Mutex::default(),
            birth: None,
        }
    }
    pub fn status(&self) -> Value {
        let installation = if self.shared.closed() {
            Err("Desktop control has stopped.")
        } else {
            self.config.resolve()
        };
        let cached = self.shared.state();
        let empty = State::default();
        let state = if cached.probed.as_ref() == installation.as_ref().ok() {
            &*cached
        } else {
            &empty
        };
        let driver = match &installation {
            Ok(info) => {
                let mut driver =
                    json!({"available":true, "version":info.version, "state":"stopped"});
                if state.waiting {
                    driver["state"] = "waiting_permissions".into();
                } else if let Some(reason) = state.error {
                    driver["state"] = "error".into();
                    driver["error"] = reason.into();
                }
                driver
            }
            Err(reason) => {
                json!({"available":false,"state":"unavailable","version":"","error":reason})
            }
        };
        let platform = self.config.platform;
        let mut status = json!({"platform":platform,"driver":driver,
            "can_request_permissions":platform=="darwin" && installation.is_ok()});
        if platform == "darwin" {
            let grants = if installation.is_ok() {
                state.grants
            } else {
                Grants::default()
            };
            status["permissions"] =
                json!({"accessibility":grants.accessibility,"screen_recording":grants.recording});
        } else if platform == "linux" {
            self.config.linux_details(&mut status, installation.is_ok());
        }
        status
    }

    pub fn request_permissions(&self) -> Result<bool> {
        #[cfg(target_os = "macos")]
        {
            self.start(mac::request)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(anyhow!(
                "This platform does not use the macOS permission prompt."
            ))
        }
    }

    #[cfg(any(target_os = "macos", test))]
    fn start(
        &self,
        check: impl FnOnce(&Config, &Installation, &Shared) -> Result<()> + Send + 'static,
    ) -> Result<bool> {
        let mut worker = self
            .worker
            .lock()
            .map_err(|_| anyhow!("Desktop permission request unavailable."))?;
        ensure!(!self.shared.closed(), "Desktop control has stopped.");
        ensure!(
            self.config.platform == "darwin",
            "Permission requests require macOS."
        );
        if worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return Ok(false);
        }
        if let Some(old) = worker.take() {
            let _ = old.join();
        }
        let install = self.config.resolve().map_err(|e| anyhow!(e))?;
        let config = self.config.clone();
        let shared = Arc::clone(&self.shared);
        *shared.state() = State {
            probed: Some(install.clone()),
            waiting: true,
            ..State::default()
        };
        let launched = thread::Builder::new()
            .name("desktop-permissions".to_owned())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    check(&config, &install, &shared)
                }));
                let mut state = shared.state();
                state.waiting = false;
                if !shared.closed() && (!matches!(result, Ok(Ok(()))) || !state.grants.complete()) {
                    state.error = Some(
                        "Could not confirm CuaDriver permissions. Check System Settings and try again.",
                    );
                }
            });
        match launched {
            Ok(handle) => {
                *worker = Some(handle);
                Ok(true)
            }
            Err(_) => {
                self.shared.state().waiting = false;
                Err(anyhow!("Unable to start the permission check."))
            }
        }
    }

    pub fn shutdown(&self) -> Result<()> {
        self.shared.closed.store(true, Ordering::Release);
        *self.access.lock().unwrap_or_else(|e| e.into_inner()) = operations::Access::default();
        let mut worker = self.worker.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(handle) = worker.take() {
            handle
                .join()
                .map_err(|_| anyhow!("Desktop permission check stopped unexpectedly."))?;
        }
        Ok(())
    }
}

impl Drop for DesktopControl {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[cfg(test)]
mod tests;
