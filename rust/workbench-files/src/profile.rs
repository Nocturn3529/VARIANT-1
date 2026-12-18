use std::{
    env, fs, io,
    path::{Component, Path, PathBuf},
};

pub fn isolate_python_service(command: &mut std::process::Command) {
    for name in [
        "PYTHONHOME",
        "PYTHONPATH",
        "PYTHONSAFEPATH",
        "PYTHONEXECUTABLE",
        "__PYVENV_LAUNCHER__",
    ] {
        command.env_remove(name);
    }
}

pub fn isolate_trial(command: &mut std::process::Command) {
    for name in [
        "VARIANT1_RUST_MESSAGING",
        "VARIANT1_RUST_MESSAGING_PLUGINS",
        "VARIANT1_RUST_PEER_DISCOVERY",
        "VARIANT1_RUST_GROK_HOME",
        "VARIANT1_RUST_GROK_EXECUTABLE",
        "VARIANT1_RUST_PROVISION_CREDENTIALS",
        "VARIANT1_RUST_MODEL_CREDENTIALS",
        "VARIANT1_RUST_SERVICE_CREDENTIALS",
        "VARIANT1_RUST_GOOGLE_OAUTH_CLIENT",
        "VARIANT1_SECRETSTORE_KEY",
        "VARIANT1_PROJECT_ROOT",
        "VARIANT1_WORK_DB",
        "VARIANT1_AGENT_SNAPSHOT_DB",
        "VARIANT1_AGENT_SNAPSHOT_DIR",
        "VARIANT1_CONVERSATION_DB",
        "VARIANT1_CONFIG",
        "VARIANT1_AUTOMATIONS",
        "VARIANT1_DESKTOP_FABRIC_DB",
        "VARIANT1_LLM_CONFIG",
        "VARIANT1_TOOLS_CONFIG",
        "VARIANT1_MESSAGING_CONFIG",
        "VARIANT1_DEV_RESET",
        "VARIANT1_EXECUTION_DB",
        "VARIANT1_CODING_DB",
        "VARIANT1_CODING_WORKTREE_ROOT",
        "VARIANT1_BROWSER_PROFILE_ROOT",
        "VARIANT1_BROWSER_FABRIC_DB",
    ] {
        command.env_remove(name);
    }
}

pub fn native_profile() -> Result<PathBuf, String> {
    let home = PathBuf::from(
        env::var_os(if cfg!(windows) {
            "LOCALAPPDATA"
        } else {
            "HOME"
        })
        .ok_or("Set VARIANT1_NATIVE_DATA_DIR to a private absolute directory")?,
    );
    Ok(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/VARIANT-1 Native")
    } else if cfg!(windows) {
        home.join("VARIANT-1 Native")
    } else {
        home.join(".local/share/variant1-native")
    })
}

fn regular_profiles() -> Result<[PathBuf; 3], String> {
    let native = native_profile()?;
    let home = || env::var_os("HOME").map(PathBuf::from);
    let app_data = if cfg!(target_os = "macos") {
        home().map(|p| p.join("Library/Application Support"))
    } else if cfg!(windows) {
        env::var_os("APPDATA").map(PathBuf::from)
    } else {
        env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home().map(|p| p.join(".config")))
    };
    let root = app_data.ok_or("Cannot locate the regular app profiles")?;
    Ok(profile_paths(native, &root))
}

fn profile_paths(native: PathBuf, apps: &Path) -> [PathBuf; 3] {
    [native, apps.join("VARIANT-1"), apps.join("variant1")]
}

fn copy_profiles() -> Result<[PathBuf; 3], String> {
    #[cfg(windows)]
    if let Some(home) = env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        let base = |key: &str, fallback: &str| {
            env::var_os(key)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.join("AppData").join(fallback))
        };
        return Ok(profile_paths(
            base("LOCALAPPDATA", "Local").join("VARIANT-1 Native"),
            &base("APPDATA", "Roaming"),
        ));
    }
    regular_profiles()
}

fn resolve_profile(regular: &Path) -> Option<PathBuf> {
    if !regular.is_absolute() {
        return None;
    }
    let mut suffix = PathBuf::new();
    for parent in regular.ancestors() {
        match parent.canonicalize() {
            Ok(dir) => return Some(dir.join(suffix)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                suffix = Path::new(parent.file_name()?).join(suffix);
            }
            Err(_) => return None,
        }
    }
    None
}

fn separate(copy: &Path, regular: &Path) -> Result<(), String> {
    let failure = "Choose a trial copy separate from the regular app profiles";
    let path = resolve_profile(regular).ok_or(failure)?;
    if copy.starts_with(&path) || path.starts_with(copy) {
        return Err(failure.into());
    }
    Ok(())
}

fn overlaps(copy: &Path, regular: &Path) -> bool {
    copy.components().zip(regular.components()).all(|(a, b)| {
        a == b
            || cfg!(any(windows, target_os = "macos"))
                && a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
    })
}

pub fn validate_copy_destination(path: &Path) -> Result<(), String> {
    const INVALID: &str = "Choose a new copy directory separate from the regular app profiles.";
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(INVALID.into());
    }
    let name = path.file_name().ok_or(INVALID)?;
    let parent = path
        .parent()
        .ok_or(INVALID)?
        .canonicalize()
        .map_err(|_| INVALID)?;
    let copy = parent.join(name);
    for regular in copy_profiles()? {
        let profile = resolve_profile(&regular).ok_or(INVALID)?;
        if overlaps(&copy, &profile) {
            return Err(INVALID.into());
        }
    }
    Ok(())
}

pub fn existing_copy(path: &Path) -> bool {
    path.is_absolute()
        && !path.components().any(|part| part == Component::ParentDir)
        && fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

pub fn validate_trial(path: &Path, checkout: Option<&Path>) -> Result<(), String> {
    if !existing_copy(path) {
        return Err(
            "Choose an existing absolute trial directory without parent components or links".into(),
        );
    }
    let copy = path
        .canonicalize()
        .map_err(|_| "Cannot resolve the trial copy")?;
    if let Some(root) = checkout {
        let root = root
            .canonicalize()
            .map_err(|_| "Cannot resolve the checkout")?;
        if copy.starts_with(&root) || root.starts_with(&copy) {
            return Err("Choose a trial copy separate from the checkout".into());
        }
    }
    for profile in regular_profiles()? {
        separate(&copy, &profile)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_or_future_profile_roots_remain_separate() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let regular = root.join("regular");
        assert!(separate(&root, &regular).is_err());
        fs::create_dir_all(regular.join("nested")).unwrap();
        assert!(separate(&regular, &regular).is_err());
        assert!(separate(&regular.join("nested"), &regular).is_err());
        assert!(separate(&root.join("other"), &regular).is_ok());
        #[cfg(unix)]
        {
            let alias = root.join("alias");
            std::os::unix::fs::symlink(&regular, &alias).unwrap();
            assert!(separate(&regular, &alias).is_err());
            assert!(!existing_copy(&alias));
        }
    }
}
