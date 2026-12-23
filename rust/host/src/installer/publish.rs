use super::{
    extract::{binary, Bundle, Files},
    tag, verify, Plan, Progress,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use variant1_runtime::artifacts::files::{Directory, Stage};

pub struct Installed {
    binary: PathBuf,
    folder: PathBuf,
    manifest: Value,
    files: Files,
}

impl Installed {
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    pub fn description(&self) -> Value {
        let mut result = self.manifest.clone();
        result["binary"] = json!(self.binary);
        result["folder"] = json!(self.folder);
        result
    }

    pub fn validate(&self, cancelled: &dyn Fn() -> bool) -> Result<()> {
        let root = Directory::open(&self.folder, false)?;
        verify::tree(&root, &self.files, true, cancelled)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                self.binary.symlink_metadata()?.permissions().mode() & 0o100 != 0,
                "runtime is not executable"
            );
        }
        let mut bytes = Vec::new();
        let mut file = root.read("manifest.json")?.take(128 * 1024 + 1);
        file.read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 128 * 1024 && serde_json::from_slice::<Value>(&bytes)? == self.manifest,
            "runtime manifest changed"
        );
        Ok(())
    }
}

pub(super) fn install(
    base: &Directory,
    plan: &Plan,
    archives: Vec<File>,
    progress: &Progress,
    probe: impl Fn(&Path, &dyn Fn() -> bool) -> Result<String>,
) -> Result<Installed> {
    ensure!(
        archives.len() == plan.assets.len(),
        "missing release assets"
    );
    progress.report("Unpacking runtime", progress.total)?;
    let staging = base.child(".staging", true)?;
    let scratch = tempfile::Builder::new()
        .prefix("install-")
        .tempdir_in(&staging.path)?;
    let cancelled = || progress.cancel.is_cancelled();
    let root = Directory::open(scratch.path(), false)?;
    let mut bundle = Bundle::new(&root, &cancelled);
    let mut pins = BTreeMap::new();
    for (asset, archive) in plan.assets.iter().zip(archives) {
        bundle.unpack(asset, archive)?;
        pins.insert(&asset.name, &asset.hash);
    }
    let files = bundle.finish()?;
    let relative = binary(&files)?;
    progress.report("Verifying llama-server", progress.total)?;
    verify::tree(&root, &files, false, &cancelled)?;
    progress.check()?;
    let version = probe(&root.path.join(&relative), &cancelled)?;
    let manifest =
        json!({"tag":tag(),"backend":plan.backend(),"assets":pins,"verified_version":version});
    let mut stage = Stage::new(&root)?;
    stage
        .writer()
        .write_all(&serde_json::to_vec_pretty(&manifest)?)?;
    stage.writer().sync_all()?;
    stage.publish(&root, "manifest.json".as_ref(), false)?;
    let mut installed = Installed {
        binary: root.path.join(&relative),
        folder: root.path.clone(),
        manifest,
        files,
    };
    installed.validate(&cancelled)?;
    drop(root);
    progress.report("Publishing runtime", progress.total)?;
    let parent = base.child(tag(), true)?;
    for index in 0..16 {
        let leaf = if index == 0 {
            plan.backend().to_owned()
        } else {
            format!("{}-repair-{index}", plan.backend())
        };
        installed.folder = parent.path.join(&leaf);
        installed.binary = installed.folder.join(&relative);
        progress.check()?;
        match installed.folder.symlink_metadata() {
            Ok(entry) => {
                ensure!(entry.is_dir(), "unexpected runtime destination");
                parent.child(&leaf, false)?;
                if installed.validate(&cancelled).is_ok() {
                    return Ok(installed);
                }
                progress.check()?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                variant1_workbench_files::rename(scratch.path(), &installed.folder)
                    .context("runtime publication failed")?;
                let _ = scratch.keep();
                #[cfg(unix)]
                File::open(&parent.path)?.sync_all()?;
                installed.validate(&cancelled)?;
                return Ok(installed);
            }
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("too many prior repairs")
}
