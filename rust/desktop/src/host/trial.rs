use std::{
    ffi::{OsStr, OsString},
    path::PathBuf,
};

pub(super) use variant1_workbench_files::profile::{
    existing_copy, native_profile, validate_trial as validate,
};

#[cfg(any(target_os = "macos", test))]
pub(crate) fn process_serial(args: &[OsString]) -> bool {
    let [arg] = args else { return false };
    arg.to_str()
        .and_then(|s| s.strip_prefix("-psn_"))
        .and_then(|s| s.split_once('_'))
        .is_some_and(|(high, low)| {
            [high, low]
                .iter()
                .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        })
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
    if process_serial(args) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
    #[cfg(unix)]
    fn trial_argument_rejects_a_linked_directory() {
        let temp = tempfile::tempdir().unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(temp.path(), &alias).unwrap();
        assert!(requested(&["--trial-profile".into(), alias.into()], None, true).is_err());
    }
}
