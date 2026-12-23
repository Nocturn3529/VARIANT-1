use crate::artifacts::files::Directory;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
};
use tempfile::TempDir;
use variant1_execution_hosts::{SpawnSpec, Transport};

#[cfg(windows)]
mod chromium;

const WHEEL: &str = "1.61.0";
const CORE: &str = "1.61.1-beta-1782139630000";
const REVISION: &str = "1228";
const CHROME: &str = "chromium-1228";
const SHELL: &str = "chromium_headless_shell-1228";
const INVALID: &str = "Incompatible Playwright runtime";
const NODE: &str = if cfg!(windows) { "node.exe" } else { "node" };

pub(super) struct Runtime {
    driver: PathBuf,
    browsers: PathBuf,
}

pub struct PlaywrightLayout {
    pub driver: PathBuf,
    pub browsers: PathBuf,
    pub required: Vec<&'static str>,
    pub wheel_record: Option<String>,
}

impl PlaywrightLayout {
    pub fn inspect(app_root: &Path, installed: bool) -> Result<Self> {
        let runtime = Runtime::discover(app_root, installed)?;
        ensure!(runtime.availability()? == (true, true, true), INVALID);
        let package = Directory::open(&runtime.driver.join("package"), false)?;
        for name in ["LICENSE", "NOTICE", "ThirdPartyNotices.txt"] {
            ensure!(
                checked(&package, name, false)?.metadata()?.len() != 0,
                INVALID
            );
        }
        let mut required = vec![CHROME, SHELL, ffmpeg_location()?.0];
        if cfg!(windows) {
            let root = Directory::open(&runtime.browsers, false)?;
            ensure!(
                self::installed(&root, "winldd-1007", "PrintDeps.exe")?,
                INVALID
            );
            required.push("winldd-1007");
        }
        let wheel_record = if installed {
            None
        } else {
            let site = runtime
                .driver
                .parent()
                .and_then(Path::parent)
                .context(INVALID)?;
            let info = Directory::open(&site.join(format!("playwright-{WHEEL}.dist-info")), false)?;
            Some(metadata(&info, "RECORD")?)
        };
        Ok(Self {
            driver: runtime.driver,
            browsers: runtime.browsers,
            required,
            wheel_record,
        })
    }
}

#[cfg(windows)]
pub(super) fn bundled_chromium(installed: bool, options: &Value) -> Option<bool> {
    (installed
        && matches!(options["mode"].as_str(), Some("managed" | "personal"))
        && options.get("executable_path").is_none())
    .then(|| options["headed"] == false)
}

fn absolute(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
        INVALID
    );
    #[cfg(windows)]
    {
        use std::path::Prefix;
        ensure!(
            matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))),
            INVALID
        );
    }
    Ok(())
}

fn text(path: &Path) -> Result<String> {
    let value = path.to_str().context(INVALID)?;
    #[cfg(windows)]
    let value = value.trim_start_matches(r"\\?\");
    Ok(value.to_owned())
}

fn checked(dir: &Directory, name: &str, executable: bool) -> Result<File> {
    let file = dir.read(name)?;
    let info = file.metadata()?;
    ensure!(!executable || info.len() != 0, INVALID);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            info.nlink() == 1 && (!executable || info.mode() & 0o111 != 0),
            INVALID
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;
        let mut handle = unsafe { std::mem::zeroed() };
        ensure!(
            unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut handle) } != 0
                && handle.nNumberOfLinks == 1,
            INVALID
        );
    }
    Ok(file)
}

fn metadata(dir: &Directory, name: &str) -> Result<String> {
    let mut value = String::new();
    checked(dir, name, false)?
        .take(65537)
        .read_to_string(&mut value)?;
    ensure!(value.len() <= 65536, INVALID);
    Ok(value)
}

fn source(worker_root: &Path) -> Result<Directory> {
    let venv = Directory::open(&worker_root.join(".venv"), false)?;
    #[cfg(windows)]
    let lib = venv.child("Lib", false)?;
    #[cfg(unix)]
    let lib = {
        let base = venv.child("lib", false)?;
        let mut versions = Vec::new();
        for item in std::fs::read_dir(&base.path)? {
            let name = item?.file_name();
            if name
                .to_str()
                .and_then(|s| s.strip_prefix("python3."))
                .is_some_and(|v| {
                    (1..=2).contains(&v.len()) && v.bytes().all(|c| c.is_ascii_digit())
                })
            {
                versions.push(name);
            }
        }
        ensure!(versions.len() == 1, INVALID);
        base.child(&versions[0], false)?
    };
    let site = lib.child("site-packages", false)?;
    let info = site.child(format!("playwright-{WHEEL}.dist-info"), false)?;
    let manifest = metadata(&info, "METADATA")?;
    let mut headers = manifest.lines().take_while(|l| !l.is_empty());
    ensure!(
        headers.clone().any(|l| l == "Name: playwright")
            && headers.find_map(|l| l.strip_prefix("Version: ")) == Some(WHEEL),
        INVALID
    );
    site.child("playwright", false)?.child("driver", false)
}

pub(super) fn browser_locations() -> Result<[&'static str; 2]> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok([
            "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
            "chrome-headless-shell-mac-arm64/chrome-headless-shell",
        ]),
        ("macos", "x86_64") => Ok([
            "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
            "chrome-headless-shell-mac-x64/chrome-headless-shell",
        ]),
        ("linux", "x86_64") => Ok([
            "chrome-linux64/chrome",
            "chrome-headless-shell-linux64/chrome-headless-shell",
        ]),
        ("linux", "aarch64") => Ok(["chrome-linux/chrome", "chrome-linux/headless_shell"]),
        ("windows", _) => Ok(["chrome-win64/chrome.exe", "chrome-headless-shell-win64/chrome-headless-shell.exe"]),
        _ => anyhow::bail!(INVALID),
    }
}

pub(super) fn ffmpeg_location() -> Result<(&'static str, &'static str)> {
    #[cfg(target_os = "macos")]
    {
        let mut platform = std::mem::MaybeUninit::<libc::utsname>::uninit();
        ensure!(unsafe { libc::uname(platform.as_mut_ptr()) } == 0, INVALID);
        let platform = unsafe { platform.assume_init() };
        let release = unsafe { std::ffi::CStr::from_ptr(platform.release.as_ptr()) };
        if release.to_bytes().starts_with(b"21.") {
            let dir = if cfg!(target_arch = "aarch64") {
                "ffmpeg_mac12_arm64_special-1010"
            } else {
                "ffmpeg_mac12_special-1010"
            };
            return Ok((dir, "ffmpeg-mac"));
        }
    }
    Ok((
        "ffmpeg-1011",
        match std::env::consts::OS {
            "macos" => "ffmpeg-mac",
            "windows" => "ffmpeg-win64.exe",
            "linux" => "ffmpeg-linux",
            _ => anyhow::bail!(INVALID),
        },
    ))
}

fn present(path: &Path) -> std::io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn installed(root: &Directory, dir: &str, relative: &str) -> Result<bool> {
    if !present(&root.path.join(dir))? {
        return Ok(false);
    }
    let browser = root.child(dir, false)?;
    checked(&browser, "INSTALLATION_COMPLETE", false)?;
    let binary = browser.path.join(relative);
    let location = Directory::open(binary.parent().context(INVALID)?, false)?;
    let name = binary
        .file_name()
        .and_then(|s| s.to_str())
        .context(INVALID)?;
    checked(&location, name, true)?;
    Ok(true)
}

impl Runtime {
    pub(super) fn availability(&self) -> Result<(bool, bool, bool)> {
        if !present(&self.browsers)? {
            return Ok((false, false, false));
        }
        let root = Directory::open(&self.browsers, false)?;
        let [chrome, shell] = browser_locations()?;
        let (dir, ffmpeg) = ffmpeg_location()?;
        #[cfg(windows)]
        installed(&root, "winldd-1007", "PrintDeps.exe")?;
        Ok((
            installed(&root, CHROME, chrome)?,
            installed(&root, SHELL, shell)?,
            installed(&root, dir, ffmpeg)?,
        ))
    }

    pub(super) fn discover(app_root: &Path, installed: bool) -> Result<Self> {
        absolute(app_root)?;
        let app = Directory::open(app_root, false)?;
        let (driver, browsers) = if installed {
            let bundled = Directory::open(&app.path.join("runtimes/playwright"), false)?;
            (
                bundled.child("driver", false)?,
                bundled.path.join("browsers"),
            )
        } else {
            let worker_root = app.child("worker", false)?;
            (
                source(&worker_root.path)?,
                worker_root.path.join(".playwright-browsers"),
            )
        };
        checked(&driver, NODE, true)?;
        let package = driver.child("package", false)?;
        let manifest: Value = serde_json::from_str(&metadata(&package, "package.json")?)?;
        ensure!(
            manifest["name"] == "playwright-core" && manifest["version"] == CORE,
            INVALID
        );
        let catalog: Value = serde_json::from_str(&metadata(&package, "browsers.json")?)?;
        let entries = catalog["browsers"].as_array().context(INVALID)?;
        for (name, revision) in [
            ("chromium", REVISION),
            ("chromium-headless-shell", REVISION),
            ("ffmpeg", "1011"),
            ("winldd", "1007"),
        ] {
            let mut rows = entries.iter().filter(|r| r["name"] == name);
            let row = rows.next().context(INVALID)?;
            ensure!(
                rows.next().is_none() && row["revision"] == revision,
                INVALID
            );
            if let Some(overrides) = row.get("revisionOverrides") {
                ensure!(
                    name == "ffmpeg"
                        && overrides == &serde_json::json!({"mac12":"1010","mac12-arm64":"1010"}),
                    INVALID
                );
            }
        }
        ensure!(
            checked(&package, "cli.js", false)?.metadata()?.len() != 0,
            INVALID
        );
        let lib = package.child("lib", false)?;
        for name in ["coreBundle.js", "utilsBundle.js"] {
            ensure!(checked(&lib, name, false)?.metadata()?.len() != 0, INVALID);
        }
        Ok(Self {
            driver: driver.path,
            browsers,
        })
    }

    pub(super) fn prepare(&self, home: &Path) -> Result<(SpawnSpec, TempDir)> {
        self.availability()?;
        absolute(home)?;
        ensure!(
            !home.starts_with(&self.driver) && !home.starts_with(&self.browsers),
            INVALID
        );
        let parent = Directory::open(home, true)?;
        ensure!(
            !parent.path.starts_with(&self.driver) && !parent.path.starts_with(&self.browsers),
            INVALID
        );
        let mut builder = tempfile::Builder::new();
        // Playwright creates its own artifacts directory below TEMP on Windows.
        builder.prefix(if cfg!(windows) { "d" } else { "driver-" });
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(parent.path)?;
        let cwd = text(directory.path())?;
        let mut env = BTreeMap::new();
        for key in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TMPDIR",
            "TMP",
            "TEMP",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_DATA_HOME",
        ] {
            env.insert(key.to_owned(), cwd.clone());
        }
        env.insert("PLAYWRIGHT_BROWSERS_PATH".into(), text(&self.browsers)?);
        env.insert("PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD".into(), "1".into());
        env.insert("PW_CLI_DISPLAY_VERSION".into(), WHEEL.into());
        #[cfg(unix)]
        env.insert("PATH".into(), "/usr/bin:/bin".into());
        #[cfg(target_os = "linux")]
        // Ensure glibc interprets non-ASCII profile/workspace paths as UTF-8 when host locale is unset.
        env.insert("LC_CTYPE".into(), "C.UTF-8".into());
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
            let mut buffer = vec![0u16; 32768];
            let size =
                unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
            ensure!(size > 0 && size < buffer.len(), INVALID);
            let system = PathBuf::from(String::from_utf16(&buffer[..size])?);
            let root = system.parent().context(INVALID)?;
            env.insert("SystemRoot".into(), text(root)?);
            env.insert("WINDIR".into(), text(root)?);
            env.insert("PATH".into(), text(&system)?);
        }
        let argv = vec![
            text(&self.driver.join(NODE))?,
            text(&self.driver.join("package/cli.js"))?,
            "run-driver".into(),
        ];
        Ok((
            SpawnSpec {
                argv,
                cwd,
                env,
                shell: false,
                transport: Transport::Pipe,
                cols: 0,
                rows: 0,
            },
            directory,
        ))
    }
}
