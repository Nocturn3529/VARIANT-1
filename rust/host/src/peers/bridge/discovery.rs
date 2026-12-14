use super::{failure, parse_payload};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process,
};
use variant1_runtime::identity::birth;
use zeroize::Zeroizing;

const SCHEMA: &str = "variant1.peer-service.v1";
const RECORD_LIMIT: u64 = 8192;

pub(super) fn random<const N: usize>() -> Result<String> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("peer randomness unavailable"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn hexadecimal(s: &str, length: usize) -> bool {
    s.len() == length
        && s.bytes()
            .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
}

pub(super) fn profile_id(profile: &Path) -> Result<String> {
    let root = profile.canonicalize()?;
    let root = root.to_str().context("invalid peer profile")?;
    #[cfg(windows)]
    let root = match root.strip_prefix(r"\\?\UNC\") {
        Some(unc) => format!(r"\\{unc}"),
        None => root.strip_prefix(r"\\?\").unwrap_or(root).to_string(),
    }
    .replace('/', r"\")
    .to_lowercase();
    Ok(format!("{:x}", Sha256::digest(root.as_bytes()))[..32].into())
}

fn permitted(metadata: &fs::Metadata, directory: bool) -> bool {
    if !(if directory {
        metadata.is_dir()
    } else {
        metadata.is_file()
    }) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o022 != 0
            || (!directory && metadata.nlink() != 1)
        {
            return false;
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    true
}

fn scoped(root: &Path, profile: &str, create: bool) -> Result<PathBuf> {
    ensure!(
        root.is_absolute() && hexadecimal(profile, 32),
        "invalid peer directory"
    );
    let dir = root.join(profile);
    for path in [root, dir.as_path()] {
        if create {
            #[cfg(unix)]
            let result = {
                use std::os::unix::fs::DirBuilderExt;
                DirBuilder::new().mode(0o700).create(path)
            };
            #[cfg(not(unix))]
            let result = DirBuilder::new().create(path);
            match result {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        ensure!(
            permitted(&fs::symlink_metadata(path)?, true),
            "unsafe peer directory"
        );
    }
    Ok(dir)
}

fn read(path: &Path) -> Result<Vec<u8>> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x00200000);
    }
    let file = opts.open(path)?;
    ensure!(permitted(&file.metadata()?, false), "unsafe peer record");
    let mut bytes = Vec::new();
    file.take(RECORD_LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= RECORD_LIMIT as usize,
        "oversized peer record"
    );
    Ok(bytes)
}

pub(super) struct Publication {
    pub root: PathBuf,
    pub profile: String,
    pub instance: String,
    pub token: Zeroizing<String>,
    path: PathBuf,
    digest: [u8; 32],
}

impl Publication {
    pub fn new(profile: &Path, root: &Path, port: u16) -> Result<Self> {
        ensure!(port > 0 && profile.is_absolute(), "invalid bridge owner");
        let profile = profile_id(profile)?;
        let dir = scoped(root, &profile, true)?;
        let instance = random::<16>()?;
        let token = Zeroizing::new(random::<24>()?);
        let path = dir.join(format!("{instance}.json"));
        let id = process::id();
        let bytes = Zeroizing::new(serde_json::to_vec(&json!({
            "schema":SCHEMA,"profile_id":profile,"instance_id":instance,"pid":id,
            "process_started_at":birth(id)?,"url":format!("http://127.0.0.1:{port}/peers/bridge"),
            "token":token.as_str()
        }))?);
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(&path)?;
        let published = Self {
            root: root.to_owned(),
            profile,
            instance,
            token,
            path,
            digest: Sha256::digest(&bytes).into(),
        };
        ensure!(published.valid(), "unsafe peer publication");
        Ok(published)
    }

    pub fn valid(&self) -> bool {
        scoped(&self.root, &self.profile, false).is_ok()
            && read(&self.path)
                .is_ok_and(|bytes| <[u8; 32]>::from(Sha256::digest(bytes)) == self.digest)
    }

    pub fn remove(&self) {
        if self.valid() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl Drop for Publication {
    fn drop(&mut self) {
        self.remove();
    }
}

pub(super) struct Descriptor {
    pub instance: String,
    pub url: String,
    pub token: Zeroizing<String>,
}

fn descriptor(path: &Path, profile: &str) -> Option<Descriptor> {
    let row: Value = parse_payload(&read(path).ok()?).ok()?;
    let instance = row["instance_id"].as_str()?;
    let token = row["token"].as_str()?;
    let url = row["url"].as_str()?;
    let port = url
        .strip_prefix("http://127.0.0.1:")?
        .strip_suffix("/peers/bridge")?
        .parse::<u16>()
        .ok()?;
    let pid = u32::try_from(row["pid"].as_u64()?).ok()?;
    if row["schema"] != SCHEMA
        || row["profile_id"] != profile
        || !hexadecimal(instance, 32)
        || path.file_stem()?.to_str()? != instance
        || !hexadecimal(token, 48)
        || port == 0
        || url != format!("http://127.0.0.1:{port}/peers/bridge")
        || pid <= 1
        || (birth(pid).ok()? - row["process_started_at"].as_f64()?).abs() >= 0.01
    {
        return None;
    }
    Some(Descriptor {
        instance: instance.to_owned(),
        url: url.to_owned(),
        token: Zeroizing::new(token.to_owned()),
    })
}

pub(super) fn resolve(profile: &str, root: Option<&Path>) -> Result<Descriptor> {
    if !hexadecimal(profile, 32) {
        return Err(failure(
            "profile_invalid",
            "The peer bridge profile is invalid.",
        ));
    }
    let offline = || {
        failure(
            "service_offline",
            "VARIANT-1's peer service is offline. The peer tools remain installed.",
        )
    };
    let ambiguous = || {
        failure("service_ambiguous","More than one VARIANT-1 instance owns this profile. Choose one instance before sending.")
    };
    let dir = scoped(root.ok_or_else(offline)?, profile, false).map_err(|_| offline())?;
    let mut result = None;
    for (count, entry) in fs::read_dir(dir).map_err(|_| offline())?.enumerate() {
        if count >= 1024 {
            return Err(ambiguous());
        }
        let path = entry.map_err(|_| offline())?.path();
        if path.extension().is_some_and(|e| e == "json") {
            if let Some(valid) = descriptor(&path, profile) {
                if result.is_some() {
                    return Err(ambiguous());
                }
                result = Some(valid);
            }
        }
    }
    result.ok_or_else(offline)
}
