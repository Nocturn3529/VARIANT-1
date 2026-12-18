use super::{Failure, Request, Source, INVALID};
use crate::host::bundle;
use std::{
    env,
    io::Read,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const PATHS: Failure = Failure {
    message: "Choose separate existing original and trial directories using absolute paths without links.",
};
const HOST: Failure = Failure {
    message: "The native inspection tool is unavailable. Use a complete installation or start with cargo native --compare-profiles.",
};
const CANCELLED: Failure = Failure {
    message: "Comparison cancelled.",
};
const MAX_BYTES: u64 = 128 * 1024;

fn folder(path: &Path) -> Result<(), Failure> {
    if !path.is_absolute() || path.components().any(|p| p == Component::ParentDir) {
        return Err(PATHS);
    }
    #[cfg(windows)]
    variant1_workbench_files::windows::pin_project(path).map_err(|_| PATHS)?;
    if !path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return Err(PATHS);
    }
    Ok(())
}

fn location(request: &Request) -> Result<(PathBuf, PathBuf), Failure> {
    if cfg!(feature = "bundled") {
        let desktop = env::current_exe().map_err(|_| HOST)?;
        let resolve = |path: &Path| {
            bundle::resolve(
                &desktop,
                path,
                cfg!(target_os = "macos"),
                env::consts::EXE_SUFFIX,
            )
            .map_err(|_| HOST)
        };
        resolve(&request.original)?;
        return resolve(&request.trial);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .map_err(|_| HOST)?;
    let executable = env::var_os("VARIANT1_RUST_HOST")
        .map(PathBuf::from)
        .filter(|path| {
            path.is_absolute() && path.symlink_metadata().is_ok_and(|meta| meta.is_file())
        })
        .ok_or(HOST)?;
    Ok((root, executable))
}

pub(super) fn command(
    request: &Request,
    root: &Path,
    executable: &Path,
) -> Result<Command, Failure> {
    let (flag, original) = match request.source {
        Source::Electron => ("--check-electron-profile", request.original.as_path()),
        Source::Development => {
            if cfg!(feature = "bundled") || !request.original.as_os_str().is_empty() {
                return Err(PATHS);
            }
            ("--check-development-profile", root)
        }
        Source::Standalone => ("--check-profile", request.original.as_path()),
    };
    if request.trial.starts_with(original) || original.starts_with(&request.trial) {
        return Err(PATHS);
    }
    let mut cmd = Command::new(executable);
    cmd.current_dir(root)
        .arg(flag)
        .arg(original)
        .arg("--verify-history")
        .arg(&request.trial)
        .arg("--verify-upgrade")
        .env_clear();
    if request.verify_artifacts {
        cmd.arg("--verify-artifacts");
    }
    for name in [
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "XDG_CONFIG_HOME",
        "TMPDIR",
        "TMP",
        "TEMP",
        "SYSTEMROOT",
        "WINDIR",
        "VARIANT1_CONVERSATION_DB",
        "VARIANT1_WORK_DB",
        "VARIANT1_AGENT_SNAPSHOT_DB",
        "VARIANT1_AGENT_SNAPSHOT_DIR",
        "VARIANT1_EXECUTION_DB",
        "VARIANT1_CODING_DB",
        "VARIANT1_CODING_WORKTREE_ROOT",
        "VARIANT1_BROWSER_PROFILE_ROOT",
        "VARIANT1_BROWSER_FABRIC_DB",
        "VARIANT1_DESKTOP_FABRIC_DB",
        "VARIANT1_CONFIG",
        "VARIANT1_LLM_CONFIG",
        "VARIANT1_TOOLS_CONFIG",
        "VARIANT1_MESSAGING_CONFIG",
        "VARIANT1_AUTOMATIONS",
        "VARIANT1_DEV_RESET",
    ] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name, value);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    Ok(cmd)
}

pub(super) fn inspect(
    request: &Request,
    cancelled: &AtomicBool,
) -> Result<(Vec<u8>, i32), Failure> {
    if cancelled.load(Ordering::Acquire) {
        return Err(CANCELLED);
    }
    if request.source != Source::Development {
        folder(&request.original)?;
    } else if cfg!(feature = "bundled") {
        return Err(PATHS);
    }
    folder(&request.trial)?;
    let (root, host) = location(request)?;
    let cmd = command(request, &root, &host)?;
    collect(cmd, cancelled, Duration::from_secs(120))
}

pub(super) fn collect(
    mut cmd: Command,
    cancelled: &AtomicBool,
    limit: Duration,
) -> Result<(Vec<u8>, i32), Failure> {
    if cancelled.load(Ordering::Acquire) {
        return Err(CANCELLED);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| HOST)?;
    let start = Instant::now();
    let result = (|| {
        let mut pipe = child.stdout.take().ok_or(INVALID)?.take(MAX_BYTES + 1);
        let (tx, rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .spawn(move || {
                let mut bytes = Vec::new();
                if pipe.read_to_end(&mut bytes).is_ok() && bytes.len() as u64 <= MAX_BYTES {
                    let _ = tx.send(bytes);
                }
            })
            .map_err(|_| INVALID)?;
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err(CANCELLED);
            }
            if start.elapsed() >= limit {
                return Err(Failure {
                    message: "The comparison timed out. Keep both copies and run the offline host check before switching.",
                });
            }
            if let Some(exit) = child.try_wait().map_err(|_| INVALID)? {
                let bytes = rx
                    .recv_timeout(Duration::from_secs(1))
                    .map_err(|_| INVALID)?;
                return Ok((bytes, exit.code().ok_or(INVALID)?));
            }
            thread::sleep(Duration::from_millis(30));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
