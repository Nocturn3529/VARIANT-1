use super::super::{CHANGED, Check, Source, disk, source, valid_path};
use std::{
    collections::BTreeMap,
    io::ErrorKind,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const INVALID: &str = "Can’t read the branch list safely. Check the repository and refresh.";
const LIMIT: &str = "Too many branch entries to review here. Use Git for this repository.";
const LOCAL: &str = "refs/heads/";
const REMOTE: &str = "refs/remotes/";

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Branch {
    pub name: String,
    pub oid: String,
    pub remote: bool,
    pub current: bool,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Catalog {
    pub branches: Vec<Branch>,
    pub default_base: Option<usize>,
}

fn valid(name: &str) -> bool {
    name.len() <= 1024
        && valid_path(name)
        && !name.contains([' ', '~', '^', ':', '?', '*', '[', '\\'])
        && !name.contains("..")
        && !name.contains("@{")
        && !name.ends_with('.')
        && name
            .split('/')
            .all(|part| !part.starts_with('.') && !part.ends_with(".lock"))
}

fn branch(key: &str) -> bool {
    key.starts_with(LOCAL) || key.starts_with(REMOTE)
}

#[derive(Default)]
struct Refs {
    tips: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
}

impl Refs {
    fn packed(&mut self, bytes: &[u8]) -> Check<()> {
        for row in bytes.split(|&b| b == b'\n') {
            if matches!(row.first(), None | Some(b'#' | b'^')) {
                continue;
            }
            let Some(at) = row.iter().position(|b| *b == b' ') else {
                return Err(INVALID);
            };
            let Ok(key) = std::str::from_utf8(&row[at + 1..]) else {
                return Err(INVALID);
            };
            if !branch(key) {
                continue;
            }
            let id = source::oid(std::str::from_utf8(&row[..at]).map_err(|_| INVALID)?)?;
            if !valid(key) || self.tips.insert(key.to_owned(), id).is_some() {
                return Err(INVALID);
            }
            if self.tips.len() > 4096 {
                return Err(LIMIT);
            }
        }
        Ok(())
    }

    fn loose(&mut self, root: &Path, cancel: &AtomicBool) -> Check<()> {
        let identity = disk::identity(root).map_err(|_| INVALID)?;
        let mut todo = vec!["refs/heads".to_owned(), "refs/remotes".to_owned()];
        let mut remaining = 4096;
        while let Some(dir) = todo.pop() {
            let listing = match disk::list(root, Path::new(&dir), Some(identity)) {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Ok(data) if !data.omitted => data,
                _ => return Err(INVALID),
            };
            for entry in listing.entries {
                if cancel.load(Ordering::Acquire) {
                    return Err(CHANGED);
                }
                if remaining == 0 {
                    return Err(LIMIT);
                }
                remaining -= 1;
                let key = format!("{dir}/{}", entry.name);
                if !valid(&key) {
                    return Err(INVALID);
                }
                if entry.folder {
                    todo.push(key);
                    continue;
                }
                let data = source::read(root, &key, 16384)?.ok_or(CHANGED)?;
                let text = std::str::from_utf8(&data).map_err(|_| INVALID)?;
                let text = text.strip_suffix('\n').unwrap_or(text);
                if let Some(target) = text.strip_prefix("ref: ") {
                    if !branch(target) || !valid(target) {
                        return Err(INVALID);
                    }
                    self.tips.remove(&key);
                    if key.starts_with(REMOTE) && key.ends_with("/HEAD") {
                        self.aliases.insert(key, target.into());
                    }
                } else {
                    self.tips.insert(key, source::oid(text)?);
                }
            }
        }
        if self.tips.len() > 4096 {
            return Err(LIMIT);
        }
        Ok(())
    }
}

fn configured(root: &Path) -> Option<String> {
    let bytes = source::read(root, "config", 1024 * 1024).ok()??;
    let mut init = false;
    let mut default = None;
    for line in std::str::from_utf8(&bytes).ok()?.lines().map(str::trim) {
        if line.starts_with('[') {
            init = line.eq_ignore_ascii_case("[init]");
        } else if init
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("defaultBranch")
        {
            let value = value.trim();
            default = valid(value).then(|| format!("{LOCAL}{value}"));
        }
    }
    default
}

impl Catalog {
    pub(super) fn read(source: &Source, cancel: &AtomicBool) -> Check<Self> {
        let root = &source.common;
        if source::read(root, "shallow", 16 * 1024 * 1024)?.is_some() {
            return Err("This checkout has shallow history. Use a full clone for comparisons.");
        }
        let mut refs = Refs::default();
        if let Some(bytes) = source::read(root, "packed-refs", 16 * 1024 * 1024)? {
            refs.packed(&bytes)?;
        }
        refs.loose(root, cancel)?;
        let default = match refs.aliases.len() {
            0 => configured(root),
            1 => refs.aliases.into_values().next(),
            _ => refs.aliases.remove("refs/remotes/origin/HEAD"),
        };
        let mut catalog = Self::default();
        let mut current = false;
        let width = source.stamp.head.as_ref().map_or(40, String::len);
        for (key, oid) in refs.tips {
            if oid.len() != width || oid.bytes().all(|b| b == b'0') {
                return Err(INVALID);
            }
            if default.as_ref() == Some(&key) {
                catalog.default_base = Some(catalog.branches.len());
            }
            let remote = key.starts_with(REMOTE);
            let name = key
                .strip_prefix(if remote { REMOTE } else { LOCAL })
                .ok_or(INVALID)?;
            let here = !remote && source.stamp.branch == name;
            if here && source.stamp.head.as_ref() != Some(&oid) {
                return Err(CHANGED);
            }
            current |= here;
            catalog.branches.push(Branch {
                name: name.into(),
                oid,
                remote,
                current: here,
            });
        }
        if !current && let Some(oid) = &source.stamp.head {
            catalog.branches.push(Branch {
                name: source.stamp.branch.clone(),
                oid: oid.clone(),
                remote: false,
                current: true,
            });
        }
        Ok(catalog)
    }
}
