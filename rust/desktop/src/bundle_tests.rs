use super::*;

fn stage(base: &Path, mac: bool, suffix: &str) -> (PathBuf, PathBuf) {
    let app = base.join("Variant Test 東京.app");
    let (directory, root) = if mac {
        (app.join("Contents/MacOS"), app.join("Contents/Resources"))
    } else {
        (app.clone(), app)
    };
    fs::create_dir_all(&directory).unwrap();
    fs::create_dir_all(root.join("bin/_internal")).unwrap();
    fs::create_dir_all(root.join("config")).unwrap();
    fs::write(root.join("package.json"), br#"{"version":"test"}"#).unwrap();
    for name in ["variant1-host", "variant1-worker"] {
        let path = root.join(format!("bin/{name}{suffix}"));
        fs::write(&path, b"fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    (directory.join(format!("variant1-desktop{suffix}")), root)
}

#[test]
fn resolves_moved_installations_from_the_desktop_path() {
    for (mac, suffix) in [(true, ""), (false, ""), (false, ".exe")] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (desktop, root) = stage(dir, mac, suffix);
        let profile = dir.join("Profiles/Private");
        let moved = dir.join("Other folder");
        let origin = dir.join("Variant Test 東京.app");
        fs::rename(&origin, &moved).unwrap();
        assert!(resolve(&desktop, &profile, mac, suffix).is_err());
        let new_desktop = moved.join(desktop.strip_prefix(&origin).unwrap());
        let expected = moved.join(root.strip_prefix(&origin).unwrap());
        let (current, host) = resolve(&new_desktop, &profile, mac, suffix).unwrap();
        assert_eq!(current, expected);
        assert_eq!(host, expected.join(format!("bin/variant1-host{suffix}")));
        assert!(!profile.exists());
        if mac {
            assert!(resolve(&expected.join("variant1-desktop"), &profile, mac, suffix).is_err());
        }
    }
}

#[test]
fn refuses_incomplete_payloads_and_internal_profiles() {
    let tmp = tempfile::tempdir().unwrap();
    let (desktop, root) = stage(tmp.path(), true, "");
    let profile = tmp.path().join("Profile");
    for name in [
        "config",
        "package.json",
        "bin",
        "bin/variant1-worker",
        "bin/variant1-host",
        "bin/_internal",
    ] {
        let parked = tmp.path().join("parked");
        fs::rename(root.join(name), &parked).unwrap();
        assert!(resolve(&desktop, &profile, true, "").is_err(), "{name}");
        fs::rename(parked, root.join(name)).unwrap();
    }
    for invalid in [
        tmp.path().to_owned(),
        root.clone(),
        root.join("new/profile"),
        root.join("../data"),
        PathBuf::from("relative"),
    ] {
        assert!(resolve(&desktop, &invalid, true, "").is_err());
    }
    assert!(!root.join("new").exists());
}

#[cfg(unix)]
#[test]
fn rejects_redirected_installation_files_and_non_executable_workers() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    let tmp = tempfile::tempdir().unwrap();
    let (desktop, root) = stage(tmp.path(), false, "");
    let link = tmp.path().join("Profile");
    symlink(&root, &link).unwrap();
    assert!(resolve(&desktop, &link.join("new"), false, "").is_err());
    let profile = tmp.path().join("Outside");
    for name in [
        "bin",
        "bin/_internal",
        "bin/variant1-host",
        "bin/variant1-worker",
        "package.json",
        "config",
    ] {
        let path = root.join(name);
        let parked = tmp.path().join("outside-file");
        fs::rename(&path, &parked).unwrap();
        symlink(&parked, &path).unwrap();
        assert!(resolve(&desktop, &profile, false, "").is_err(), "{name}");
        fs::remove_file(&path).unwrap();
        fs::rename(&parked, &path).unwrap();
    }
    for name in ["bin/variant1-worker", "bin/variant1-host"] {
        let path = root.join(name);
        // macOS can silently clear setgid on fixtures inheriting wheel from /private/tmp.
        #[cfg(target_os = "macos")]
        {
            let gid = rustix::process::getegid().as_raw();
            if path.metadata().unwrap().gid() != gid {
                std::os::unix::fs::chown(&path, None, Some(gid)).unwrap();
            }
        }
        let set_mode = |mode| {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let actual = path.metadata().unwrap().mode() & 0o7777;
            assert_eq!(actual, mode, "{name} requested {mode:o}, got {actual:o}");
        };
        for mode in [0o644, 0o4700, 0o2700] {
            set_mode(mode);
            assert!(
                resolve(&desktop, &profile, false, "").is_err(),
                "{name} {mode:o}"
            );
        }
        set_mode(0o700);
        assert!(resolve(&desktop, &profile, false, "").is_ok());
    }
}

#[test]
fn packaged_host_receives_native_mode_without_development_overrides() {
    let mut command = Command::new("fixture");
    let stripped = [
        "VARIANT1_RUST_HOST",
        "VARIANT1_RUST_KERNEL_SUPERVISOR",
        "VARIANT1_RUST_HOST_SERVICES",
        "VARIANT1_NATIVE_SMOKE",
        "VARIANT1_CUA_DRIVER",
        "VARIANT1_NODE_EXECUTABLE",
        "VARIANT1_CONVERSATION_DB",
        "VARIANT1_CONFIG",
        "PYTHONHOME",
        "PYTHONPATH",
        "VIRTUAL_ENV",
    ];
    let keys = stripped.into_iter().chain([
        "VARIANT1_SECRETSTORE_KEY",
        "VARIANT1_RUST_HOST_MODE",
        "VARIANT1_RUST_PACKAGED",
    ]);
    configure(
        &mut command,
        keys.map(|k| (OsString::from(k), OsString::from("dev-override"))),
    );
    let changes: std::collections::BTreeMap<_, _> = command
        .get_envs()
        .map(|(k, v)| (k.to_str().unwrap(), v.and_then(|s| s.to_str())))
        .collect();
    for key in stripped {
        assert_eq!(changes[key], None, "{key}");
    }
    assert_eq!(changes["VARIANT1_RUST_HOST_MODE"], Some("native"));
    assert_eq!(changes["VARIANT1_RUST_PACKAGED"], Some("1"));
    assert!(!changes.contains_key("VARIANT1_SECRETSTORE_KEY"));
}

#[test]
fn only_an_explicit_opt_out_survives_packaged_driver_configuration() {
    for v in ["0", "Disabled", "OFF", "false", "true", "other-driver"] {
        let mut cmd = Command::new("fixture");
        configure(
            &mut cmd,
            std::iter::once(("VARIANT1_CUA_DRIVER".into(), v.into())),
        );
        let flag = cmd
            .get_envs()
            .find(|(name, _)| *name == "VARIANT1_CUA_DRIVER")
            .unwrap()
            .1;
        assert_eq!(
            flag.and_then(|s| s.to_str()),
            (!matches!(v, "true" | "other-driver")).then_some("disabled")
        );
    }
}
