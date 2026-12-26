use super::{install::identity, protocol::Proxy, Config, Installation, Shared};
use anyhow::{anyhow, ensure, Result};
use std::{
    ffi::OsStr,
    fs::{File, Permissions},
    io::{Read, Seek},
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::{Builder, TempDir};

const TEAMS: [&str; 2] = ["4YEC26S9KF", "YCK386LBJ7"];

fn signed(identity: &str) -> bool {
    let unique = |name: &str| {
        let mut values = identity.lines().filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key == name).then_some(value.trim())
        });
        let first = values.next()?;
        values.next().is_none().then_some(first)
    };
    unique("Identifier") == Some("com.trycua.driver")
        && unique("TeamIdentifier").is_some_and(|team| TEAMS.contains(&team))
}

fn run(
    command: &mut Command,
    secs: u64,
    cancelled: &dyn Fn() -> bool,
    log: Option<File>,
) -> Result<()> {
    ensure!(!cancelled(), "Driver launch cancelled.");
    let mut child = command
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log.map_or_else(Stdio::null, Stdio::from))
        .spawn()?;
    let timeout = Instant::now() + Duration::from_secs(secs);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                ensure!(status.success(), "Driver helper failed.");
                return Ok(());
            }
            Ok(None) if !cancelled() && Instant::now() < timeout => {
                thread::sleep(Duration::from_millis(30))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(anyhow!("Driver helper interrupted."));
            }
        }
    }
}

fn command(config: &Config, path: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(path);
    cmd.env_clear().envs(&config.env).current_dir("/");
    cmd
}

pub fn verify_driver_signature(app: &Path) -> Result<()> {
    verify(None, app, &|| false)
}

fn verify(config: Option<&Config>, app: &Path, cancelled: &dyn Fn() -> bool) -> Result<()> {
    let codesign = || {
        let mut process = Command::new("/usr/bin/codesign");
        process.env_clear();
        if let Some(config) = config {
            process.envs(&config.env);
        }
        process
    };
    run(
        codesign().args(["--verify", "--deep", "--strict"]).arg(app),
        30,
        cancelled,
        None,
    )?;
    let mut identity = tempfile::tempfile()?;
    run(
        codesign().arg("-dv").arg(app),
        15,
        cancelled,
        Some(identity.try_clone()?),
    )?;
    identity.rewind()?;
    let mut text = String::new();
    identity.take(16385).read_to_string(&mut text)?;
    ensure!(
        text.len() <= 16384 && signed(&text),
        "The application is not the signed CuaDriver."
    );
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Prompt,
    Probe,
    Action,
}

pub(super) struct Daemon {
    config: Config,
    driver: Installation,
    _private: TempDir,
    socket: PathBuf,
    started: bool,
    bound: Option<(u64, u64)>,
}

impl Daemon {
    fn new(config: &Config, driver: &Installation) -> Result<Self> {
        let private = Builder::new()
            .prefix("v1-cua-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir()?;
        let socket = private.path().join("driver.sock");
        ensure!(
            socket.is_absolute() && socket.as_os_str().as_encoded_bytes().len() < 104,
            "Invalid socket path."
        );
        Ok(Self {
            config: config.clone(),
            driver: driver.clone(),
            _private: private,
            socket,
            started: false,
            bound: None,
        })
    }

    fn open_command(&self, app: &Path, mode: Mode) -> Command {
        let mut open = command(&self.config, "/usr/bin/open");
        open.args(["-n", "-g"]);
        for key in ["DO_NOT_TRACK", "CUA_DRIVER_RS_TELEMETRY_ENABLED"] {
            if let Some(value) = self.config.env.get(OsStr::new(key)) {
                open.args(["--env", &format!("{key}={}", value.to_string_lossy())]);
            }
        }
        open.arg("-a")
            .arg(app)
            .args(["--args", "serve", "--socket"])
            .arg(&self.socket);
        if mode != Mode::Action {
            open.arg("--no-overlay");
        }
        if mode != Mode::Prompt {
            open.args(["--embedded", "--no-permissions-gate"]);
        }
        open
    }
    fn driver_command(&self, action: &str) -> Result<Command> {
        ensure!(
            identity(&self.driver.executable) == Some(self.driver.identity),
            "Driver changed after verification."
        );
        let mut cmd = command(&self.config, &self.driver.executable);
        cmd.arg(action);
        if action == "mcp" {
            cmd.arg("--embedded");
        }
        cmd.arg("--socket").arg(&self.socket);
        Ok(cmd)
    }
    fn launch(&mut self, mode: Mode, cancelled: &dyn Fn() -> bool) -> Result<()> {
        let app = self
            .driver
            .executable
            .ancestors()
            .nth(3)
            .ok_or_else(|| anyhow!("No signed app."))?;
        verify(Some(&self.config), app, cancelled)?;
        ensure!(
            identity(&self.driver.executable) == Some(self.driver.identity),
            "Driver changed during verification."
        );
        let mut open = self.open_command(app, mode);
        self.started = true;
        run(&mut open, 30, cancelled, None)
    }
    fn socket_id(&self) -> Option<(u64, u64)> {
        let meta = self.socket.symlink_metadata().ok()?;
        meta.file_type()
            .is_socket()
            .then(|| (meta.dev(), meta.ino()))
    }
    #[cfg(test)]
    pub(super) fn fixture(config: &Config, driver: &Installation) -> Result<Self> {
        let mut daemon = Self::new(config, driver)?;
        let _socket = std::os::unix::net::UnixListener::bind(&daemon.socket)?;
        daemon.bound = daemon.socket_id();
        daemon.started = true;
        Ok(daemon)
    }
    fn wait_for_driver(&mut self, cancelled: &dyn Fn() -> bool) -> Result<()> {
        let timeout = Instant::now() + Duration::from_secs(15);
        while !cancelled() && Instant::now() < timeout {
            if let Some(id) = self.socket_id() {
                ensure!(
                    self.bound.is_none_or(|bound| bound == id),
                    "Desktop service changed."
                );
                self.bound = Some(id);
                if run(&mut self.driver_command("status")?, 3, cancelled, None).is_ok() {
                    ensure!(self.socket_id() == Some(id), "Desktop service changed.");
                    return Ok(());
                }
            }
            thread::sleep(Duration::from_millis(60));
        }
        Err(anyhow!("Private desktop service unavailable."))
    }
    pub(super) fn installation(&self) -> Result<&Installation> {
        ensure!(
            self.started
                && self.bound.is_some()
                && self.bound == self.socket_id()
                && self.config.resolve().as_ref().ok() == Some(&self.driver),
            "Desktop service changed."
        );
        Ok(&self.driver)
    }
    pub(super) fn connect(
        config: &Config,
        driver: &Installation,
        shared: &Shared,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Proxy, Self)> {
        let mut daemon = Self::new(config, driver)?;
        let interrupted = || shared.closed() || cancelled();
        daemon.launch(Mode::Action, &interrupted)?;
        daemon.wait_for_driver(&interrupted)?;
        daemon.installation()?;
        let proxy = Proxy::actions(
            &mut daemon.driver_command("mcp")?,
            &driver.version,
            shared,
            cancelled,
        )?;
        Ok((proxy, daemon))
    }
    fn check(&self, shared: &Shared, gate: bool, deadline: Instant) -> Result<bool> {
        let mut proxy = Proxy::open(
            &mut self.driver_command("mcp")?,
            &self.driver.version,
            shared,
        )?;
        loop {
            let status = proxy.grants(shared)?;
            if !gate || status.accessibility.is_some() || status.recording.is_some() {
                shared.state().grants = status;
            }
            if status.complete() || !gate || Instant::now() >= deadline {
                return Ok(status.complete());
            }
            for _ in 0..10 {
                if shared.closed() {
                    return Ok(false);
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    fn stop(&mut self) -> Result<()> {
        if std::mem::take(&mut self.started) {
            if self.bound.is_none() {
                let deadline = Instant::now() + Duration::from_millis(750);
                while self.socket_id().is_none() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(25));
                }
            }
            let Some(id) = self.socket_id() else {
                return Ok(());
            };
            ensure!(
                self.bound.is_none_or(|bound| bound == id),
                "Desktop service changed."
            );
            let stopped = run(&mut self.driver_command("stop")?, 4, &|| false, None);
            if self.socket_id() == Some(id) {
                stopped?;
            }
        }
        Ok(())
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

pub(super) fn request(config: &Config, driver: &Installation, shared: &Shared) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(300);
    for gate in [true, false] {
        ensure!(!shared.closed(), "Desktop control has stopped.");
        let mut daemon = Daemon::new(config, driver)?;
        let cancelled = || shared.closed();
        daemon.launch(if gate { Mode::Prompt } else { Mode::Probe }, &cancelled)?;
        let result = daemon
            .wait_for_driver(&cancelled)
            .and_then(|_| daemon.check(shared, gate, deadline));
        daemon.stop()?;
        if matches!(result, Ok(true)) {
            return Ok(());
        }
    }
    Err(anyhow!("Permissions unconfirmed."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::MetadataExt};
    #[test]
    fn only_an_unambiguous_driver_identity_is_accepted() {
        for team in TEAMS {
            let fields = format!("Identifier=com.trycua.driver\nTeamIdentifier={team}\n");
            assert!(signed(&fields));
            assert!(!signed(
                &(fields.clone() + "Identifier=com.trycua.driver\n")
            ));
            assert!(!signed(&fields.replace("driver", "driver-helper")));
            assert!(!signed(&fields.replace(team, "unknown")));
        }
    }

    #[test]
    fn each_request_has_a_private_socket_and_refuses_replaced_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("fixture");
        fs::write(&path, b"inert").unwrap();
        let install = Installation {
            identity: identity(&path.canonicalize().unwrap()).unwrap(),
            executable: path.canonicalize().unwrap(),
            version: crate::DRIVER_VERSION.into(),
        };
        let cfg = Config::with_env(root.path(), root.path(), false, "darwin", []);
        let a = Daemon::new(&cfg, &install).unwrap();
        let b = Daemon::new(&cfg, &install).unwrap();
        assert_ne!(a.socket, b.socket);
        assert_eq!(
            a.socket.parent().unwrap().metadata().unwrap().mode() & 0o077,
            0
        );
        let open = a.open_command(root.path(), Mode::Prompt);
        assert!(!open.get_args().any(|v| v == "--no-permissions-gate"));
        assert!(open.get_args().any(|v| v == a.socket));
        let action = a.open_command(root.path(), Mode::Action);
        assert!(action.get_args().any(|v| v == "--embedded"));
        assert!(action.get_args().any(|v| v == "--no-permissions-gate"));
        assert!(!action.get_args().any(|v| v == "--no-overlay"));
        for verb in ["mcp", "status", "stop"] {
            let command = a.driver_command(verb).unwrap();
            assert_eq!(command.get_program(), install.executable);
            assert_eq!(command.get_args().last(), Some(a.socket.as_os_str()));
        }
        fs::rename(&path, root.path().join("old")).unwrap();
        fs::write(&path, b"other").unwrap();
        assert!(a.driver_command("stop").is_err());
    }

    #[test]
    fn helper_uses_a_deadline_and_can_be_cancelled() {
        let state = Shared::default();
        let mut sleep = Command::new("/bin/sleep");
        sleep.env_clear().arg("10");
        let start = Instant::now();
        assert!(run(&mut sleep, 0, &|| state.closed(), None).is_err());
        assert!(start.elapsed() < Duration::from_secs(4));
        state
            .closed
            .store(true, std::sync::atomic::Ordering::Release);
        assert!(run(&mut sleep, 10, &|| state.closed(), None).is_err());
    }
}
