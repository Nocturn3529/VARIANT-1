use super::super::{cloud, legacy};
use crate::artifacts::files::Directory;
use anyhow::{ensure, Result};
use std::path::Path;

fn children(
    dir: &Directory,
    remaining: &mut usize,
    mut visit: impl FnMut(&str, &mut usize) -> Result<()>,
) -> Result<()> {
    for entry in std::fs::read_dir(&dir.path)? {
        ensure!(*remaining > 0, "Too many browser profile records.");
        *remaining -= 1;
        if let Some(name) = entry?.file_name().to_str() {
            visit(name, remaining)?;
        }
    }
    Ok(())
}

fn hashed(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(in crate::browser) fn idle(root: &Path) -> Result<Vec<&'static str>> {
    let mut result = vec!["browserbase", "browser-use", "firecrawl"];
    let Some(root) = legacy::optional(Directory::open(root, false))? else {
        return Ok(result);
    };
    let mut check = |dir: Directory| -> Result<()> {
        if let Some(name) = cloud::outstanding_provider(&dir)? {
            result.retain(|&value| value != name);
        }
        Ok(())
    };
    let mut remaining = 8192;
    children(&root, &mut remaining, |name, _| {
        if legacy::valid_id(name, "profile_") {
            check(root.child(name, false)?)?;
        }
        Ok(())
    })?;
    if let Some(native) = legacy::optional(root.child("native", false))? {
        children(&native, &mut remaining, |chat, remaining| {
            if !hashed(chat) {
                return Ok(());
            }
            let owner = native.child(chat, false)?;
            let Some(profiles) = legacy::optional(owner.child("profiles", false))? else {
                return Ok(());
            };
            children(&profiles, remaining, |id, _| {
                if hashed(id) {
                    check(profiles.child(id, false)?)?;
                }
                Ok(())
            })
        })?;
    }
    Ok(result)
}
