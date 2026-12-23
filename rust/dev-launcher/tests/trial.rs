use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn profiles(home: &Path) -> (PathBuf, PathBuf) {
    let app_data = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        home.join("config")
    };
    let native = if cfg!(target_os = "macos") {
        app_data.join("VARIANT-1 Native")
    } else if cfg!(windows) {
        home.join("local/VARIANT-1 Native")
    } else {
        home.join(".local/share/variant1-native")
    };
    (app_data, native)
}

fn launcher(home: &Path, app_data: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_variant1-native-dev"));
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", app_data)
        .env("LOCALAPPDATA", home.join("local"))
        .env("XDG_CONFIG_HOME", app_data)
        .env_remove("VARIANT1_RUST_HOST_MODE")
        .env("CARGO", home.join("missing-cargo"));
    cmd
}

#[test]
fn retired_selectors_fail_before_profiles_worker_or_builds() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let (app_data, native) = profiles(&home);
    for mode in ["--electron", "--python", "--adapter", "--legacy"] {
        let reply = launcher(&home, &app_data).arg(mode).output().unwrap();
        assert!(!reply.status.success());
        assert!(String::from_utf8_lossy(&reply.stderr).contains("retired"));
    }
    for mode in ["python", "adapter", "native-trial", "unknown"] {
        let reply = launcher(&home, &app_data)
            .arg("--check")
            .env("VARIANT1_RUST_HOST_MODE", mode)
            .output()
            .unwrap();
        assert!(!reply.status.success());
        assert!(String::from_utf8_lossy(&reply.stderr).contains("Unset VARIANT1_RUST_HOST_MODE"));
    }
    assert!(!native.exists());
}

#[test]
fn check_rejects_regular_profiles_before_testing_the_worker_or_building() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let (app_data, native) = profiles(&home);
    let regular = app_data.join("VARIANT-1");
    let nested = native.join("nested");
    fs::create_dir_all(&regular).unwrap();
    fs::create_dir_all(&nested).unwrap();

    for path in [native, nested, regular, app_data.clone()] {
        let reply = launcher(&home, &app_data)
            .args(["--check", "--trial-profile"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(!reply.status.success());
        let error = String::from_utf8_lossy(&reply.stderr);
        assert!(
            error.contains("separate from the regular app profiles"),
            "{error}"
        );
        assert!(!path.join("backend.json").exists());
    }
}

#[test]
fn copies_cannot_create_a_default_profile_before_the_first_launch() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let (app_data, native) = profiles(&home);
    let source = home.join("original");
    let sibling = app_data.join("VARIANT-1 backup");
    for parent in [native.parent().unwrap(), &app_data, &source] {
        fs::create_dir_all(parent).unwrap();
    }

    for mode in [
        "--copy-profile",
        "--copy-electron-profile",
        "--copy-development-profile",
    ] {
        for dest in [
            &native,
            &app_data.join("VARIANT-1"),
            &app_data.join("variant1"),
            &sibling,
        ] {
            let mut cmd = launcher(&home, &app_data);
            cmd.arg(mode);
            if mode != "--copy-development-profile" {
                cmd.arg(&source);
            }
            let reply = cmd.arg(dest).output().unwrap();
            assert!(!reply.status.success());
            let error = String::from_utf8_lossy(&reply.stderr);
            let expected = if dest == &sibling {
                "Cannot start Cargo"
            } else {
                "separate from the regular app profiles"
            };
            assert!(error.contains(expected), "{mode} {dest:?} {error}");
            assert!(!dest.exists());
        }
    }
}
