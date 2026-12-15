mod access;
use super::catalog::document;
pub(super) use access::Access;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    env, fs,
    io::{ErrorKind, Write},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;
use variant1_host::credentials::CredentialStore;
use zeroize::Zeroizing;

const DEFAULTS: &[(&str, &[u8])] = &[
    (
        "llm_config.json",
        include_bytes!("../../../../config/llm_config.default.json"),
    ),
    (
        "tools.json",
        include_bytes!("../../../../config/tools.default.json"),
    ),
    (
        "messaging.json",
        include_bytes!("../../../../config/messaging.default.json"),
    ),
];
const KEY: &str = "private/secretstore.key";
const BAD_PATH: &str = "invalid native profile entry";
const LOCKED: &str = "native credential key unavailable";
const RESTORE: &str = "restore the existing native credential key";

pub(super) struct Credentials {
    pub(super) models: Option<PathBuf>,
    pub(super) services: Option<PathBuf>,
}

fn entry(path: &Path) -> Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(metadata) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(metadata.file_attributes() & 0x400 == 0, BAD_PATH);
            }
            ensure!(!metadata.is_symlink(), BAD_PATH);
            Ok(Some(metadata))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn file_exists(path: &Path) -> Result<bool> {
    let Some(info) = entry(path)? else {
        return Ok(false);
    };
    ensure!(info.is_file(), BAD_PATH);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(info.nlink() == 1, BAD_PATH);
    }
    Ok(true)
}

#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct ProfilePermissions;

#[cfg(unix)]
impl std::fmt::Display for ProfilePermissions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{BAD_PATH}. Check the owner and write permissions of the profile and config directories.")
    }
}

#[cfg(unix)]
impl super::Native {
    pub(crate) fn directory_permissions(info: &fs::Metadata, private: bool) -> bool {
        use std::os::unix::fs::MetadataExt;
        let mask = if private { 0o077 } else { 0o022 };
        info.uid() == unsafe { libc::getuid() } && info.mode() & mask == 0
    }
}

fn directory(path: &Path, create: bool, private: bool) -> Result<()> {
    if create {
        #[cfg(unix)]
        let result = {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(path)
        };
        #[cfg(not(unix))]
        let result = fs::create_dir(path);
        if let Err(error) = result {
            ensure!(error.kind() == ErrorKind::AlreadyExists, BAD_PATH);
        }
    }
    let info = entry(path)?.context(BAD_PATH)?;
    ensure!(info.is_dir() && path.canonicalize()? == path, BAD_PATH);
    #[cfg(unix)]
    if !super::Native::directory_permissions(&info, private) {
        ensure!(!private, BAD_PATH);
        return Err(anyhow::Error::msg(ProfilePermissions));
    }
    #[cfg(windows)]
    let _ = private;
    Ok(())
}

fn stage(dir: &Path, bytes: &[u8], private: bool) -> Result<NamedTempFile> {
    directory(dir, false, private)?;
    let mut pending = NamedTempFile::new_in(dir)?;
    pending.write_all(bytes)?;
    pending.as_file().sync_all()?;
    Ok(pending)
}

fn publish(path: &Path, pending: NamedTempFile, private: bool) -> Result<bool> {
    let dir = path.parent().context(BAD_PATH)?;
    directory(dir, false, private)?;
    match pending.persist_noclobber(path) {
        Ok(_) => {
            #[cfg(unix)]
            fs::File::open(dir)?.sync_all()?;
            Ok(true)
        }
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists && file_exists(path)? => Ok(false),
        Err(e) => Err(e.error.into()),
    }
}

fn defaults(root: &Path) -> Result<()> {
    let dir = root.join("config");
    directory(&dir, true, false)?;
    let mut missing = Vec::new();
    for &(name, bytes) in DEFAULTS {
        let path = dir.join(name);
        if !file_exists(&path)? {
            missing.push((path, bytes));
        }
    }
    for (path, bytes) in missing {
        publish(&path, stage(&dir, bytes, false)?, false)?;
    }
    Ok(())
}

fn has_secrets(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(s) => !s.is_empty(),
        Value::Object(map) => map.values().any(has_secrets),
        Value::Array(values) => values.iter().any(has_secrets),
        _ => true,
    }
}

fn can_provision(root: &Path, settings: &Value) -> Result<()> {
    let config = root.join("config");
    let cloud = &settings["cloud"];
    ensure!(
        settings.is_object() && (cloud.is_null() || cloud.is_object()),
        RESTORE
    );
    for field in ["keys", "credential_pools", "oauth"] {
        ensure!(!has_secrets(&cloud[field]), RESTORE);
    }
    for name in ["messaging_credentials.json", "connector_auth.json"] {
        ensure!(!file_exists(&config.join(name))?, RESTORE);
    }
    Ok(())
}

fn provision_locked(root: &Path, settings: &Value) -> Result<()> {
    can_provision(root, settings)?;
    let dir = root.join("private");
    let target = root.join(KEY);
    let issued = dir.join("secretstore.issued");
    directory(&dir, true, true)?;
    ensure!(!file_exists(&issued)? && !file_exists(&target)?, RESTORE);
    #[cfg(unix)]
    let material = Zeroizing::new(fernet::Fernet::generate_key());
    #[cfg(windows)]
    let material = Zeroizing::new(String::from("VARIANT-1 DPAPI v1\n"));
    let pending = stage(&dir, material.as_bytes(), true)?;
    CredentialStore::open(pending.path())?;
    ensure!(publish(&issued, stage(&dir, b"1\n", true)?, true)?, RESTORE);
    ensure!(publish(&target, pending, true)?, RESTORE);
    CredentialStore::open(&target)?;
    Ok(())
}

fn provision(root: &Path) -> Result<()> {
    document::inspect(&root.join("config"), |settings| {
        provision_locked(root, settings)
    })
}

fn select(root: &Path, profile: &Path, requested: PathBuf) -> Result<PathBuf> {
    ensure!(
        requested.is_absolute() && !requested.components().any(|c| c == Component::ParentDir),
        LOCKED
    );
    if requested == root.join(KEY) || requested == profile.join(KEY) {
        Ok(root.join(KEY))
    } else {
        ensure!(file_exists(&requested)?, LOCKED);
        CredentialStore::open(&requested)?;
        Ok(requested)
    }
}

fn initialize(
    profile: &Path,
    models: Option<PathBuf>,
    services: Option<PathBuf>,
    create: bool,
) -> Result<Credentials> {
    ensure!(
        profile.is_absolute() && entry(profile)?.is_some_and(|i| i.is_dir()),
        BAD_PATH
    );
    let root = profile.canonicalize()?;
    directory(&root, false, false)?;
    let choose = |path| select(&root, profile, path);
    let selected = Credentials {
        models: models.map(choose).transpose()?,
        services: services.map(choose).transpose()?,
    };
    let key = root.join(KEY);
    let managed =
        selected.models.as_ref() == Some(&key) || selected.services.as_ref() == Some(&key);
    ensure!(
        !create || managed,
        "provisioning requires an explicit native profile key choice"
    );
    let mut generate = false;
    if managed {
        let dir = root.join("private");
        if entry(&dir)?.is_some() {
            directory(&dir, false, true)?;
        }
        if file_exists(&key)? {
            CredentialStore::open(&key)?;
        } else {
            ensure!(create, LOCKED);
            ensure!(!file_exists(&dir.join("secretstore.issued"))?, RESTORE);
            generate = true;
        }
    }
    defaults(&root)?;
    if generate {
        provision(&root)?;
    }
    Ok(selected)
}

pub(super) fn prepare(profile: &Path, trial: bool) -> Result<Credentials> {
    if trial {
        return initialize(profile, None, None, false);
    }
    let create = match env::var_os("VARIANT1_RUST_PROVISION_CREDENTIALS") {
        None => false,
        Some(flag) if flag == "0" => false,
        Some(flag) if flag == "1" => true,
        _ => anyhow::bail!("invalid native credential provisioning selector"),
    };
    initialize(
        profile,
        env::var_os("VARIANT1_RUST_MODEL_CREDENTIALS").map(PathBuf::from),
        env::var_os("VARIANT1_RUST_SERVICE_CREDENTIALS").map(PathBuf::from),
        create,
    )
}

#[cfg(test)]
mod tests;
