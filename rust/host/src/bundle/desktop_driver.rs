use super::{inspection, stage};
use anyhow::{ensure, Result};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use variant1_desktop_control::DRIVER_VERSION;
use variant1_runtime::artifacts::files::Directory;

const STAMP: &str = "cua-driver.sha256";

pub(super) struct Package {
    source: PathBuf,
    digest: String,
    #[cfg(target_os = "macos")]
    files: super::manifest::Contents,
}

impl Package {
    fn read(path: &Path) -> Result<Self> {
        let dir = Directory::open(path, false)?;
        let mut version = String::new();
        dir.read("VERSION")?.take(65).read_to_string(&mut version)?;
        ensure!(
            version.len() <= 64 && version.trim() == DRIVER_VERSION,
            "unsupported desktop driver version"
        );
        let base = dir.path.canonicalize()?;
        #[cfg(target_os = "macos")]
        {
            let source = base.join("CuaDriver.app");
            super::entry(&source, true, false)?;
            super::entry(&source.join("Contents/MacOS/cua-driver"), false, true)?;
            let files = super::manifest::Contents::scan(&source)?;
            variant1_desktop_control::verify_driver_signature(&source)?;
            Ok(Self {
                source,
                digest: files.digest(),
                files,
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let source = base.join(format!("cua-driver{}", std::env::consts::EXE_SUFFIX));
            let digest = inspection::executable(&source)?;
            Ok(Self { source, digest })
        }
    }

    pub fn source(path: &Path, destination: &Path) -> Result<Self> {
        ensure!(
            !destination.starts_with(path.canonicalize()?),
            "output inside desktop driver"
        );
        Self::read(path)
    }

    pub fn install(self, bin: &Path) -> Result<String> {
        let dir = bin.join("cua-driver");
        fs::create_dir(&dir)?;
        #[cfg(target_os = "macos")]
        stage::payload(&self.source, &dir.join("CuaDriver.app"), self.files.rows)?;
        #[cfg(not(target_os = "macos"))]
        stage::copy(
            &self.source,
            &dir.join(format!("cua-driver{}", std::env::consts::EXE_SUFFIX)),
            2 * 1024 * 1024 * 1024,
        )?;
        stage::write(
            &dir.join("VERSION"),
            format!("{DRIVER_VERSION}\n").as_bytes(),
        )?;
        stage::write(&bin.join(STAMP), self.digest.as_bytes())?;
        Ok(self.digest)
    }
}

pub(super) fn inspect(bin: &Path) -> Result<Option<String>> {
    inspection::optional(bin, "cua-driver", STAMP, |path| {
        Ok(Package::read(path)?.digest)
    })
}
