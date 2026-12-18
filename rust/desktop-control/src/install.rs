use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const KEYS: &[&str] = &[
    "PATH",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "TEMP",
    "TMP",
    "TMPDIR",
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "USER",
    "USERNAME",
    "LOGNAME",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LC_TIME",
    "LC_NUMERIC",
    "TZ",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_TYPE",
    "XDG_CURRENT_DESKTOP",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "CUA_DRIVER_RS_ENABLE_WAYLAND",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "NIRI_SOCKET",
    "SWAYSOCK",
    "AT_SPI_BUS_ADDRESS",
];

#[derive(Clone)]
pub(crate) struct Config {
    pub platform: &'static str,
    root: PathBuf,
    profile: PathBuf,
    packaged: bool,
    override_path: Option<PathBuf>,
    disabled: bool,
    pub env: BTreeMap<OsString, OsString>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Installation {
    pub executable: PathBuf,
    pub version: String,
    #[cfg(unix)]
    pub identity: (u64, u64, i64, i64),
}

#[cfg(unix)]
pub(crate) fn identity(file: &Path) -> Option<(u64, u64, i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let data = file.symlink_metadata().ok()?;
    if !data.is_file() || file.canonicalize().ok()? != file {
        return None;
    }
    Some((data.dev(), data.ino(), data.ctime(), data.ctime_nsec()))
}

fn get<'a>(vars: &'a BTreeMap<OsString, OsString>, key: &str) -> &'a str {
    vars.get(OsStr::new(key))
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim()
}

fn executable(file: &Path) -> bool {
    let Ok(meta) = file.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    meta.is_file()
}

fn version(path: &Path) -> Option<String> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 64 {
        return None;
    }
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(65)
        .read_to_string(&mut text)
        .ok()?;
    let value = text.trim();
    (value.len() <= 64
        && value.split('.').count() == 3
        && value
            .split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())))
    .then(|| value.into())
}

impl Config {
    pub fn new(root: &Path, profile: &Path, packaged: bool) -> Self {
        let platform = match env::consts::OS {
            "macos" => "darwin",
            "windows" => "win32",
            other => other,
        };
        Self::with_env(root, profile, packaged, platform, env::vars_os())
    }
    pub fn with_env(
        root: &Path,
        profile: &Path,
        packaged: bool,
        platform: &'static str,
        source: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Self {
        let mut vars = BTreeMap::new();
        let mut telemetry = false;
        let mut disabled = false;
        let mut override_path = None;
        for (key, val) in source {
            let Some(name) = key.to_str() else {
                continue;
            };
            let upper = name.to_ascii_uppercase();
            match upper.as_str() {
                "VARIANT1_CUA_DRIVER" => {
                    let text = val.to_string_lossy();
                    let input = text.trim();
                    disabled = matches!(
                        input.to_ascii_lowercase().as_str(),
                        "0" | "off" | "false" | "disabled"
                    );
                    if !packaged && !disabled && !input.is_empty() {
                        override_path = Some(PathBuf::from(input));
                    }
                }
                "VARIANT1_CUA_TELEMETRY" => telemetry = val == "1",
                _ if KEYS.contains(&upper.as_str()) => {
                    vars.insert(
                        if platform == "win32" {
                            upper.into()
                        } else {
                            key
                        },
                        val,
                    );
                }
                _ => {}
            }
        }
        if !telemetry {
            vars.insert("DO_NOT_TRACK".into(), "1".into());
            vars.insert("CUA_DRIVER_RS_TELEMETRY_ENABLED".into(), "0".into());
        }
        if platform == "linux" {
            if get(&vars, "WAYLAND_DISPLAY").is_empty() {
                vars.remove(OsStr::new("WAYLAND_DISPLAY"));
            } else if !get(&vars, "HYPRLAND_INSTANCE_SIGNATURE").is_empty()
                || get(&vars, "DISPLAY").is_empty()
            {
                vars.entry(OsString::from("CUA_DRIVER_RS_ENABLE_WAYLAND"))
                    .or_insert("1".into());
            }
        }
        Self {
            platform,
            root: root.to_owned(),
            profile: profile.to_owned(),
            packaged,
            disabled,
            override_path,
            env: vars,
        }
    }

    pub fn resolve(&self) -> Result<Installation, &'static str> {
        if self.disabled {
            return Err("Desktop control is disabled.");
        }
        let relative = match self.platform {
            "darwin" => "CuaDriver.app/Contents/MacOS/cua-driver",
            "win32" => "cua-driver.exe",
            "linux" => "cua-driver",
            _ => return Err("This operating system is unsupported."),
        };
        let missing = "The desktop driver is unavailable.";
        let root = self.root.canonicalize().map_err(|_| missing)?;
        let bundled = root.join("bin/cua-driver").join(relative);
        let candidate = if let Some(path) = &self.override_path {
            path.clone()
        } else if self.packaged || bundled.symlink_metadata().is_ok() {
            bundled.clone()
        } else {
            let name = Path::new(relative).file_name().ok_or(missing)?;
            self.env
                .get(OsStr::new("PATH"))
                .and_then(|path| {
                    env::split_paths(path)
                        .filter(|p| p.is_absolute())
                        .map(|p| p.join(name))
                        .find(|path| executable(path))
                })
                .ok_or(missing)?
        };
        if !candidate.is_absolute() {
            return Err(missing);
        }
        let file = candidate.canonicalize().map_err(|_| missing)?;
        if !executable(&file)
            || (candidate == bundled && file != bundled)
            || self
                .profile
                .canonicalize()
                .is_ok_and(|p| file.starts_with(p))
        {
            return Err(missing);
        }
        let directory = if self.platform == "darwin" {
            if !file.ends_with(relative) {
                return Err("Install the signed CuaDriver.app bundle.");
            }
            file.ancestors().nth(4)
        } else {
            file.parent()
        }
        .ok_or(missing)?;
        let stamp = directory.join("VERSION");
        let version = if self.packaged || stamp.symlink_metadata().is_ok() {
            version(&stamp).ok_or("The desktop driver version is missing or invalid.")?
        } else {
            String::new()
        };
        Ok(Installation {
            #[cfg(unix)]
            identity: identity(&file).ok_or(missing)?,
            executable: file,
            version,
        })
    }

    pub fn linux_details(&self, status: &mut Value, available: bool) {
        let wayland = !get(&self.env, "WAYLAND_DISPLAY").is_empty();
        let display = !get(&self.env, "DISPLAY").is_empty();
        let session = match get(&self.env, "XDG_SESSION_TYPE")
            .to_ascii_lowercase()
            .as_str()
        {
            "wayland" => Some("wayland"),
            "x11" => Some("x11"),
            _ if wayland => Some("wayland"),
            _ if display => Some("x11"),
            _ => None,
        };
        let backend = if !available {
            "unavailable"
        } else if wayland
            && !matches!(
                get(&self.env, "CUA_DRIVER_RS_ENABLE_WAYLAND")
                    .to_ascii_lowercase()
                    .as_str(),
                "" | "0" | "false"
            )
        {
            "wayland"
        } else if display && (wayland || session == Some("wayland")) {
            "xwayland"
        } else if display {
            "x11"
        } else {
            "unavailable"
        };
        let desktop = get(&self.env, "XDG_CURRENT_DESKTOP");
        status["session_type"] = json!(session);
        status["desktop"] = json!((!desktop.is_empty()).then_some(desktop));
        status["window_backend"] = backend.into();
    }
}
