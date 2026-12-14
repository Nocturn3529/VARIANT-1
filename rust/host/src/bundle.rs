mod desktop_driver;
pub(crate) mod inspection;
mod managed;
mod manifest;
pub(crate) mod record;
pub(crate) mod stage;

use anyhow::{ensure, Context, Result};
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

fn entry(path: &Path, directory: bool, executable: bool) -> Result<()> {
    let info = fs::symlink_metadata(path).context("missing installed component")?;
    ensure!(
        if directory {
            info.is_dir()
        } else {
            info.is_file()
        } && path.canonicalize()? == path,
        "invalid installed component"
    );
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            info.permissions().mode() & 0o111 != 0,
            "component is not executable"
        );
    }
    #[cfg(not(unix))]
    let _ = executable;
    Ok(())
}

pub fn worker(root: &Path, profile: &Path, record: &Path, version: &str) -> Result<PathBuf> {
    let installation = if cfg!(target_os = "macos") && root.ends_with("Contents/Resources") {
        root.parent()
            .and_then(Path::parent)
            .context("invalid app root")?
    } else {
        root
    };
    ensure!(
        profile.is_absolute() && profile.is_dir(),
        "missing profile directory"
    );
    let data = profile.canonicalize()?;
    ensure!(
        !data.starts_with(installation) && !installation.starts_with(&data),
        "profile and installation must be separate"
    );
    ensure!(
        record
            .file_name()
            .is_some_and(|name| name == "backend.json")
            && record
                .parent()
                .context("missing record directory")?
                .canonicalize()?
                == data,
        "packaged host record must belong to the profile"
    );
    let (worker, _) = installed(root, version, &env::current_exe()?.canonicalize()?)?;
    ensure!(
        profile.symlink_metadata()?.is_dir(),
        "invalid profile directory"
    );
    crate::native::Native::check_installed_worker(&data)?;
    Ok(worker)
}

fn installed(
    root: &Path,
    version: &str,
    expected_host: &Path,
) -> Result<(PathBuf, manifest::Verified)> {
    let bin = root.join("bin");
    entry(&bin, true, false)?;
    entry(&root.join("config"), true, false)?;
    entry(&bin.join("_internal"), true, false)?;
    let metadata = root.join("package.json");
    entry(&metadata, false, false)?;
    let mut bytes = Vec::new();
    fs::File::open(metadata)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 1024 * 1024, "invalid application metadata");
    let metadata = variant1_kernel_supervisor::bridge::parse_payload(&bytes)?;
    ensure!(
        metadata["version"] == version,
        "application and host versions differ"
    );
    let executable = |name: &str| bin.join(format!("variant1-{name}{}", env::consts::EXE_SUFFIX));
    let host = executable("host");
    let worker = executable("worker");
    entry(&host, false, true)?;
    entry(&worker, false, true)?;
    ensure!(expected_host == host, "unexpected installed host");
    let summary = manifest::verify(&bin, &worker, version)?;
    Ok((worker, summary))
}
