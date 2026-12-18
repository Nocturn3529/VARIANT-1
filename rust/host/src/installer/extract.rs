use super::{release::Asset, verify_bytes};
use anyhow::{bail, ensure, Context, Result};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use variant1_runtime::artifacts::files::{Directory, Stage};

const MAX_FILES: usize = 8192;
const MAX_BYTES: u64 = 6 << 30;
const MAX_FILE: u64 = 2 << 30;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Member {
    pub size: u64,
    pub sha256: String,
}

pub(super) type Files = BTreeMap<String, Member>;

fn clean(raw: &str) -> Result<String> {
    ensure!(
        !raw.starts_with('/') && raw.len() <= 768,
        "invalid runtime path"
    );
    let mut out = Vec::new();
    for part in raw.trim_end_matches('/').split('/') {
        if part == "." {
            continue;
        }
        ensure!(
            !part.is_empty()
                && !part.ends_with([' ', '.'])
                && part.len() <= 240
                && !part.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
                && !part.chars().any(char::is_control),
            "invalid runtime path"
        );
        let uppercase = part
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        let device = (uppercase.starts_with("COM") || uppercase.starts_with("LPT"))
            && uppercase.len() == 4
            && uppercase.as_bytes()[3].is_ascii_digit();
        ensure!(
            !matches!(uppercase.as_str(), "CON" | "NUL" | "PRN" | "AUX") && !device,
            "reserved runtime path"
        );
        out.push(part);
    }
    ensure!(out.len() <= 12, "runtime path too deep");
    Ok(out.join("/"))
}

fn split(root: &Directory, relative: &str, create: bool) -> Result<(Directory, String)> {
    let path = Path::new(relative);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("missing runtime filename")?;
    let folder = path.parent().context("missing runtime parent")?;
    let dir = Directory::open(&root.path.join(folder), create)?;
    Ok((dir, name.to_owned()))
}

pub(super) fn open_member(root: &Directory, name: &str) -> Result<File> {
    ensure!(name == clean(name)?, "invalid runtime entry");
    let (dir, file) = split(root, name, false)?;
    dir.read(file)
}

pub(super) fn binary(files: &Files) -> Result<PathBuf> {
    let mut matches = files.keys().filter(|name| {
        matches!(
            name.rsplit('/').next(),
            Some("llama-server" | "llama-server.exe")
        )
    });
    let name = matches.next().context("missing runtime executable")?;
    ensure!(matches.next().is_none(), "ambiguous runtime executable");
    ensure!(
        name.ends_with(if cfg!(windows) {
            "llama-server.exe"
        } else {
            "llama-server"
        }),
        "incorrect runtime executable"
    );
    Ok(PathBuf::from(name))
}

pub(super) struct Bundle<'a> {
    root: &'a Directory,
    files: Files,
    seen: BTreeSet<String>,
    links: BTreeMap<String, String>,
    expanded: u64,
    entries: usize,
    cancelled: &'a dyn Fn() -> bool,
}

impl<'a> Bundle<'a> {
    pub fn new(root: &'a Directory, cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            root,
            files: Files::new(),
            seen: BTreeSet::new(),
            links: BTreeMap::new(),
            expanded: 0,
            entries: 0,
            cancelled,
        }
    }

    pub fn unpack(&mut self, asset: &Asset, mut archive: File) -> Result<()> {
        let archive = verify_bytes(&mut archive, &asset.hash, asset.size, self.cancelled)?;
        if asset.name.ends_with(".zip") {
            self.zip(archive)
        } else {
            ensure!(
                asset.name.ends_with(".tar.gz"),
                "unsupported runtime archive"
            );
            self.tar(archive)
        }
    }

    fn entry(&mut self, raw: &str, directory: bool) -> Result<String> {
        ensure!(!(self.cancelled)(), "installation cancelled");
        self.entries += 1;
        ensure!(self.entries <= MAX_FILES, "too many runtime entries");
        let name = clean(raw)?;
        if !directory {
            ensure!(
                !name.is_empty()
                    && !raw.ends_with('/')
                    && name != "manifest.json"
                    && self.seen.insert(name.to_lowercase()),
                "duplicate or invalid runtime member"
            );
        }
        Ok(name)
    }

    fn copy(&mut self, name: &str, size: u64, reader: &mut impl Read) -> Result<Member> {
        ensure!(
            size <= MAX_FILE && self.expanded <= MAX_BYTES - size,
            "oversize runtime member"
        );
        self.expanded += size;
        let (dir, file) = split(self.root, name, true)?;
        let mut stage = Stage::new(&dir)?;
        let mut hash = Sha256::new();
        let mut count = 0;
        let mut buf = vec![0; 128 * 1024];
        loop {
            ensure!(!(self.cancelled)(), "installation cancelled");
            let read = reader.read(&mut buf)?;
            if read == 0 {
                break;
            }
            count += read as u64;
            ensure!(count <= size, "oversize runtime member");
            hash.update(&buf[..read]);
            stage.writer().write_all(&buf[..read])?;
        }
        ensure!(count == size, "incomplete runtime member");
        #[cfg(unix)]
        if file == "llama-server" {
            use std::os::unix::fs::PermissionsExt;
            stage
                .writer()
                .set_permissions(std::fs::Permissions::from_mode(0o700))?;
        }
        stage.writer().sync_all()?;
        stage.publish(&dir, file.as_ref(), false)?;
        Ok(Member {
            size,
            sha256: format!("{:x}", hash.finalize()),
        })
    }

    fn zip(&mut self, archive: File) -> Result<()> {
        let mut input = zip::ZipArchive::new(archive)?;
        ensure!(input.len() <= MAX_FILES, "too many runtime entries");
        for i in 0..input.len() {
            let mut row = input.by_index(i)?;
            let name = self.entry(row.name(), row.is_dir())?;
            if row.is_dir() {
                continue;
            }
            ensure!(row.is_file() && !row.is_symlink(), "unexpected zip entry");
            let file = self.copy(&name, row.size(), &mut row)?;
            self.files.insert(name, file);
        }
        Ok(())
    }

    fn tar(&mut self, archive: File) -> Result<()> {
        let mut input =
            tar::Archive::new(GzDecoder::new(archive).take(MAX_BYTES + 32 * 1024 * 1024));
        for row in input.entries()? {
            let mut row = row?;
            let kind = row.header().entry_type();
            let name = self.entry(std::str::from_utf8(&row.path_bytes())?, kind.is_dir())?;
            if kind.is_dir() {
                continue;
            }
            if kind.is_symlink() || kind.is_hard_link() {
                let dest = row.link_name_bytes().context("empty runtime alias")?;
                let target = clean(std::str::from_utf8(&dest)?)?;
                ensure!(!target.is_empty(), "empty runtime alias");
                let relative = match name.rsplit_once('/') {
                    Some((parent, _)) if kind.is_symlink() => clean(&format!("{parent}/{target}"))?,
                    _ => target,
                };
                self.links.insert(name, relative);
            } else if kind.is_file() {
                let file = self.copy(&name, row.size(), &mut row)?;
                self.files.insert(name, file);
            } else {
                bail!("unsupported tar entry")
            }
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<Files> {
        for _ in 0..32 {
            if self.links.is_empty() {
                break;
            }
            let pending = std::mem::take(&mut self.links);
            for (name, target) in pending {
                let Some(original) = self.files.get(&target).cloned() else {
                    self.links.insert(name, target);
                    continue;
                };
                let mut source = open_member(self.root, &target)?;
                let copied = self.copy(&name, original.size, &mut source)?;
                ensure!(copied == original, "runtime member changed");
                self.files.insert(name, copied);
            }
        }
        ensure!(self.links.is_empty(), "unresolved runtime alias");
        binary(&self.files)?;
        Ok(self.files)
    }
}
