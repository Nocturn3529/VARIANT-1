use super::{Config, PathBuf, Result};

#[derive(Clone, PartialEq)]
pub(super) struct Endpoint {
    pub pid: u32,
    pub started: f64,
    pub socket: PathBuf,
    dev: u64,
    ino: u64,
}

#[cfg(unix)]
pub(super) fn endpoint(config: &Config, pid: u32, started: f64) -> Result<Endpoint> {
    use anyhow::{ensure, Context};
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::path::Path;
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    use variant1_runtime::{artifacts::files::Directory, identity::birth};
    ensure!(birth(pid)? == started, "leader exited");
    let key = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[key]),
        true,
        ProcessRefreshKind::nothing()
            .without_tasks()
            .with_exe(UpdateKind::Always)
            .with_cmd(UpdateKind::Always),
    );
    let process = system.process(key).context("unknown process")?;
    let exe = process.exe().context("leader executable unavailable")?;
    ensure!(
        config.executable.canonicalize()? == exe,
        "different leader executable"
    );
    let cmd = process.cmd();
    ensure!(
        cmd.len() >= 3 && cmd[1] == "agent" && cmd[2] == "leader",
        "not the leader process"
    );
    let options = &cmd[3..];
    let mut paths = options
        .iter()
        .enumerate()
        .filter(|(_, arg)| *arg == "--leader-socket");
    let (idx, _) = paths.next().context("need explicit leader socket")?;
    let socket = Path::new(options.get(idx + 1).context("missing socket")?);
    ensure!(
        paths.next().is_none()
            && !options
                .iter()
                .any(|v| v.to_string_lossy().starts_with("--leader-socket=")),
        "ambiguous socket"
    );
    super::super::files::text(socket)?;
    let parent = Directory::open(socket.parent().context("no socket directory")?, false)?;
    let file = parent
        .path
        .join(socket.file_name().context("missing socket name")?);
    let folder = parent.path.symlink_metadata()?;
    let meta = file.symlink_metadata()?;
    let uid = unsafe { libc::geteuid() };
    ensure!(
        folder.uid() == uid
            && folder.mode() & 0o022 == 0
            && meta.uid() == uid
            && meta.file_type().is_socket()
            && meta.nlink() == 1
            && birth(pid)? == started,
        "untrusted socket"
    );
    Ok(Endpoint {
        pid,
        started,
        socket: socket.to_owned(),
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

#[cfg(not(unix))]
pub(super) fn endpoint(_: &Config, _: u32, _: f64) -> Result<Endpoint> {
    anyhow::bail!("no verifiable local socket")
}
