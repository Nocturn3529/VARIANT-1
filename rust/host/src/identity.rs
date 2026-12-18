use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process;

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use variant1_runtime::identity::birth;

const INSTANCE: &str = "VARIANT1_BACKEND_INSTANCE_ID";
const UI_PID: &str = "VARIANT1_UI_PID";
const MAX_RECORD: u64 = 65_536;

fn valid_pid(text: &str) -> Option<u32> {
    text.trim()
        .parse()
        .ok()
        .filter(|n| (2..=i32::MAX as u32).contains(n))
}

fn alive(pid: u32, before: f64) -> Option<bool> {
    match birth(pid) {
        Ok(created) => Some(created <= before),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

fn inspect<T>(pid: u32, details: bool, read: impl FnOnce(&Process) -> Option<T>) -> Option<T> {
    let key = Pid::from_u32(pid);
    let mut kind = ProcessRefreshKind::nothing()
        .without_tasks()
        .with_exe(UpdateKind::Always);
    if details {
        kind = kind
            .with_cmd(UpdateKind::Always)
            .with_environ(UpdateKind::Always);
    }
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[key]), true, kind);
    read(system.process(key)?)
}

fn variable<'a>(process: &'a Process, key: &str) -> Option<&'a str> {
    process.environ().iter().find_map(|entry| {
        let (name, value) = entry.to_str()?.split_once('=')?;
        (name == key).then_some(value)
    })
}

#[cfg(target_os = "macos")]
fn executable(process: &Process) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let size = unsafe {
        libc::proc_pidpath(
            process.pid().as_u32() as i32,
            path.as_mut_ptr().cast(),
            path.len() as u32,
        )
    };
    (size > 0).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&path[..size as usize])))
}

#[cfg(not(target_os = "macos"))]
fn executable(process: &Process) -> Option<PathBuf> {
    process.exe().map(Path::to_owned)
}

pub fn record_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn same_port_file(args: &[OsString], expected: &Path) -> bool {
    if !expected.is_absolute() {
        return false;
    }
    let mut port_file = None;
    let mut port = false;
    let mut root = false;
    let mut recovery = false;
    let (pairs, extra) = args.as_chunks::<2>();
    for [key, value] in pairs {
        match key.to_str() {
            Some("--port-file") if port_file.is_none() && Path::new(value).is_absolute() => {
                port_file = Some(Path::new(value));
            }
            Some("--port") if !port && value.to_str().is_some_and(|s| s.parse::<u16>().is_ok()) => {
                port = true;
            }
            Some("--app-root") if !root && Path::new(value).is_absolute() => root = true,
            Some("--recover-record") if !recovery && value.to_str().is_some_and(record_digest) => {
                recovery = true
            }
            _ => return false,
        }
    }
    extra.is_empty()
        && port_file.is_some_and(|arg| {
            arg == expected
                || matches!((arg.canonicalize(), expected.canonicalize()), (Ok(a), Ok(b)) if a == b)
        })
}

fn backend_owner(args: &[String]) -> Option<Value> {
    let [pid, stamp, instance, port_file] = args else {
        return None;
    };
    let pid = valid_pid(pid)?;
    let stamp: f64 = stamp.parse().ok()?;
    if instance.is_empty() || birth(pid).ok()? != stamp {
        return None;
    }
    let own = env::current_exe().ok()?.canonicalize().ok()?;
    let ui_pid = inspect(pid, true, |process| {
        if executable(process)?.canonicalize().ok()? != own
            || !same_port_file(process.cmd().get(1..)?, Path::new(port_file))
            || variable(process, INSTANCE)? != instance
        {
            return None;
        }
        Some(variable(process, UI_PID).and_then(valid_pid))
    })?;
    let ui_alive = ui_pid.and_then(|ui| alive(ui, stamp));
    (birth(pid).ok()? == stamp).then(|| json!({"ui_pid": ui_pid, "ui_alive": ui_alive}))
}

fn engine(args: &[String]) -> Option<Value> {
    let [pid] = args else { return None };
    let pid = valid_pid(pid)?;
    let started = birth(pid).ok()?;
    let path = inspect(pid, false, executable)?;
    if !matches!(
        path.file_name()?.to_str()?,
        "llama-server" | "whisper-server"
    ) {
        return None;
    }
    (birth(pid).ok()? == started).then(|| json!({"path": path, "started": started}))
}

#[cfg(unix)]
fn owns_group(args: &[String]) -> bool {
    let [group, instance, owner] = args else {
        return false;
    };
    let (Some(group), Some(owner)) = (valid_pid(group), valid_pid(owner)) else {
        return false;
    };
    let pgid = group as i32;
    let orphan = || unsafe {
        libc::kill(pgid, 0) == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    };
    if instance.is_empty() || pgid == unsafe { libc::getpgrp() } || !orphan() {
        return false;
    }
    let member =
        |pid: u32| unsafe { libc::getpgid(pid as i32) == pgid && libc::getsid(pid as i32) == pgid };
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    system.processes().keys().any(|key| {
        let pid = key.as_u32();
        if pid <= 1 || !member(pid) {
            return false;
        }
        let Ok(start) = birth(pid) else { return false };
        let verified = inspect(pid, true, |p| {
            Some(variable(p, INSTANCE)? == instance && valid_pid(variable(p, UI_PID)?)? == owner)
        });
        verified == Some(true) && birth(pid).ok() == Some(start) && member(pid) && orphan()
    })
}

pub fn helper(args: &[String]) -> Option<i32> {
    let (mode, args) = args.split_first()?;
    let payload = match mode.as_str() {
        "--check-backend-owner" => backend_owner(args),
        "--engine-identity" => Some(engine(args).unwrap_or(Value::Null)),
        #[cfg(unix)]
        "--check-backend-group" => return Some(i32::from(!owns_group(args))),
        #[cfg(windows)]
        "--check-backend-group" => return Some(1),
        _ => return None,
    };
    Some(match payload {
        Some(value) if writeln!(io::stdout().lock(), "{value}").is_ok() => 0,
        _ => 1,
    })
}

#[derive(Clone, Copy)]
pub struct Owner {
    pub ui_pid: Option<u32>,
    pub started_at: f64,
}

impl Owner {
    pub fn current() -> Result<Self> {
        let owner = Owner {
            ui_pid: env::var(UI_PID).ok().and_then(|value| valid_pid(&value)),
            started_at: birth(process::id()).context("cannot read backend process identity")?,
        };
        ensure!(
            !owner.desktop_gone(),
            "Desktop process exited before backend startup"
        );
        Ok(owner)
    }

    pub fn desktop_gone(self) -> bool {
        self.ui_pid
            .is_some_and(|pid| alive(pid, self.started_at) == Some(false))
    }

    pub fn publish(
        self,
        path: &Path,
        port: u16,
        token: &str,
        version: &str,
        instance_id: &str,
    ) -> Result<PortFile> {
        self.publish_checked(path, port, token, version, instance_id, None)
    }

    pub fn publish_checked(
        self,
        path: &Path,
        port: u16,
        token: &str,
        version: &str,
        instance_id: &str,
        previous: Option<&str>,
    ) -> Result<PortFile> {
        ensure!(
            port > 0 && !token.is_empty() && !version.is_empty() && !instance_id.is_empty(),
            "incomplete backend identity"
        );
        let path = std::path::absolute(path)?;
        let dir = path.parent().context("port file directory is required")?;
        fs::create_dir_all(dir)?;
        let mut payload = json!({
            "port": port, "token": token, "pid": process::id(), "version": version,
            "instance_id": instance_id, "process_started_at": self.started_at, "host_runtime": "rust",
        });
        if let Some(pid) = self.ui_pid {
            payload["ui_pid"] = json!(pid);
        }
        let bytes = serde_json::to_vec(&payload)?;
        ensure!(bytes.len() as u64 <= MAX_RECORD, "backend record too large");
        let mut file = tempfile::Builder::new()
            .prefix(".port-")
            .suffix(".tmp")
            .tempfile_in(dir)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        ensure!(
            !self.desktop_gone(),
            "Desktop process exited before backend startup"
        );
        let published = if let Some((guard, existing)) = read_record(&path)? {
            if let Some(expected) = previous {
                check_previous(&guard, &existing, expected, self.ui_pid)?;
            }
            if let Ok(record) = serde_json::from_slice::<Value>(&existing) {
                if let Some(pid) = record["pid"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|pid| (2..=i32::MAX as u32).contains(pid))
                {
                    let retired = match birth(pid) {
                        Ok(stamp) => record["process_started_at"]
                            .as_f64()
                            .is_some_and(|old| old.is_finite() && old > 0.0 && old != stamp),
                        Err(e) => e.kind() == io::ErrorKind::NotFound,
                    };
                    ensure!(retired, "existing backend is still running");
                }
            }
            ensure!(
                same_record(&guard, &path)?
                    && (previous.is_none() || unchanged(&guard, &existing)?),
                "backend record changed during launch"
            );
            #[cfg(windows)]
            {
                let (published, temporary) = file.keep()?;
                if let Err(error) = fs::rename(&temporary, &path) {
                    let _ = fs::remove_file(&temporary);
                    return Err(error.into());
                }
                published
            }
            #[cfg(unix)]
            file.persist(&path)?
        } else {
            ensure!(previous.is_none(), "previous desktop record disappeared");
            file.persist_noclobber(&path)?
        };
        Ok(PortFile {
            path,
            bytes,
            published,
        })
    }
}

fn unchanged(mut file: &fs::File, original: &[u8]) -> io::Result<bool> {
    use std::io::Seek;
    file.rewind()?;
    let mut bytes = Vec::new();
    file.take(MAX_RECORD + 1).read_to_end(&mut bytes)?;
    Ok(bytes == original)
}

fn check_previous(file: &fs::File, bytes: &[u8], digest: &str, ui: Option<u32>) -> Result<()> {
    const INVALID: &str = "previous desktop record could not be verified";
    ensure!(
        ui.is_some() && format!("{:x}", Sha256::digest(bytes)) == digest,
        INVALID
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        ensure!(meta.nlink() == 1 && meta.mode() & 0o077 == 0, INVALID);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(file.metadata()?.file_attributes() & 0x400 == 0, INVALID);
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Previous {
        pid: u32,
        ui_pid: u32,
        port: u16,
        process_started_at: f64,
        version: String,
        instance_id: String,
        token: String,
        host_runtime: Option<String>,
    }
    let record: Previous = serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!(INVALID))?;
    let started = record.process_started_at;
    ensure!(
        (2..=i32::MAX as u32).contains(&record.pid)
            && (2..=i32::MAX as u32).contains(&record.ui_pid)
            && started.is_finite()
            && started > 0.0
            && record.port > 0
            && !record.version.is_empty()
            && !record.instance_id.is_empty()
            && record
                .host_runtime
                .as_deref()
                .is_none_or(|name| name == "rust")
            && (16..=512).contains(&record.token.len())
            && record
                .token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c)),
        INVALID
    );
    ensure!(
        alive(record.pid, started + 0.001) == Some(false)
            && (ui == Some(record.ui_pid) || alive(record.ui_pid, started + 0.001) == Some(false)),
        "existing backend or desktop may be running"
    );
    Ok(())
}

fn same_record(file: &fs::File, path: &Path) -> io::Result<bool> {
    let held = file.metadata()?;
    let current = fs::symlink_metadata(path)?;
    if !current.is_file() {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((held.dev(), held.ino()) == (current.dev(), current.ino()))
    }
    #[cfg(windows)]
    {
        Ok(held.created()? == current.created()? && held.modified()? == current.modified()?)
    }
}

fn read_record(path: &Path) -> io::Result<Option<(crate::FileLock, Vec<u8>)>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(info) if !info.is_file() => return Err(io::ErrorKind::InvalidInput.into()),
        _ => {}
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let file = crate::FileLock::acquire(file)?;
    let mut bytes = Vec::new();
    (&*file).take(MAX_RECORD + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECORD {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some((file, bytes)))
}

pub struct PortFile {
    path: PathBuf,
    bytes: Vec<u8>,
    published: fs::File,
}

impl Drop for PortFile {
    fn drop(&mut self) {
        if let Ok(Some((_guard, bytes))) = read_record(&self.path) {
            if bytes == self.bytes && same_record(&self.published, &self.path).unwrap_or(false) {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

#[cfg(test)]
mod tests;
