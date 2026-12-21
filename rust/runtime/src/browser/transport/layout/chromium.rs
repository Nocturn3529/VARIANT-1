use super::{browser_locations, checked, text, Directory, Runtime, CHROME, INVALID, SHELL};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

impl Runtime {
    pub(in crate::browser::transport) fn copy_chromium(
        &self,
        scratch: &Path,
        headless: bool,
    ) -> Result<String> {
        let [chrome, shell] = browser_locations()?;
        let (revision, relative) = if headless {
            (SHELL, shell)
        } else {
            (CHROME, chrome)
        };
        let original = self.browsers.join(revision).join(relative);
        let name = original
            .file_name()
            .and_then(|s| s.to_str())
            .context(INVALID)?;
        let source = Directory::open(original.parent().context(INVALID)?, false)?;
        checked(&source, name, true)?;
        // Chromium can create debug.log beside its executable even with logging disabled.
        let target = scratch.join("c");
        check_length(&target, true)?;
        fs::create_dir(&target)?;
        let target = Directory::open(&target, false)?;
        copy_tree(&source, &target)?;
        verify_tree(&source, &target)?;
        checked(&target, name, true)?;
        text(&target.path.join(name))
    }
}

fn check_length(path: &Path, directory: bool) -> Result<()> {
    let limit = if directory { 248 } else { 260 };
    ensure!(text(path)?.encode_utf16().count() < limit, INVALID);
    Ok(())
}

fn entries(dir: &Directory) -> Result<BTreeSet<OsString>> {
    fs::read_dir(&dir.path)?
        .map(|entry| Ok(entry?.file_name()))
        .collect()
}

fn copy_tree(source: &Directory, target: &Directory) -> Result<()> {
    for name in entries(source)? {
        let child = target.path.join(&name);
        let directory = fs::symlink_metadata(source.path.join(&name))?.is_dir();
        check_length(&child, directory)?;
        if directory {
            let original = source.child(&name, false)?;
            fs::create_dir(&child)?;
            copy_tree(&original, &target.child(&name, false)?)?;
        } else {
            let mut original = checked(source, name.to_str().context(INVALID)?, false)?;
            let mut copy = File::create_new(child)?;
            io::copy(&mut original, &mut copy)?;
        }
    }
    Ok(())
}

fn verify_tree(source: &Directory, target: &Directory) -> Result<()> {
    let names = entries(source)?;
    ensure!(names == entries(target)?, INVALID);
    for name in names {
        if fs::symlink_metadata(source.path.join(&name))?.is_dir() {
            verify_tree(&source.child(&name, false)?, &target.child(&name, false)?)?;
        } else {
            let name = name.to_str().context(INVALID)?;
            compare(checked(source, name, false)?, checked(target, name, false)?)?;
        }
    }
    Ok(())
}

fn compare(mut original: File, mut copy: File) -> Result<()> {
    let mut a = vec![0; 128 * 1024];
    let mut b = vec![0; a.len()];
    loop {
        let len = original.read(&mut a)?;
        if len == 0 {
            ensure!(copy.read(&mut b)? == 0, INVALID);
            return Ok(());
        }
        copy.read_exact(&mut b[..len])?;
        ensure!(a[..len] == b[..len], INVALID);
    }
}
