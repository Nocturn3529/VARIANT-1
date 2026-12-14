use super::{
    extract::{open_member, Files},
    tag,
};
use anyhow::{ensure, Context, Result};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
    time::Duration,
};
use variant1_execution_hosts::{
    bounded::{run_bounded, Limits},
    SpawnSpec, Transport,
};
use variant1_runtime::artifacts::files::Directory;

fn names(
    dir: &Directory,
    prefix: &str,
    files: &mut BTreeSet<String>,
    paths: &mut usize,
    depth: usize,
) -> Result<()> {
    ensure!(depth <= 12, "runtime tree too deep");
    for entry in fs::read_dir(&dir.path)? {
        *paths += 1;
        ensure!(*paths <= 16384, "runtime directory exceeded expected size");
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("unrecognized runtime path"))?;
        let kind = entry.file_type()?;
        let path = format!("{prefix}{name}");
        if kind.is_dir() {
            names(
                &dir.child(name, false)?,
                &format!("{path}/"),
                files,
                paths,
                depth + 1,
            )?;
        } else {
            ensure!(
                kind.is_file() && files.insert(path),
                "unexpected runtime entry"
            );
        }
    }
    Ok(())
}

pub(super) fn tree(
    root: &Directory,
    files: &Files,
    manifest: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let mut all = BTreeSet::new();
    names(root, "", &mut all, &mut 0, 0)?;
    if manifest {
        ensure!(all.remove("manifest.json"), "runtime manifest missing");
        root.read("manifest.json")?;
    }
    ensure!(files.keys().eq(all.iter()), "runtime contents changed");
    let mut buf = vec![0; 128 * 1024];
    for (path, wanted) in files {
        let mut file = open_member(root, path)?;
        ensure!(
            file.metadata()?.len() == wanted.size,
            "runtime member changed"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(file.metadata()?.nlink() == 1, "linked runtime file");
        }
        let mut digest = Sha256::new();
        let mut count = 0;
        loop {
            ensure!(!cancelled(), "installation cancelled");
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            count += n as u64;
            ensure!(count <= wanted.size, "runtime file changed");
            digest.update(&buf[..n]);
        }
        ensure!(
            count == wanted.size && format!("{:x}", digest.finalize()) == wanted.sha256,
            "runtime digest changed"
        );
    }
    Ok(())
}

pub(super) fn parse(bytes: &[u8]) -> Result<String> {
    let output = std::str::from_utf8(bytes)?;
    let pattern = Regex::new(
        r"(?i)^version\s*:?\s*(?:\d+\.\d+\.\d+[\w.+-]*\s+\(\s*build\s+)?b?(\d+)(?:[ ,)].*)?$",
    )?;
    let line = output
        .lines()
        .map(str::trim)
        .find(|text| {
            text.get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("version"))
        })
        .context("missing version line")?;
    let reported = pattern.captures(line).context("unrecognized version")?;
    ensure!(
        Some(&reported[1]) == tag().strip_prefix('b'),
        "unexpected runtime version"
    );
    Ok(format!("version: {}", tag()))
}

pub(super) fn executable(path: &Path, cancelled: &dyn Fn() -> bool) -> Result<String> {
    let mut env = BTreeMap::new();
    #[cfg(unix)]
    env.insert("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into());
    #[cfg(windows)]
    for key in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Ok(value) = std::env::var(key) {
            env.insert(key.to_owned(), value);
        }
    }
    let output = run_bounded(
        SpawnSpec {
            argv: vec![
                path.to_str().context("invalid runtime path")?.into(),
                "--version".into(),
            ],
            cwd: path
                .parent()
                .and_then(|d| d.to_str())
                .context("invalid runtime root")?
                .to_owned(),
            env,
            shell: false,
            transport: Transport::Pipe,
            cols: 0,
            rows: 0,
        },
        &[],
        &Limits {
            timeout: Duration::from_secs(60),
            max_stdout_bytes: 65536,
            max_stderr_bytes: 65536,
            terminate_on_overflow: true,
        },
        cancelled,
    )?;
    ensure!(
        !output.cancelled
            && !output.timed_out
            && !output.output_limit_exceeded()
            && output.returncode == 0,
        "runtime probe failed"
    );
    parse(&[&output.stdout[..], b"\n", &output.stderr].concat())
}
