use std::{
    env,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Component, Path, PathBuf},
};

pub(super) fn native_profile() -> Result<PathBuf, String> {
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
    Ok([native, root.join("VARIANT-1"), root.join("variant1")])
}

fn separate(copy: &Path, regular: &Path) -> Result<(), String> {
    let failure = "Choose a trial copy separate from the regular app profiles";
    if !regular.is_absolute() {
        return Err(failure.into());
    }
    let mut suffix = PathBuf::new();
    for parent in regular.ancestors() {
        match parent.canonicalize() {
            Ok(dir) => {
                let path = dir.join(suffix);
                if copy.starts_with(&path) || path.starts_with(copy) {
                    return Err(failure.into());
                }
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                suffix = Path::new(parent.file_name().ok_or(failure)?).join(suffix);
            }
            Err(_) => return Err(failure.into()),
        }
    }
    Err(failure.into())
}

pub(super) fn existing_copy(path: &Path) -> bool {
    path.is_absolute()
        && !path.components().any(|part| part == Component::ParentDir)
        && fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

pub(super) fn requested(
    args: &[OsString],
    selected: Option<&OsStr>,
    bundled: bool,
) -> Result<Option<PathBuf>, String> {
    if args.is_empty() {
        return Ok(None);
    }
    #[cfg(target_os = "macos")]
    if let [arg] = args
        && let Some(psn) = arg.to_str().and_then(|s| s.strip_prefix("-psn_"))
        && let Some((high, low)) = psn.split_once('_')
        && [high, low]
            .iter()
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    {
        return Ok(None);
    }
    let usage = "Use --trial-profile followed by one absolute path to an existing copy";
    let [flag, value] = args else {
        return Err(usage.into());
    };
    if !bundled || flag != "--trial-profile" {
        return Err(usage.into());
    }
    if selected.is_some_and(|p| p != value) {
        return Err("Trial profile conflicts with VARIANT1_NATIVE_DATA_DIR".into());
    }
    let path = PathBuf::from(value);
    if !existing_copy(&path) {
        return Err(usage.into());
    }
    Ok(Some(path))
}

pub(super) fn validate(path: &Path) -> Result<(), String> {
    let copy = path
        .canonicalize()
        .map_err(|_| "Cannot resolve the trial copy")?;
    for profile in regular_profiles()? {
        separate(&copy, &profile)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_arguments_never_select_a_regular_launch() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().as_os_str();
        for flag in [
            "--trail-profile",
            "--Trial-profile",
            "--trial_profile",
            "--profile",
            "-trial-profile",
            "trial-profile",
            "--",
            "-psn_0_1234",
        ] {
            let args = [OsString::from(flag), path.to_os_string()];
            for bundled in [true, false] {
                assert!(requested(&args, Some(path), bundled).is_err());
                assert!(requested(&args, None, bundled).is_err());
            }
        }
        assert!(requested(&[path.into()], Some(path), true).is_err());
        assert!(requested(&["-psn_0_x".into()], None, true).is_err());
        #[cfg(target_os = "macos")]
        assert_eq!(requested(&["-psn_0_1234".into()], None, true), Ok(None));
    }

    #[test]
    fn trial_is_explicit_and_conflicting_or_incomplete_paths_cannot_launch() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("Trial Ω");
        fs::create_dir(&path).unwrap();
        let args = [
            OsString::from("--trial-profile"),
            path.clone().into_os_string(),
        ];
        assert_eq!(requested(&[], Some(path.as_os_str()), true).unwrap(), None);
        assert_eq!(
            requested(&args, None, true).unwrap().as_deref(),
            Some(path.as_path())
        );
        assert_eq!(requested(&args, Some(&args[1]), true).unwrap(), Some(path));
        assert!(requested(&args, None, false).is_err());
        assert!(requested(&args, Some(temp.path().as_os_str()), true).is_err());
        assert!(requested(&args[..1], None, true).is_err());
        assert!(requested(&[args[0].clone(), "relative".into()], None, true).is_err());
        assert!(requested(&["--trial-profile=no".into()], None, true).is_err());
        assert!(
            requested(
                &[args[0].clone(), temp.path().join("missing").into()],
                None,
                true
            )
            .is_err()
        );
        assert!(!temp.path().join("missing").exists());
    }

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
            assert!(requested(&["--trial-profile".into(), alias.into()], None, true).is_err());
        }
    }
}
