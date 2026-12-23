use super::{desktop_driver, entry, inspection, managed, manifest};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use variant1_runtime::artifacts::files::Directory;

#[cfg(target_os = "macos")]
mod macos;

pub(super) const FORMAT: &str = "variant1.installation-stage.v1";
const MAX_FILE: u64 = 2 * 1024 * 1024 * 1024;

fn source(path: &Path) -> Result<PathBuf> {
    let parent = Directory::open(path.parent().context("missing directory")?, false)?;
    let file = parent
        .path
        .canonicalize()?
        .join(path.file_name().context("missing name")?);
    entry(&file, false, true)?;
    Ok(file)
}

fn create(path: &Path, executable: bool) -> Result<File> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if executable { 0o700 } else { 0o600 });
    }
    #[cfg(not(unix))]
    let _ = executable;
    Ok(options.open(path)?)
}

pub(super) fn copy(path: &Path, to: &Path, limit: u64) -> Result<u64> {
    let dir = Directory::open(path.parent().context("missing directory")?, false)?;
    let file = dir.read(path.file_name().context("missing name")?)?;
    let metadata = file.metadata()?;
    ensure!(metadata.len() <= limit, "component too large");
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = false;
    #[cfg(target_os = "macos")]
    if macos::try_clone(&file, &metadata, to, executable)? {
        return Ok(metadata.len());
    }
    let mut output = create(to, executable)?;
    let count = std::io::copy(&mut file.take(metadata.len()), &mut output)?;
    ensure!(count == metadata.len(), "truncated component");
    output.sync_all()?;
    Ok(count)
}

pub(super) fn write(path: &Path, data: &[u8]) -> Result<()> {
    let mut out = create(path, false)?;
    out.write_all(data)?;
    out.sync_all()?;
    Ok(())
}

pub(super) fn payload(input: &Path, output: &Path, rows: manifest::Payload) -> Result<()> {
    fs::create_dir(output)?;
    let mut remaining = MAX_FILE;
    for (relative, (kind, value)) in rows {
        let from = input.join(&relative);
        let target = output.join(&relative);
        match kind {
            b'd' => fs::create_dir(target)?,
            b'f' => remaining -= copy(&from, &target, remaining)?,
            b'l' => {
                #[cfg(unix)]
                std::os::unix::fs::symlink(value, target)?;
                #[cfg(windows)]
                if from.metadata()?.is_dir() {
                    std::os::windows::fs::symlink_dir(value, target)?;
                } else {
                    std::os::windows::fs::symlink_file(value, target)?;
                }
            }
            _ => anyhow::bail!("unknown worker entry"),
        }
    }
    Ok(())
}

fn layout(staging: &Path, version: &str) -> Result<(PathBuf, PathBuf)> {
    let (root, executable) = if cfg!(target_os = "macos") {
        let contents = staging.join("Contents");
        let root = contents.join("Resources");
        let executables = contents.join("MacOS");
        fs::create_dir(&contents)?;
        fs::create_dir(&root)?;
        fs::create_dir(&executables)?;
        let numeric = version.split(['-', '+']).next().context("version")?;
        ensure!(
            numeric.split('.').count() == 3
                && numeric
                    .split('.')
                    .all(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit())),
            "invalid version"
        );
        let plist = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packaging/macos/native-desktop.plist.in"
        ))
        .replace("@VERSION@", numeric);
        write(&contents.join("Info.plist"), plist.as_bytes())?;
        write(
            &root.join("icon.icns"),
            include_bytes!("../../../../assets/branding/icon.icns"),
        )?;
        (root, executables)
    } else {
        (staging.to_owned(), staging.to_owned())
    };
    for (name, data) in inspection::RESOURCES {
        let path = root.join(name);
        fs::create_dir_all(path.parent().context("missing resource directory")?)?;
        write(&path, data)?;
    }
    let package = serde_json::to_vec(&json!({"version": version}))?;
    write(&root.join("package.json"), &package)?;
    Ok((root, executable))
}

fn stage(
    desktop: &Path,
    worker: &Path,
    out: &Path,
    checkout: Option<&Path>,
    driver: Option<&Path>,
    step: &mut &'static str,
) -> Result<Value> {
    let parent = Directory::open(out.parent().context("missing output directory")?, false)?
        .path
        .canonicalize()?;
    let dest = parent.join(out.file_name().context("missing application name")?);
    ensure!(
        matches!(dest.symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound),
        "destination occupied"
    );
    *step = "worker_unverified";
    let worker = source(worker)?;
    let source_bin = worker.parent().context("worker directory")?;
    let internal = source_bin.join("_internal");
    ensure!(!parent.starts_with(&internal), "output inside worker");
    let package: Value = serde_json::from_str(include_str!("../../../../package.json"))?;
    let version = package["version"].as_str().context("version")?;
    let (proof, entries) = manifest::inventory(source_bin, &worker, version)?;
    *step = "executable_unavailable";
    let host = env::current_exe()?.canonicalize()?;
    let desktop = source(desktop)?;
    ensure!(
        host != desktop && worker != desktop && worker != host,
        "overlapping executables"
    );
    let ui_hash = inspection::executable(&desktop)?;
    let host_hash = inspection::executable(&host)?;
    *step = "managed_browser_unverified";
    let browser = checkout
        .map(|root| managed::Package::source(root, &parent))
        .transpose()?;
    *step = "desktop_driver_unverified";
    let driver = driver
        .map(|path| desktop_driver::Package::source(path, &parent))
        .transpose()?;
    *step = "staging_failed";
    let mut builder = tempfile::Builder::new();
    builder.prefix(".variant1-stage-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let staging = builder.tempdir_in(&parent)?;
    let (root, ui) = layout(staging.path(), version)?;
    let bin = root.join("bin");
    fs::create_dir(&bin)?;
    let name = |id: &str| format!("variant1-{id}{}", env::consts::EXE_SUFFIX);
    let installed = bin.join(name("host"));
    copy(&host, &installed, MAX_FILE)?;
    copy(&desktop, &ui.join(name("desktop")), MAX_FILE)?;
    copy(&worker, &bin.join(name("worker")), MAX_FILE)?;
    let metadata = "variant1-worker.json";
    copy(&source_bin.join(metadata), &bin.join(metadata), 16384)?;
    payload(&internal, &bin.join("_internal"), entries)?;
    let expected_browser = browser.map(|files| files.install(&root)).transpose()?;
    let expected_driver = driver.map(|files| files.install(&bin)).transpose()?;
    let mut report = inspection::inspect_at(&installed, Some(&ui_hash), step)?;
    ensure!(
        report["host_sha256"] == host_hash
            && report["worker_sha256"] == proof.worker
            && report["runtime_sha256"] == proof.runtime
            && report["managed_browser_sha256"].as_str() == expected_browser.as_deref()
            && report["desktop_driver_sha256"].as_str() == expected_driver.as_deref(),
        "payload changed during staging"
    );
    *step = "inventory_unverified";
    report["tree_sha256"] = manifest::Contents::installation_digest(staging.path())?.into();
    *step = "publication_failed";
    variant1_workbench_files::rename(staging.path(), &dest)?;
    let _ = staging.keep();
    report["schema"] = FORMAT.into();
    report["status"] = "staged".into();
    Ok(report)
}

pub(crate) fn command(args: &[OsString]) -> i32 {
    let [ui, desktop, runtime, worker, output, out, extra @ ..] = args else {
        return 2;
    };
    let (mut checkout, mut driver) = (None, None);
    for option in extra.chunks(2) {
        match option {
            [flag, path] if flag == "--managed-browser-from" && checkout.is_none() => {
                checkout = Some(Path::new(path))
            }
            [flag, path] if flag == "--desktop-driver-from" && driver.is_none() => {
                driver = Some(Path::new(path))
            }
            _ => return 2,
        }
    }
    let (desktop, worker, out) = (Path::new(desktop), Path::new(worker), Path::new(out));
    if ui != "--desktop"
        || runtime != "--worker"
        || output != "--out"
        || ![desktop, worker, out]
            .into_iter()
            .chain(checkout)
            .chain(driver)
            .all(|p| {
                p.is_absolute() && !p.components().any(|c| c == std::path::Component::ParentDir)
            })
        || cfg!(target_os = "macos") && out.extension() != Some(OsStr::new("app"))
    {
        return 2;
    }
    let mut step = "destination_unavailable";
    let result = stage(desktop, worker, out, checkout, driver, &mut step);
    let code = i32::from(result.is_err());
    let report =
        result.unwrap_or_else(|_| json!({"schema":FORMAT,"status":"blocked","reason":step}));
    println!("{report}");
    code
}
