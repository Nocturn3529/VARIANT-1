use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path};
use variant1_runtime::artifacts::files::Directory;

const MAX_MANIFEST: u64 = 16 * 1024;
const MAX_RUNTIME: u64 = 2 * 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 65536;
const CONTRACT: &str = env!("VARIANT1_WORKER_CONTRACT");
const PLATFORM: &str = if cfg!(target_os = "macos") {
    "darwin"
} else if cfg!(windows) {
    "win32"
} else {
    std::env::consts::OS
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: String,
    platform: String,
    arch: String,
    version: String,
    python: String,
    protocol: String,
    roles: [String; 5],
    profiles: [String; 2],
    contract_sha256: String,
    executable_sha256: String,
    runtime_sha256: String,
    entries: usize,
    bytes: u64,
}

impl Manifest {
    fn load(bin: &Directory, version: &str) -> Result<Self> {
        let mut data = Vec::new();
        bin.read("variant1-worker.json")?
            .take(MAX_MANIFEST + 1)
            .read_to_end(&mut data)?;
        ensure!(
            data.len() as u64 <= MAX_MANIFEST,
            "oversized worker manifest"
        );
        let info: Self = serde_json::from_slice(&data)?;
        ensure!(
            info.schema == "variant1.worker-bundle.v1"
                && info.platform == PLATFORM
                && info.arch == std::env::consts::ARCH
                && info.version == version
                && info.python == "3.13.15"
                && info.protocol == "variant1.repl-protocol.v1"
                && info.roles == ["repl", "mutation", "extension", "install", "speech"]
                && info.profiles == ["core.v1", "data.v1"]
                && info.contract_sha256 == CONTRACT
                && (1..=MAX_ENTRIES).contains(&info.entries)
                && (1..=MAX_RUNTIME).contains(&info.bytes),
            "incompatible worker manifest"
        );
        Ok(info)
    }
}

pub(super) fn hash_file(mut file: File, limit: u64, buffer: &mut [u8]) -> Result<(String, u64)> {
    let before = file.metadata()?;
    let size = before.len();
    ensure!(size <= limit, "unexpected worker payload size");
    let mut hash = Sha256::new();
    let mut total = 0;
    loop {
        let n = file.read(buffer)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        ensure!(total <= size, "worker file changed");
        hash.update(&buffer[..n]);
    }
    let after = file.metadata()?;
    ensure!(
        total == size && size == after.len() && before.modified()? == after.modified()?,
        "worker file changed"
    );
    Ok((format!("{:x}", hash.finalize()), total))
}

fn link(root: &Path, path: &Path, mut depth: usize) -> Result<String> {
    let target = fs::read_link(path)?;
    for part in target.components() {
        match part {
            Component::ParentDir if depth > 0 => depth -= 1,
            Component::CurDir => (),
            Component::Normal(_) => depth += 1,
            _ => anyhow::bail!("invalid worker link"),
        }
    }
    let target = target.to_str().context("invalid worker link")?;
    #[cfg(windows)]
    let target = target.replace('\\', "/");
    ensure!(
        !target.contains('\\')
            && !target.contains(':')
            && target.len() <= 4096
            && path.canonicalize()?.starts_with(root),
        "worker link escapes bundle"
    );
    Ok(target.to_string())
}

pub(super) type Payload = BTreeMap<String, (u8, String)>;

#[derive(Default)]
pub(super) struct Contents {
    pub rows: Payload,
    pub bytes: u64,
}

#[derive(Clone, Copy)]
struct Limits {
    bytes: u64,
    entries: usize,
    depth: usize,
}

impl Contents {
    pub(super) fn scan(root: &Path) -> Result<Self> {
        Self::scan_with(
            root,
            Limits {
                bytes: MAX_RUNTIME,
                entries: MAX_ENTRIES,
                depth: 64,
            },
        )
    }

    pub(super) fn installation_digest(root: &Path) -> Result<String> {
        let limits = Limits {
            bytes: 8 * MAX_RUNTIME,
            entries: 8 * MAX_ENTRIES,
            depth: 80,
        };
        Ok(Self::scan_with(root, limits)?.digest())
    }

    fn scan_with(root: &Path, limits: Limits) -> Result<Self> {
        let dir = Directory::open(root, false)?;
        let mut contents = Self::default();
        contents.visit(&dir, &dir.path, 0, limits, &mut [0; 65536])?;
        Ok(contents)
    }

    fn visit(
        &mut self,
        dir: &Directory,
        root: &Path,
        depth: usize,
        limits: Limits,
        buffer: &mut [u8],
    ) -> Result<()> {
        ensure!(depth <= limits.depth, "excessive directory depth");
        for item in fs::read_dir(&dir.path)? {
            let item = item?;
            let path = item.path();
            let name = item.file_name();
            let relative = path
                .strip_prefix(root)?
                .to_str()
                .context("invalid worker path")?;
            #[cfg(windows)]
            let relative = relative.replace('\\', "/");
            ensure!(
                !relative.contains('\\')
                    && relative.len() <= 4096
                    && self.rows.len() < limits.entries,
                "unexpected worker runtime entry"
            );
            let meta = fs::symlink_metadata(&path)?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    meta.is_symlink() || meta.file_attributes() & 0x400 == 0,
                    "unexpected worker reparse point"
                );
            }
            let row = if meta.is_symlink() {
                (b'l', link(root, &path, depth)?)
            } else if meta.is_dir() {
                (b'd', String::new())
            } else {
                ensure!(meta.is_file(), "unsupported worker entry");
                let remaining = limits.bytes - self.bytes;
                let (hash, size) = hash_file(dir.read(&name)?, remaining, buffer)?;
                self.bytes += size;
                (b'f', hash)
            };
            ensure!(
                self.rows.insert(relative.to_string(), row).is_none(),
                "duplicate worker path"
            );
            if meta.is_dir() {
                self.visit(&dir.child(&name, false)?, root, depth + 1, limits, buffer)?;
            }
        }
        Ok(())
    }

    pub(super) fn digest(&self) -> String {
        let mut hash = Sha256::new();
        for (name, (kind, value)) in &self.rows {
            hash.update([*kind, 0]);
            hash.update(name.as_bytes());
            hash.update([0]);
            hash.update(value.as_bytes());
            hash.update([0]);
        }
        format!("{:x}", hash.finalize())
    }
}

pub(super) struct Verified {
    pub worker: String,
    pub runtime: String,
}

pub(super) fn verify(bin: &Path, worker: &Path, version: &str) -> Result<Verified> {
    Ok(inventory(bin, worker, version)?.0)
}

pub(super) fn inventory(bin: &Path, worker: &Path, version: &str) -> Result<(Verified, Payload)> {
    let bin = Directory::open(bin, false)?;
    let expected = Manifest::load(&bin, version).context("invalid installed worker manifest")?;
    let mut buffer = vec![0; 128 * 1024];
    let executable = bin.read(worker.file_name().context("missing worker name")?)?;
    let (digest, size) = hash_file(executable, MAX_RUNTIME, &mut buffer)?;
    ensure!(
        size > 0 && expected.executable_sha256 == digest,
        "installed worker executable mismatch"
    );
    let runtime = bin.child("_internal", false)?;
    let mut got = Contents::default();
    let limits = Limits {
        bytes: expected.bytes,
        entries: expected.entries,
        depth: 64,
    };
    got.visit(&runtime, &runtime.path, 0, limits, &mut buffer)
        .context("invalid installed worker runtime")?;
    ensure!(
        expected.entries == got.rows.len()
            && expected.bytes == got.bytes
            && expected.runtime_sha256 == got.digest(),
        "installed worker runtime mismatch"
    );
    Ok((
        Verified {
            worker: expected.executable_sha256,
            runtime: expected.runtime_sha256,
        },
        got.rows,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn manifest_binds_the_exact_build_and_sorted_utf8_payload() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let bin = temp.path().canonicalize()?;
        let worker = bin.join("worker");
        fs::write(&worker, b"synthetic")?;
        let root = bin.join("_internal");
        fs::create_dir_all(root.join("text"))?;
        fs::write(root.join("text/東京"), b"one")?;
        fs::write(root.join("text.md"), b"two")?;
        let info = json!({
            "schema":"variant1.worker-bundle.v1","version":"test",
            "python":"3.13.15","platform":PLATFORM,"arch":std::env::consts::ARCH,
            "protocol":"variant1.repl-protocol.v1",
            "roles":["repl","mutation","extension","install","speech"],
            "profiles":["core.v1","data.v1"],
            "contract_sha256":CONTRACT,
            "executable_sha256":format!("{:x}",Sha256::digest(b"synthetic")),
            "runtime_sha256":"cf7118f32112cfd5487b693f8d0502b4375421ca1087cf64432cbad1f221d163",
            "entries":3,"bytes":6
        });
        let path = bin.join("variant1-worker.json");
        fs::write(&path, serde_json::to_vec(&info)?)?;
        verify(&bin, &worker, "test")?;
        assert!(verify(&bin, &worker, "stale").is_err());
        fs::write(root.join("text/東京"), b"eno")?;
        assert!(verify(&bin, &worker, "test").is_err());
        fs::write(root.join("text/東京"), b"one")?;
        for (key, value) in [
            ("bytes", json!(5)),
            ("entries", json!(4)),
            ("contract_sha256", json!("stale")),
            ("extra", json!(true)),
        ] {
            let mut changed = info.clone();
            changed[key] = value;
            fs::write(&path, serde_json::to_vec(&changed)?)?;
            assert!(verify(&bin, &worker, "test").is_err());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn only_contained_relative_links_are_part_of_the_worker() -> Result<()> {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let root = base.join("payload");
        fs::create_dir_all(root.join("sub"))?;
        fs::write(root.join("lib"), b"lib")?;
        fs::write(base.join("external"), b"external")?;
        let alias = root.join("sub/alias");
        symlink("../lib", &alias)?;
        assert_eq!(link(&root, &alias, 1)?, "../lib");
        for target in [
            root.join("lib"),
            "../../payload/lib".into(),
            "../../external".into(),
            "missing".into(),
            "alias".into(),
        ] {
            fs::remove_file(&alias)?;
            symlink(&target, &alias)?;
            assert!(link(&root, &alias, 1).is_err());
        }
        Ok(())
    }
}
