use super::{digest, KernelConfig};
use crate::artifacts::files::{Directory, Stage};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const FILE: &str = "fontlist-v3.11.0.json";
const MAX: u64 = 8 << 20;
const LIFETIME: Duration = Duration::from_secs(24 * 3600);

pub(super) struct FontCache {
    root: PathBuf,
    key: String,
    private: Directory,
}

fn copy_index(from: &Directory, name: &str, to: &Directory, target: &str) -> Result<()> {
    let file = from.read(name)?;
    let meta = file.metadata()?;
    ensure!(
        meta.len() <= MAX && meta.modified()?.elapsed()? < LIFETIME,
        "expired font inventory"
    );
    let mut bytes = Vec::new();
    file.take(MAX + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == meta.len(), "font inventory changed");
    let value: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        value["__class__"] == "FontManager"
            && value["_version"] == "3.11.0"
            && value["ttflist"].is_array()
            && value["afmlist"].is_array(),
        "invalid font inventory"
    );
    let mut stage = Stage::new(to)?;
    stage.writer().write_all(&bytes)?;
    stage.publish(to, target.as_ref(), true)
}

impl FontCache {
    pub(super) fn attach(
        config: &KernelConfig,
        chat: &str,
        binding: &str,
        scratch: &Path,
        env: &mut BTreeMap<String, String>,
    ) -> Option<Self> {
        if config.command.len() != 1 {
            return None;
        }
        let root = config.root.join("font-inventory");
        let key = digest(&json!([
            chat,
            binding,
            config.command,
            env.get("MPL_IGNORE_SYSTEM_FONTS")
        ]))
        .ok()?;
        let private = Directory::open(&scratch.join("matplotlib"), true).ok()?;
        env.insert(
            "VARIANT1_KERNEL_MATPLOTLIB_DIR".into(),
            private.path.to_str()?.into(),
        );
        if Directory::open(&root, false)
            .and_then(|source| copy_index(&source, &key, &private, FILE))
            .is_ok()
        {
            return None;
        }
        Some(Self { root, key, private })
    }

    pub(super) fn save(self) -> Result<()> {
        if self.private.read(FILE).is_err() {
            return Ok(());
        }
        let target = Directory::open(&self.root, true)?;
        copy_index(&self.private, FILE, &target, &self.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_index_stays_with_a_chat_and_binding_and_cannot_redirect_the_host() -> Result<()> {
        let root = tempfile::tempdir()?;
        let config = KernelConfig::packaged(&std::env::current_exe()?, root.path(), "fixture")?;
        let scratch = || tempfile::tempdir_in(root.path());
        let private = scratch()?;
        let attach = |chat, bind, dir: &Path| {
            FontCache::attach(&config, chat, bind, dir, &mut BTreeMap::new())
        };
        let first = attach("a", "one", private.path()).unwrap();
        let key = first.key.clone();
        let cached = first.root.join(&key);
        let data = json!({"_version":"3.11.0","__class__":"FontManager","afmlist":[],"ttflist":[]})
            .to_string();
        std::fs::write(first.private.path.join(FILE), &data)?;
        first.save()?;
        assert!(attach("b", "one", scratch()?.path()).is_some());
        assert!(attach("a", "two", scratch()?.path()).is_some());
        let next = scratch()?;
        assert!(attach("a", "one", next.path()).is_none());
        assert_eq!(
            std::fs::read_to_string(next.path().join("matplotlib").join(FILE))?,
            data
        );
        std::fs::write(&cached, "invalid")?;
        assert!(attach("a", "one", scratch()?.path()).is_some());
        let outside = root.path().join("outside");
        std::fs::write(&outside, &data)?;
        std::fs::remove_file(&cached)?;
        std::os::unix::fs::symlink(&outside, &cached)?;
        assert!(attach("a", "one", scratch()?.path()).is_some());
        assert_eq!(std::fs::read_to_string(outside)?, data);
        Ok(())
    }
}
