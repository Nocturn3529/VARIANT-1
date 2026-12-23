use super::*;
use std::fs;
use tempfile::tempdir;

fn config(
    profile: &Path,
    mode: Option<&str>,
    packaged: Option<&str>,
    extra: &[&str],
) -> Result<Config> {
    let mut args = vec![
        "--app-root".to_owned(),
        profile.parent().unwrap().to_str().unwrap().into(),
        "--port-file".to_owned(),
        profile.join("backend.json").to_str().unwrap().into(),
    ];
    args.extend(extra.iter().map(|arg| arg.to_string()));
    Config::parse(&args, |name| match name {
        "VARIANT1_RUST_HOST_MODE" => mode.map(Into::into),
        "VARIANT1_RUST_PACKAGED" => packaged.map(Into::into),
        "VARIANT1_DATA_DIR" => Some(profile.into()),
        _ => None,
    })
}

#[test]
fn source_starts_native_only_and_does_not_infer_a_profile() -> Result<()> {
    let dir = tempdir()?;
    let data = dir.path().join("profile");
    for mode in [None, Some("native"), Some("native-trial")] {
        let selected = config(&data, mode, Some("0"), &["--port", "4356"])?;
        assert_eq!(selected.data, data);
        assert_eq!(selected.port, 4356);
        assert!(!selected.packaged);
        assert_eq!(selected.trial, mode == Some("native-trial"));
    }
    let args = [
        "--port-file".to_owned(),
        data.join("backend.json").to_str().unwrap().into(),
    ];
    for value in [None, Some(OsString::from("relative"))] {
        assert!(Config::parse(&args, |name| if name == "VARIANT1_DATA_DIR" {
            value.clone()
        } else {
            None
        })
        .is_err());
    }
    assert!(!data.exists());
    Ok(())
}

#[test]
fn retired_or_invalid_selectors_fail_before_touching_the_profile() -> Result<()> {
    let root = tempdir()?;
    let data = root.path().join("unused");
    for mode in ["python", "adapter"] {
        let err = config(&data, Some(mode), None, &[]).err().unwrap();
        assert!(err.to_string().contains("retired"));
    }
    for mode in ["", "Native", " native", "unknown"] {
        assert!(config(&data, Some(mode), None, &[]).is_err());
    }
    assert!(config(&data, None, None, &["--host-adapter"])
        .err()
        .unwrap()
        .to_string()
        .contains("retired"));
    assert!(config(&data, Some("native"), Some("true"), &[]).is_err());
    assert!(!data.exists());
    Ok(())
}

#[test]
fn bundled_trial_requires_an_explicit_native_mode_matching_profile_and_record() -> Result<()> {
    let root = tempdir()?;
    let path = root.path();
    let trial = ["--trial-profile", path.to_str().unwrap()];
    for mode in [None, Some("native-trial"), Some("adapter")] {
        assert!(config(path, mode, Some("1"), &trial).is_err());
    }
    assert!(config(path, Some("native"), None, &trial).is_err());
    assert!(config(&path.join("other"), Some("native"), Some("1"), &trial).is_err());
    let packaged = config(path, Some("native"), Some("1"), &[])?;
    assert!(packaged.packaged && !packaged.trial);
    let selected = config(path, Some("native"), Some("1"), &trial)?;
    assert!(selected.packaged && selected.trial);
    Ok(())
}

#[test]
fn source_only_needs_python_for_the_worker() -> Result<()> {
    let checkout = tempdir()?;
    let root = checkout.path();
    let kernel = root.join("worker/kernel_runtime");
    fs::create_dir_all(&kernel)?;
    let python = root.join(if cfg!(windows) {
        "worker/.venv/Scripts/python.exe"
    } else {
        "worker/.venv/bin/python"
    });
    fs::create_dir_all(python.parent().unwrap())?;
    fs::write(&python, b"interpreter fixture")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&python, fs::Permissions::from_mode(0o700))?;
    }
    for script in ["worker_main.py", "mutation_worker.py"] {
        assert!(check_source_worker(root).is_err());
        fs::write(kernel.join(script), b"worker fixture")?;
    }
    check_source_worker(root)?;
    fs::remove_file(python)?;
    assert!(check_source_worker(root).is_err());
    Ok(())
}

#[test]
fn both_native_locks_live_until_release() -> Result<()> {
    let profile = tempdir()?;
    let [owner, writer] = profile_owner::acquire(profile.path())?;
    assert!(profile_owner::acquire(profile.path()).is_err());
    drop(owner);
    assert!(profile_owner::acquire(profile.path()).is_err());
    drop(writer);
    drop(profile_owner::acquire(profile.path())?);
    Ok(())
}
