use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    env,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(super) fn component(root: &Path, package: &str, name: &str, release: bool) -> Result<PathBuf> {
    let manifest = root.join("rust").join(package).join("Cargo.toml");
    let mut cmd = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cmd.current_dir(root)
        .env_remove("VARIANT1_RUST_GOOGLE_OAUTH_CLIENT")
        .env_remove("VARIANT1_RUST_MODEL_CREDENTIALS")
        .env_remove("VARIANT1_RUST_SERVICE_CREDENTIALS")
        .env_remove("VARIANT1_SECRETSTORE_KEY")
        .args([
            "build",
            "--locked",
            "--offline",
            "--message-format=json-render-diagnostics",
            "--bin",
            name,
            "--manifest-path",
        ])
        .arg(&manifest)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit());
    if release {
        cmd.arg("--release");
    }
    let output = cmd.output().context("Cannot start Cargo")?;
    ensure!(
        output.status.success(),
        "Failed to build {name}. Check the local Rust toolchain and locked dependency cache."
    );
    executable(&output.stdout, &manifest, name)
}

pub(super) fn executable(data: &[u8], manifest: &Path, name: &str) -> Result<PathBuf> {
    let mut found = None;
    for line in data
        .split(|b| *b == b'\n')
        .filter(|bytes| !bytes.is_empty())
    {
        let record: Value = serde_json::from_slice(line).context("Invalid Cargo build output")?;
        if record["reason"] != "compiler-artifact"
            || record["target"]["name"] != name
            || record["target"]["kind"] != serde_json::json!(["bin"])
        {
            continue;
        }
        let origin = record["manifest_path"]
            .as_str()
            .context("Missing build manifest")?;
        let path = PathBuf::from(
            record["executable"]
                .as_str()
                .context("Missing build output")?,
        );
        let filename = format!("{name}{}", env::consts::EXE_SUFFIX);
        ensure!(
            found.is_none()
                && Path::new(origin).canonicalize()? == manifest.canonicalize()?
                && record["profile"]["test"] == false
                && record["features"]
                    .as_array()
                    .is_some_and(|f| !f.iter().any(|v| v == "bundled" || v == "smoke"))
                && path.is_absolute()
                && path.file_name() == Some(OsStr::new(&filename))
                && fs::symlink_metadata(&path)?.is_file(),
            "Unexpected build output for {name}"
        );
        found = Some(path);
    }
    found.with_context(|| format!("Cargo did not report the {name} executable"))
}
