use super::{catalog, library, Directory, Stage, Stamp, Store};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub(in crate::models::local::hub) fn prepare(
    base: &Path,
    parts: &[catalog::Part],
) -> Result<Value> {
    let mut files = json!({});
    for part in parts {
        let mut dir = Directory::open(base, false)?;
        let mut parts = part.path.split('/');
        let leaf = parts.next_back().context("missing part")?;
        for name in parts {
            dir = dir.child(name, true)?;
        }
        Stage::new(&dir)?.publish(&dir, leaf.as_ref(), false)?;
        let id = library::staging_id(&dir.read(leaf)?, &part.path)?;
        files[&part.path] = json!({"id":id,"bytes":part.bytes});
    }
    Ok(
        json!({"name":base.file_name().and_then(|s|s.to_str()).context("invalid staging directory")?,"files":files}),
    )
}

pub(in crate::models::local::hub) fn writer(
    base: &Path,
    name: &str,
    expected: &str,
) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let path = base.join(name);
    Stamp::file(&path)?;
    let file = options.open(&path)?;
    ensure!(
        file.metadata()?.len() == 0 && library::staging_id(&file, name)? == expected,
        "staged part replaced"
    );
    Ok(file)
}

struct StageFiles {
    base: PathBuf,
    files: BTreeMap<String, Stamp>,
    folders: BTreeSet<PathBuf>,
}

impl Store {
    fn check_stage(&self, job: &Value, complete: bool) -> Result<Option<StageFiles>> {
        let Some(record) = job.get("native_stage") else {
            return Ok(None);
        };
        let name = record["name"].as_str().context("missing staging name")?;
        ensure!(
            name.strip_prefix("transfer-").is_some_and(|r| r.len() >= 6
                && r.len() <= 64
                && r.bytes().all(|b| b.is_ascii_alphanumeric())),
            "invalid staging name"
        );
        let paths = catalog::selection(&job["paths"])?;
        ensure!(
            job["target"]
                == library::download_id(
                    job["repo"].as_str().context("missing source")?,
                    job["revision"].as_str().context("missing revision")?,
                    &paths
                )
                && record["files"]
                    .as_object()
                    .is_some_and(|m| m.len() == paths.len()),
            "invalid staged file set"
        );
        let base = self.0.join(".downloads").join(name);
        if let Err(e) = base.symlink_metadata() {
            if e.kind() == ErrorKind::NotFound {
                return Ok(None);
            }
            return Err(e.into());
        }
        let base = Directory::open(&base, false)?.path;
        let mut folders = BTreeSet::new();
        for path in &paths {
            ensure!(
                record["files"][path]["id"].is_string(),
                "missing transfer receipt"
            );
            folders.extend(Path::new(path).ancestors().skip(1).map(Path::to_owned));
        }
        let mut scan = vec![base.clone()];
        let mut files = BTreeMap::new();
        while let Some(path) = scan.pop() {
            let current = Directory::open(&path, false)?;
            for entry in fs::read_dir(&current.path)? {
                let entry = entry?;
                let file = entry.path();
                let relative = file.strip_prefix(&base)?;
                if folders.contains(relative) {
                    scan.push(file);
                    continue;
                }
                let key = relative
                    .to_str()
                    .context("invalid filename")?
                    .replace(std::path::MAIN_SEPARATOR, "/");
                let item = &record["files"][&key];
                let expected = item["bytes"].as_u64().context("unexpected staged file")?;
                let stamp = Stamp::file(&file)?;
                let fd = current.read(entry.file_name())?;
                let bytes = fd.metadata()?.len();
                ensure!(
                    bytes <= expected
                        && (!complete || bytes == expected)
                        && item["id"] == library::staging_id(&fd, &key)?
                        && stamp == Stamp::file(&file)?,
                    "staged file changed"
                );
                files.insert(key, stamp);
            }
        }
        ensure!(
            !complete || files.len() == paths.len(),
            "staged model incomplete"
        );
        Ok(Some(StageFiles {
            base,
            files,
            folders,
        }))
    }

    pub(in crate::models::local::hub) fn finish_stage(
        &self,
        job: &Value,
        files: BTreeMap<String, Stamp>,
    ) -> Result<()> {
        let staged = self
            .check_stage(job, true)?
            .context("missing staged model")?;
        ensure!(files == staged.files, "finished file changed");
        self.publish_directory(
            &staged.base,
            job["target"].as_str().context("missing target")?,
            &super::super::history::manifest(job),
        )
    }

    pub(in crate::models::local::hub) fn discard_stage(&self, job: &Value) -> Result<()> {
        let Some(staged) = self.check_stage(job, false)? else {
            return Ok(());
        };
        for (name, stamp) in staged.files {
            let path = staged.base.join(name);
            ensure!(Stamp::file(&path)? == stamp, "staged file changed");
            fs::remove_file(path)?;
        }
        for folder in staged.folders.into_iter().rev() {
            let dir = staged.base.join(folder);
            match dir.symlink_metadata() {
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                other => {
                    other?;
                }
            }
            Directory::open(&dir, false)?;
            fs::remove_dir(dir)?;
        }
        Ok(())
    }
}
