use super::{manifest::Contents, stage};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use variant1_runtime::browser::PlaywrightLayout;

const STAMP: &str = "playwright.sha256";
const INVALID: &str = "invalid managed browser distribution";

fn wheel(driver: &Path, files: &Contents, record: &str) -> Result<()> {
    let mut seen = BTreeSet::new();
    for line in record.lines() {
        let Some(entry) = line.strip_prefix("playwright/driver/") else {
            continue;
        };
        let (name, details) = entry.split_once(",sha256=").context(INVALID)?;
        let (checksum, length) = details.split_once(',').context(INVALID)?;
        let (kind, hash) = files.rows.get(name).context(INVALID)?;
        ensure!(
            *kind == b'f' && seen.insert(name) && checksum.len() == 43,
            INVALID
        );
        let expected = URL_SAFE_NO_PAD.decode(checksum)?;
        ensure!(
            expected.len() == 32
                && expected
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
                    == *hash
                && fs::symlink_metadata(driver.join(name))?.len().to_string() == length,
            INVALID
        );
    }
    for (name, (kind, _)) in &files.rows {
        ensure!(*kind == b'd' || seen.contains(name.as_str()), INVALID);
    }
    Ok(())
}

fn exact(path: &Path, names: &[&str]) -> Result<()> {
    let mut expected = names.iter().copied().collect::<BTreeSet<_>>();
    for entry in fs::read_dir(path)? {
        ensure!(
            expected.remove(entry?.file_name().to_str().context(INVALID)?),
            INVALID
        );
    }
    ensure!(expected.is_empty(), INVALID);
    Ok(())
}

pub(super) struct Package {
    trees: Vec<(String, PathBuf, Contents)>,
}

impl Package {
    pub fn source(root: &Path, destination: &Path) -> Result<Self> {
        let layout = PlaywrightLayout::inspect(root, false)?;
        for dir in [&layout.driver, &layout.browsers] {
            ensure!(!destination.starts_with(dir.canonicalize()?), INVALID);
        }
        Self::load(layout)
    }

    fn load(layout: PlaywrightLayout) -> Result<Self> {
        let driver = Contents::scan(&layout.driver)?;
        if let Some(record) = layout.wheel_record {
            wheel(&layout.driver, &driver, &record)?;
        } else {
            exact(
                layout.driver.parent().context(INVALID)?,
                &["driver", "browsers"],
            )?;
            exact(&layout.browsers, &layout.required)?;
        }
        let mut trees = vec![("driver".into(), layout.driver, driver)];
        for name in layout.required {
            let folder = layout.browsers.join(name);
            let files = Contents::scan(&folder)?;
            trees.push((format!("browsers/{name}"), folder, files));
        }
        Ok(Self { trees })
    }

    fn digest(&self) -> String {
        let mut digest = Sha256::new();
        for (name, _, tree) in &self.trees {
            digest.update(name.as_bytes());
            digest.update([0]);
            digest.update(tree.digest().as_bytes());
        }
        format!("{:x}", digest.finalize())
    }

    pub fn install(self, root: &Path) -> Result<String> {
        let digest = self.digest();
        let runtimes = root.join("runtimes");
        let base = runtimes.join("playwright");
        fs::create_dir(&runtimes)?;
        fs::create_dir(&base)?;
        fs::create_dir(base.join("browsers"))?;
        for (name, source, tree) in self.trees {
            stage::payload(&source, &base.join(name), tree.rows)?;
        }
        stage::write(&runtimes.join(STAMP), digest.as_bytes())?;
        Ok(digest)
    }
}

pub(super) fn inspect(root: &Path) -> Result<Option<String>> {
    super::inspection::optional(&root.join("runtimes"), "playwright", STAMP, |_| {
        Ok(Package::load(PlaywrightLayout::inspect(root, true)?)?.digest())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_requires_an_exact_wheel_inventory() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let path = fixture.path().canonicalize()?;
        let cli = path.join("package/cli.js");
        fs::create_dir(path.join("package"))?;
        fs::write(&cli, "abc")?;
        let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(b"abc"));
        let row = format!("playwright/driver/package/cli.js,sha256={hash},3");
        let files = Contents::scan(&path)?;
        wheel(&path, &files, &format!("LICENSE,,\r\n{row}\r\n"))?;
        for invalid in [
            String::new(),
            format!("{row}\n{row}"),
            row.replace("cli.js", "other"),
            row.replace("sha256", "md5"),
            row.replace(",3", ",4"),
            format!("{row}\nplaywright/driver/extra,,"),
        ] {
            assert!(wheel(&path, &files, &invalid).is_err());
        }
        fs::write(&cli, "xyz")?;
        assert!(wheel(&path, &Contents::scan(&path)?, &row).is_err());
        fs::write(&cli, "abc")?;
        fs::write(path.join("unexpected"), "extra")?;
        assert!(wheel(&path, &Contents::scan(&path)?, &row).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn browser_links_stay_within_the_individual_browser_tree() -> Result<()> {
        use std::os::unix::fs::symlink;
        let fixture = tempfile::tempdir()?;
        let base = fixture.path().canonicalize()?;
        let path = base.join("chromium");
        fs::create_dir(&path)?;
        fs::write(path.join("file"), "abc")?;
        symlink("file", path.join("alias"))?;
        let tree = Contents::scan(&path)?;
        let digest = tree.digest();
        stage::payload(&path, &base.join("new"), tree.rows)?;
        assert_eq!(Contents::scan(&base.join("new"))?.digest(), digest);
        let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(b"abc"));
        let row = format!("playwright/driver/file,sha256={hash},3");
        assert!(wheel(&path, &Contents::scan(&path)?, &row).is_err());
        symlink("../new/file", path.join("outside"))?;
        assert!(Contents::scan(&path).is_err());
        Ok(())
    }
}
