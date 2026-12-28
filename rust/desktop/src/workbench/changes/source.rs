use super::{CHANGED, Check, UNAVAILABLE, disk};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

const UNSUPPORTED: &str =
    "This repository layout can’t be reviewed safely. Open a local Git project or linked worktree.";
const REF_LIMIT: u64 = 16 * 1024;
const META_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Stamp {
    pub(super) root: disk::Node,
    admin: disk::Node,
    objects: disk::Node,
    pub branch: String,
    pub head: Option<String>,
    index: Option<[u8; 32]>,
    excludes: Option<[u8; 32]>,
}

pub(super) struct Source {
    pub stamp: Stamp,
    pub common: PathBuf,
    pub objects: PathBuf,
    pub index: Option<Vec<u8>>,
    pub excludes: Option<Vec<u8>>,
}

pub(super) fn read(root: &Path, name: &str, limit: u64) -> Check<Option<Vec<u8>>> {
    match disk::read_regular(root, Path::new(name), limit) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        _ => Err(UNSUPPORTED),
    }
}

fn line(data: Vec<u8>) -> Check<String> {
    let mut text = String::from_utf8(data).map_err(|_| UNSUPPORTED)?;
    if text.ends_with('\n') {
        text.pop();
    }
    if text.is_empty() || !super::plain(&text) {
        return Err(UNSUPPORTED);
    }
    Ok(text)
}

fn field(dir: &Path, name: &str) -> Check<String> {
    line(read(dir, name, REF_LIMIT)?.ok_or(UNSUPPORTED)?)
}

fn layout(root: &Path) -> Check<(PathBuf, PathBuf)> {
    let git = root.join(".git");
    let meta =
        fs::symlink_metadata(&git).map_err(|_| "Open a project with a .git folder at its root.")?;
    if meta.is_dir() {
        return Ok((git.clone(), git));
    }
    if !meta.is_file() {
        return Err(UNSUPPORTED);
    }
    let link = field(root, ".git")?;
    let name = link.strip_prefix("gitdir: ").ok_or(UNSUPPORTED)?;
    #[cfg(windows)]
    let admin = super::windows::absolute(name, UNSUPPORTED)?;
    #[cfg(unix)]
    let admin = root.join(name).canonicalize().map_err(|_| UNSUPPORTED)?;
    let parent = admin
        .parent()
        .filter(|p| p.ends_with("worktrees"))
        .ok_or(UNSUPPORTED)?;
    let common = parent
        .parent()
        .filter(|p| p.ends_with(".git"))
        .ok_or(UNSUPPORTED)?;
    let link = field(&admin, "gitdir")?;
    #[cfg(windows)]
    let back = super::windows::absolute(&link, UNSUPPORTED)?;
    #[cfg(unix)]
    let back = admin.join(link).canonicalize().map_err(|_| UNSUPPORTED)?;
    if field(&admin, "commondir")? != "../.." || back != git {
        return Err(UNSUPPORTED);
    }
    Ok((admin.clone(), common.to_owned()))
}

pub(super) fn oid(value: &str) -> Check<String> {
    if matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(value.to_ascii_lowercase())
    } else {
        Err(UNSUPPORTED)
    }
}

fn reference(admin: &Path, common: &Path) -> Check<(String, Option<String>)> {
    let head = field(admin, "HEAD")?;
    let Some(reference) = head.strip_prefix("ref: ") else {
        let id = oid(&head)?;
        return Ok((format!("Detached · {}", &id[..10]), Some(id)));
    };
    let branch = reference
        .strip_prefix("refs/heads/")
        .filter(|b| super::valid_path(b))
        .ok_or(UNSUPPORTED)?;
    if let Some(data) = read(common, reference, REF_LIMIT)? {
        return Ok((branch.into(), Some(oid(&line(data)?)?)));
    }
    if let Some(data) = read(common, "packed-refs", META_LIMIT)? {
        for row in data.split(|v| *v == b'\n') {
            if let Some(position) = row.iter().position(|v| *v == b' ')
                && &row[position + 1..] == reference.as_bytes()
            {
                let id = std::str::from_utf8(&row[..position]).map_err(|_| UNSUPPORTED)?;
                return Ok((branch.into(), Some(oid(id)?)));
            }
        }
    }
    if common.join("reftable").try_exists().unwrap_or(true) {
        return Err(UNSUPPORTED);
    }
    Ok((branch.into(), None))
}

impl Source {
    pub fn read(root: &Path) -> Check<Self> {
        Self::read_index(root, false)
    }

    pub(super) fn read_index(root: &Path, locked: bool) -> Check<Self> {
        let identity = disk::identity(root).map_err(|_| UNAVAILABLE)?;
        let (admin, common) = layout(root)?;
        let dir = disk::identity(&admin).map_err(|_| UNSUPPORTED)?;
        let objects = common.join("objects");
        let store = disk::identity(&objects).map_err(|_| UNSUPPORTED)?;
        #[cfg(windows)]
        let alternate = read(&objects, "info/alternates", 0)?.is_some();
        #[cfg(unix)]
        let alternate = objects.join("info/alternates").try_exists().unwrap_or(true);
        if alternate || (!locked && admin.join("index.lock").try_exists().unwrap_or(true)) {
            return Err(
                "The repository is busy or uses an alternate object store. Check it and refresh.",
            );
        }
        let (branch, head) = reference(&admin, &common)?;
        let index = read(&admin, "index", META_LIMIT)?;
        let excludes = read(&common, "info/exclude", 1024 * 1024)?;
        let digest = |data: &Vec<u8>| Sha256::digest(data).into();
        let stamp = Stamp {
            root: identity,
            admin: dir,
            objects: store,
            branch,
            head,
            index: index.as_ref().map(digest),
            excludes: excludes.as_ref().map(digest),
        };
        if disk::identity(root).ok() != Some(identity) {
            return Err(CHANGED);
        }
        Ok(Self {
            stamp,
            common,
            index,
            excludes,
            objects,
        })
    }
}
