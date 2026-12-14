use std::{fs, process::Command};

#[test]
fn check_rejects_regular_profiles_before_testing_the_worker_or_building() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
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
    let regular = app_data.join("VARIANT-1");
    let nested = native.join("nested");
    fs::create_dir_all(&regular).unwrap();
    fs::create_dir_all(&nested).unwrap();

    for path in [native, nested, regular, app_data.clone()] {
        let reply = Command::new(env!("CARGO_BIN_EXE_variant1-native-dev"))
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("APPDATA", &app_data)
            .env("LOCALAPPDATA", home.join("local"))
            .env("XDG_CONFIG_HOME", &app_data)
            .env("CARGO", home.join("missing-cargo"))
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
