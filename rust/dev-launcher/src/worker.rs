use anyhow::{ensure, Context, Result};
use std::{
    env,
    io::{Read, Seek},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(super) fn wait(child: &mut Child, timeout: Duration) -> Result<ExitStatus> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(20)),
            result => {
                let _ = child.kill();
                child.wait().context("Could not reap the worker probe")?;
                result.context("Could not monitor the worker probe")?;
                anyhow::bail!("The source worker probe timed out");
            }
        }
    }
}

pub(super) fn check(root: &Path, verify_data: bool) -> Result<()> {
    const SETUP: &str = "The source CPython worker is unavailable. Check the local worker environment and pinned dependencies in docs/SETUP.md.";
    let worker_root = root.join("worker");
    let python = worker_root.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    ensure!(
        python.is_file() && worker_root.join("kernel_runtime/worker_main.py").is_file(),
        SETUP
    );
    let temp = tempfile::Builder::new()
        .prefix("variant1-native-check-")
        .tempdir()?;
    let mut report = tempfile::tempfile_in(temp.path())?;
    let mut cmd = Command::new(python);
    cmd.env_clear()
        .current_dir(temp.path())
        .stdin(Stdio::null())
        .stdout(report.try_clone()?)
        .stderr(Stdio::null());
    for key in ["SYSTEMROOT", "WINDIR", "PATH", "LANG", "LC_ALL"] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "TMPDIR",
        "TMP",
        "TEMP",
        "XDG_CACHE_HOME",
        "MPLCONFIGDIR",
    ] {
        cmd.env(key, temp.path());
    }
    cmd.args(["-I", "-B", "-c", include_str!("worker.py")])
        .arg(&worker_root);
    if verify_data {
        cmd.arg("--check").env("MPLBACKEND", "Agg");
    }
    let mut child = cmd.spawn().context(SETUP)?;
    ensure!(wait(&mut child, Duration::from_secs(60))?.success(), SETUP);
    report.rewind()?;
    let mut output = Vec::new();
    report.take(64).read_to_end(&mut output)?;
    ensure!(
        output.len() < 64 && output.trim_ascii() == b"variant1.repl-protocol.v1",
        SETUP
    );
    Ok(())
}
