//! Ambient host state and deliberate per-launch bindings have different owners.

use std::env;
use std::ffi::OsString;
use std::path::Path;

/// Explicit launch settings may include project variables, tool configuration
/// and per-child gate credentials. Host selectors are reserved even here.
pub fn child_variable(key: &str) -> bool {
    const SELECTOR: &str = "VARIANT1_RUST_";
    !key.eq_ignore_ascii_case("VARIANT1_SECRETSTORE_KEY")
        && !key
            .get(..SELECTOR.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(SELECTOR))
}

fn directory(name: &str) -> bool {
    matches!(
        name,
        "HOME"
            | "TMP"
            | "TEMP"
            | "TMPDIR"
            | "XDG_CACHE_HOME"
            | "XDG_CONFIG_HOME"
            | "XDG_DATA_HOME"
            | "XDG_STATE_HOME"
            | "XDG_RUNTIME_DIR"
            | "USERPROFILE"
            | "LOCALAPPDATA"
            | "APPDATA"
            | "PROGRAMDATA"
            | "PROGRAMFILES"
            | "PROGRAMFILES(X86)"
            | "PROGRAMW6432"
            | "SYSTEMROOT"
            | "WINDIR"
    )
}

/// Only expand known directory variables. In particular, never substitute an
/// arbitrary credential into an argument, path diagnostic or durable receipt.
pub fn directory_variable(key: &str) -> Option<String> {
    #[cfg(windows)]
    let key = key.to_ascii_uppercase();
    #[cfg(windows)]
    let key = key.as_str();
    if !directory(key) {
        return None;
    }
    env::var(key)
        .ok()
        .filter(|value| Path::new(value).is_absolute())
}

fn search_path(value: &str) -> Option<String> {
    let paths = env::split_paths(value).filter(|path| path.is_absolute());
    let path = env::join_paths(paths).ok()?;
    path.into_string().ok().filter(|value| !value.is_empty())
}

/// Inherit just the OS/user context needed by local tools. Do this before
/// adding trusted launch settings, independently of the executable's name,
/// location, interpreter and packaging mode.
pub fn filter_environment(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> impl Iterator<Item = (String, String)> {
    vars.into_iter().filter_map(|(key, value)| {
        let key = key.into_string().ok()?;
        #[cfg(windows)]
        let key = key.to_ascii_uppercase();
        let value = value.into_string().ok()?;
        let value = match key.as_str() {
            "PATH" => search_path(&value)?,
            "SHELL" | "COMSPEC" => Path::new(&value).is_absolute().then_some(value)?,
            "LANG"
            | "LANGUAGE"
            | "LC_ALL"
            | "LC_CTYPE"
            | "LC_COLLATE"
            | "LC_MESSAGES"
            | "LC_MONETARY"
            | "LC_NUMERIC"
            | "LC_TIME"
            | "TZ"
            | "USER"
            | "LOGNAME"
            | "TERM"
            | "COLORTERM"
            | "DISPLAY"
            | "WAYLAND_DISPLAY"
            | "USERNAME"
            | "USERDOMAIN"
            | "COMPUTERNAME"
            | "SYSTEMDRIVE"
            | "HOMEDRIVE"
            | "HOMEPATH"
            | "PATHEXT"
            | "NUMBER_OF_PROCESSORS"
            | "PROCESSOR_ARCHITECTURE" => value,
            "MPL_IGNORE_SYSTEM_FONTS" if matches!(value.as_str(), "0" | "1") => value,
            name if directory(name) && Path::new(&value).is_absolute() => value,
            _ => return None,
        };
        Some((key, value))
    })
}

pub fn inherited_environment() -> impl Iterator<Item = (String, String)> {
    filter_environment(env::vars_os())
}
