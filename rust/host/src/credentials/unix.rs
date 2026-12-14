use super::{CredentialError, Result};
use fernet::Fernet;
use sha2::{Digest, Sha256};
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use zeroize::Zeroizing;

const UNTRUSTED: CredentialError = CredentialError::Unavailable;

static SELECTED: Mutex<Vec<Weak<Key>>> = Mutex::new(Vec::new());

struct Key {
    path: PathBuf,
    binding: [u8; 32],
}

pub(super) struct Backend(Arc<Key>);

fn validate_dir(handle: &File, uid: u32) -> Result<()> {
    let info = handle.metadata().map_err(|_| UNTRUSTED)?;
    let sticky_root = info.uid() == 0 && info.mode() & 0o1000 != 0;
    if !info.is_dir()
        || (info.uid() != uid && info.uid() != 0)
        || (info.mode() & 0o022 != 0 && !sticky_root)
    {
        return Err(UNTRUSTED);
    }
    Ok(())
}

fn child(parent: &File, name: &OsStr, flags: libc::c_int) -> Result<File> {
    let name = CString::new(name.as_bytes()).map_err(|_| UNTRUSTED)?;
    let flags = flags | libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(UNTRUSTED);
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(super) fn read_private(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let name = path.file_name().ok_or(UNTRUSTED)?;
    let real = path
        .parent()
        .ok_or(UNTRUSTED)?
        .canonicalize()
        .map_err(|_| UNTRUSTED)?;
    let uid = unsafe { libc::getuid() };
    let mut parent = File::open("/").map_err(|_| UNTRUSTED)?;
    validate_dir(&parent, uid)?;
    for component in real.components() {
        if let Component::Normal(part) = component {
            parent = child(&parent, part, libc::O_DIRECTORY)?;
            validate_dir(&parent, uid)?;
        }
    }
    let mut file = child(&parent, name, 0)?;
    let validate = |f: &File| -> Result<_> {
        let info = f.metadata().map_err(|_| UNTRUSTED)?;
        if !info.is_file()
            || info.uid() != uid
            || info.nlink() != 1
            || info.mode() & 0o077 != 0
            || !(1..=4096).contains(&info.len())
        {
            return Err(UNTRUSTED);
        }
        Ok((info.len() as usize, info.ctime(), info.ctime_nsec()))
    };
    let before = validate(&file)?;
    let mut bytes = Zeroizing::new(vec![0; before.0]);
    file.read_exact(&mut bytes).map_err(|_| UNTRUSTED)?;
    if validate(&file)? != before {
        return Err(UNTRUSTED);
    }
    Ok(bytes)
}

fn load(path: &Path) -> Result<(Fernet, [u8; 32])> {
    let data = read_private(path)?;
    let key = std::str::from_utf8(data.trim_ascii()).map_err(|_| UNTRUSTED)?;
    Ok((
        Fernet::new(key).ok_or(UNTRUSTED)?,
        Sha256::digest(data.as_slice()).into(),
    ))
}

impl Backend {
    pub(super) fn open(path: &Path) -> Result<Self> {
        Self::select(path, false)
    }

    pub(super) fn select(path: &Path, pin: bool) -> Result<Self> {
        if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
            return Err(UNTRUSTED);
        }
        let (_, binding) = load(path)?;
        let mut selected = SELECTED.lock().map_err(|_| UNTRUSTED)?;
        selected.retain(|p| p.strong_count() != 0);
        if let Some(key) = selected
            .iter()
            .filter_map(Weak::upgrade)
            .find(|k| k.path == path)
        {
            if binding != key.binding {
                return Err(UNTRUSTED);
            }
            return Ok(Self(key));
        }
        let key = Arc::new(Key {
            path: path.to_owned(),
            binding,
        });
        if pin {
            selected.push(Arc::downgrade(&key));
        }
        Ok(Self(key))
    }

    fn current(&self) -> Result<Fernet> {
        let (key, binding) = load(&self.0.path)?;
        if binding != self.0.binding {
            return Err(UNTRUSTED);
        }
        Ok(key)
    }

    pub(super) fn seal(&self, bytes: &[u8]) -> Result<String> {
        Ok(format!("fernet:{}", self.current()?.encrypt(bytes)))
    }

    pub(super) fn unseal(&self, token: &str) -> Result<Zeroizing<Vec<u8>>> {
        let token = token
            .strip_prefix("fernet:")
            .ok_or(CredentialError::InvalidToken)?;
        self.current()?
            .decrypt(token)
            .map(Zeroizing::new)
            .map_err(|_| CredentialError::InvalidToken)
    }
}
