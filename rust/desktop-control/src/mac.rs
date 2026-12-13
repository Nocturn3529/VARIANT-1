use super::{install::identity, protocol::Proxy, Config, Installation, Shared};
use anyhow::{anyhow, ensure, Result};
use std::{
    ffi::OsStr,
    fs::{File, Permissions},
    io::{Read, Seek},
    os::unix::fs::{FileTypeExt, PermissionsExt},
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

fn run(command: &mut Command, secs: u64, shared: Option<&Shared>, log: Option<File>) -> Result<()> {
    let cancelled = || shared.is_some_and(Shared::closed);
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

fn verify(config: &Config, app: &Path, shared: &Shared) -> Result<()> {
    let codesign = "/usr/bin/codesign";
    run(
        command(config, codesign)
            .args(["--verify", "--deep", "--strict"])
            .arg(app),
        30,
        Some(shared),
        None,
    )?;
    let mut identity = tempfile::tempfile()?;
    run(
        command(config, codesign).arg("-dv").arg(app),
        15,
        Some(shared),
        Some(identity.try_clone()?),
    )?;
    identity.rewind()?;
    let mut text = String::new();
    identity.take(16384).read_to_string(&mut text)?;
    ensure!(
        signed(&text),
        "The application is not the signed CuaDriver."
    );
    Ok(())
}

struct Daemon<'a> {
    config: &'a Config,
    driver: &'a Installation,
    _private: TempDir,
    socket: PathBuf,
    started: bool,
}

impl<'a> Daemon<'a> {
    fn new(config: &'a Config, driver: &'a Installation) -> Result<Self> {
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
            config,
            driver,
            _private: private,
            socket,
            started: false,
        })
    }

    fn open_command(&self, app: &Path, gate: bool) -> Command {
        let mut open = command(self.config, "/usr/bin/open");
        open.args(["-n", "-g"]);
        for key in ["DO_NOT_TRACK", "CUA_DRIVER_RS_TELEMETRY_ENABLED"] {
            if let Some(value) = self.config.env.get(OsStr::new(key)) {
                open.args(["--env", &format!("{key}={}", value.to_string_lossy())]);
            }
        }
        open.arg("-a")
            .arg(app)
            .args(["--args", "serve", "--socket"])
            .arg(&self.socket)
            .arg("--no-overlay");
        if !gate {
            open.args(["--embedded", "--no-permissions-gate"]);
        }
        open
    }
    fn driver_command(&self, action: &str) -> Result<Command> {
        ensure!(
            identity(&self.driver.executable) == Some(self.driver.identity),
            "Driver changed after verification."
        );
        let mut cmd = command(self.config, &self.driver.executable);
        cmd.arg(action);
        if action == "mcp" {
            cmd.arg("--embedded");
        }
        cmd.arg("--socket").arg(&self.socket);
        Ok(cmd)
    }
    fn launch(&mut self, shared: &Shared, gate: bool) -> Result<()> {
        let app = self
            .driver
            .executable
            .ancestors()
            .nth(3)
            .ok_or_else(|| anyhow!("No signed app."))?;
        verify(self.config, app, shared)?;
        ensure!(
            identity(&self.driver.executable) == Some(self.driver.identity),
            "Driver changed during verification."
        );
        let mut open = self.open_command(app, gate);
        let opened = run(&mut open, 30, Some(shared), None);
        self.started = opened.is_ok() || self.has_socket();
        opened
    }
    fn has_socket(&self) -> bool {
        self.socket
            .symlink_metadata()
            .is_ok_and(|s| s.file_type().is_socket())
    }
    fn wait_for_driver(&self, shared: &Shared) -> Result<()> {
        let timeout = Instant::now() + Duration::from_secs(15);
        while !shared.closed() && Instant::now() < timeout {
            if self.has_socket()
                && run(&mut self.driver_command("status")?, 3, Some(shared), None).is_ok()
            {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err(anyhow!("Private permission service unavailable."))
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
        if self.started {
            let stopped = run(&mut self.driver_command("stop")?, 4, None, None);
            if self.has_socket() {
                stopped?;
            }
            self.started = false;
        }
        Ok(())
    }
}

impl Drop for Daemon<'_> {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

pub(super) fn request(config: &Config, driver: &Installation, shared: &Shared) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(300);
    for gate in [true, false] {
        ensure!(!shared.closed(), "Desktop control has stopped.");
        let mut daemon = Daemon::new(config, driver)?;
        daemon.launch(shared, gate)?;
        let result = daemon
            .wait_for_driver(shared)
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
            version: "0.57.0".into(),
        };
        let cfg = Config::with_env(root.path(), root.path(), false, "darwin", []);
        let a = Daemon::new(&cfg, &install).unwrap();
        let b = Daemon::new(&cfg, &install).unwrap();
        assert_ne!(a.socket, b.socket);
        assert_eq!(
            a.socket.parent().unwrap().metadata().unwrap().mode() & 0o077,
            0
        );
        let open = a.open_command(root.path(), true);
        assert!(!open.get_args().any(|v| v == "--no-permissions-gate"));
        assert!(open.get_args().any(|v| v == a.socket));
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
        assert!(run(&mut sleep, 0, Some(&state), None).is_err());
        assert!(start.elapsed() < Duration::from_secs(4));
        state
            .closed
            .store(true, std::sync::atomic::Ordering::Release);
        assert!(run(&mut sleep, 10, Some(&state), None).is_err());
    }
}
