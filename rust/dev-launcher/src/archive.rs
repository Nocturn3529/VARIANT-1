use super::{stage_command, staging_args};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const APP: &str = "VARIANT-1 Native.app";

fn digest(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}

fn destination(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "Use an absolute output directory");
    let parent = path.parent().context("Missing output directory")?;
    let name = path.file_name().context("Missing output name")?;
    let parent = parent.canonicalize()?;
    let output = parent.join(name);
    ensure!(
        parent.is_dir()
            && path == output
            && matches!(output.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound),
        "Choose a new directory in a resolved, existing parent folder"
    );
    Ok(output)
}

fn copy_inspector(source: &Path, folder: &Path, stage: &Value) -> Result<PathBuf> {
    let inspector = folder.join("variant1-host");
    fs::copy(source, &inspector)?;
    ensure!(
        stage["host_sha256"] == digest(&inspector)?,
        "The standalone host changed during staging"
    );
    Ok(inspector)
}

fn verify(host: &Path, record: &Path, app: &Path, stage: &Value) -> Result<()> {
    let output = Command::new(host)
        .arg("--verify-installation")
        .arg(app)
        .arg("--record")
        .arg(record)
        .output()?;
    let mut expected = stage.clone();
    expected["schema"] = "variant1.installation-verification.v1".into();
    expected["status"] = "ok".into();
    ensure!(
        output.status.success() && serde_json::from_slice::<Value>(&output.stdout)? == expected,
        "The app does not match the staging record"
    );
    Ok(())
}

fn zip_name(version: &str, tree: &str) -> Result<String> {
    ensure!(
        !version.is_empty()
            && version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
            && tree.len() == 64
            && tree.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid staging identity"
    );
    Ok(format!(
        "VARIANT-1-native-{version}-macos-{}-{}.zip",
        std::env::consts::ARCH,
        &tree[..16]
    ))
}

fn round_trip(folder: &Path, host: &Path, record: &Path, stage: &Value) -> Result<Value> {
    let app = folder.join(APP);
    let version = stage["version"].as_str().context("Missing version")?;
    let tree = stage["tree_sha256"]
        .as_str()
        .context("Missing app identity")?;
    let name = zip_name(version, tree)?;
    let zip = folder.join(&name);
    verify(host, record, &app, stage)?;
    ensure!(
        Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--norsrc", "--keepParent"])
            .arg(&app)
            .arg(&zip)
            .status()?
            .success(),
        "Failed to create the macOS ZIP"
    );
    let hash = digest(&zip)?;
    let unpacked = tempfile::tempdir_in(folder)?;
    ensure!(
        Command::new("/usr/bin/ditto")
            .args(["-x", "-k", "--norsrc"])
            .arg(&zip)
            .arg(unpacked.path())
            .status()?
            .success()
            && fs::read_dir(unpacked.path())?.count() == 1,
        "Failed to extract a single macOS application"
    );
    verify(host, record, &unpacked.path().join(APP), stage)?;
    unpacked.close()?;
    verify(host, record, &app, stage)?;
    ensure!(digest(&zip)? == hash, "The ZIP changed during verification");
    Ok(json!({
        "schema": "variant1.macos-archive.v1",
        "version": version, "arch": stage["arch"], "tree_sha256": tree,
        "file": name, "bytes": zip.metadata()?.len(), "sha256": hash,
        "stage_sha256": digest(record)?, "host_sha256": stage["host_sha256"],
    }))
}

pub(super) fn run(root: &Path, args: &[OsString]) -> Result<ExitCode> {
    let mut args = args.to_vec();
    let out = destination(Path::new(args.first().context(super::USAGE)?))?;
    let folder = tempfile::Builder::new()
        .prefix(".variant1-archive-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(out.parent().context("Missing parent")?)?;
    args[0] = folder.path().join(APP).into();
    let (app, worker, components) = staging_args(&args)?;
    let mut stage = stage_command(root, app, worker, components)?;
    let result = stage.output()?;
    let report: Value = serde_json::from_slice(&result.stdout).context("Missing staging record")?;
    ensure!(
        result.status.success()
            && report["schema"] == "variant1.installation-stage.v1"
            && report["status"] == "staged"
            && report["desktop_verified"] == true
            && report["platform"] == "macos"
            && report["arch"] == std::env::consts::ARCH,
        "Native staging failed: {}",
        report["reason"]
    );
    let record = folder.path().join("stage.json");
    write(&record, &result.stdout)?;
    let inspector = copy_inspector(Path::new(stage.get_program()), folder.path(), &report)?;
    let receipt = round_trip(folder.path(), &inspector, &record, &report)?;
    fs::remove_file(inspector)?;
    write(
        &folder.path().join("archive.json"),
        &serde_json::to_vec_pretty(&receipt)?,
    )?;
    variant1_workbench_files::rename(folder.path(), &out)?;
    let _ = folder.keep();
    println!("{receipt}");
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn verification_keeps_the_staged_host_even_if_cargo_rebuilds() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("host");
        fs::write(&source, b"staged")?;
        let record = json!({"host_sha256": digest(&source)?});
        let inspector = copy_inspector(&source, dir.path(), &record)?;
        fs::write(&source, b"rebuilt")?;
        assert_eq!(fs::read(inspector)?, b"staged");
        let other = tempfile::tempdir()?;
        assert!(copy_inspector(&source, other.path(), &record).is_err());
        Ok(())
    }

    #[test]
    fn archives_distinguish_prereleases_and_same_version_rebuilds() -> Result<()> {
        let tree = "a".repeat(64);
        let first = zip_name("0.1.1-preview.4", &tree)?;
        assert!(first.contains("0.1.1-preview.4"));
        assert_ne!(first, zip_name("0.1.1-preview.5", &tree)?);
        assert_ne!(first, zip_name("0.1.1-preview.4", &"b".repeat(64))?);
        assert!(zip_name("0.1.1-../../bad", &tree).is_err());
        assert!(zip_name("0.1.1", "short").is_err());
        Ok(())
    }

    #[test]
    fn output_must_be_new_and_separate_even_on_a_race() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().canonicalize()?;
        let target = base.join("Output Ω");
        let alias = base.join("alias");
        symlink(&base, &alias)?;
        assert!(destination(&alias.join("archive")).is_err());
        assert!(destination(Path::new("relative")).is_err());
        assert_eq!(destination(&target)?, target);
        let source = base.join("unpublished");
        fs::create_dir(&source)?;
        fs::write(source.join("stage.json"), b"original")?;
        fs::create_dir(&target)?;
        assert!(destination(&target).is_err());
        assert!(variant1_workbench_files::rename(&source, &target).is_err());
        assert!(fs::read_dir(&target)?.next().is_none());
        assert_eq!(fs::read(source.join("stage.json"))?, b"original");
        Ok(())
    }
}
