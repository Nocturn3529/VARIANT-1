use super::*;
use serde_json::{json, Value};

#[test]
fn staging_requires_a_complete_worker_directory_and_a_new_destination() -> Result<()> {
    let home = tempfile::tempdir()?;
    let root = home.path().canonicalize()?;
    let destination = root.join("Private 東京.app");
    let worker = root.join("variant1-worker");
    let args = [
        destination.clone().into_os_string(),
        "--worker".into(),
        worker.clone().into_os_string(),
    ];
    assert!(staging_args(&args).is_err());
    fs::write(&worker, b"fixture")?;
    fs::write(root.join("variant1-worker.json"), b"{}")?;
    assert!(staging_args(&args).is_err());
    fs::create_dir(root.join("_internal"))?;
    assert_eq!(
        staging_args(&args)?,
        (
            destination.as_path(),
            worker.as_path(),
            Components::default()
        )
    );
    assert!(!destination.exists());
    let traversal = |leaf: &str| {
        let mut path = root.join("_internal").into_os_string();
        let separator = std::path::MAIN_SEPARATOR_STR;
        path.push(format!("{separator}..{separator}{leaf}"));
        path
    };
    for (index, bad) in [
        (0, OsString::from("relative.app")),
        (0, traversal("other.app")),
        (0, root.join("missing/other.app").into()),
        (1, "--profile-dir".into()),
        (2, "variant1-worker".into()),
        (2, traversal("variant1-worker")),
    ] {
        let mut changed = args.clone();
        changed[index] = bad;
        assert!(staging_args(&changed).is_err());
    }
    let mut extra = args.to_vec();
    extra.push("--release".into());
    assert!(staging_args(&extra).is_err());
    extra[3] = "--managed-browser".into();
    assert!(staging_args(&extra)?.2.browser);
    extra.push("--managed-browser".into());
    assert!(staging_args(&extra).is_err());
    extra[4] = "--desktop-driver".into();
    let components = staging_args(&extra)?.2;
    assert!(components.driver && components.browser);
    extra[3] = "--desktop-driver".into();
    assert!(staging_args(&extra).is_err());
    extra.pop();
    let components = staging_args(&extra)?.2;
    assert!(components.driver && !components.browser);
    assert!(staging_args(&args[..2]).is_err());
    fs::create_dir(&destination)?;
    assert!(staging_args(&args).is_err());
    Ok(())
}

#[test]
fn transfer_requires_two_explicit_paths_and_a_new_destination() -> Result<()> {
    let base = tempfile::tempdir()?;
    let dir = base.path().canonicalize()?;
    let checkout = dir.join("checkout");
    let source = dir.join("source Ω");
    let target = dir.join("copy");
    fs::create_dir(&source)?;
    fs::create_dir(&checkout)?;
    let valid = [
        source.clone().into_os_string(),
        target.clone().into_os_string(),
    ];
    validate_copy(&checkout, &valid)?;
    assert!(!target.exists());
    for invalid in [
        vec![],
        vec![valid[0].clone()],
        vec![valid[0].clone(), valid[0].clone()],
        vec![valid[0].clone(), "relative".into()],
        vec![valid[0].clone(), checkout.join("copy").into_os_string()],
        vec![valid[0].clone(), valid[1].clone(), "--release".into()],
    ] {
        assert!(validate_copy(&checkout, &invalid).is_err());
    }
    Ok(())
}

#[test]
fn installation_verification_requires_two_explicit_absolute_paths() -> Result<()> {
    let base = tempfile::tempdir()?;
    let app = base.path().join("Moved app").into_os_string();
    let report = base.path().join("stage.json").into_os_string();
    validate_installation(&[app.clone(), "--record".into(), report.clone()])?;
    for invalid in [
        vec![],
        vec![app.clone(), "--record".into()],
        vec![app.clone(), "--out".into(), report.clone()],
        vec![app.clone(), "--record".into(), "relative.json".into()],
        vec!["relative".into(), "--record".into(), report],
    ] {
        assert!(validate_installation(&invalid).is_err());
    }
    Ok(())
}

#[test]
fn development_profile_is_scoped_to_the_checkout_only_on_explicit_copy_or_check() -> Result<()> {
    let base = tempfile::tempdir()?;
    let root = base.path().canonicalize()?.join("checkout");
    fs::create_dir(&root)?;
    let inside = root.join("data").into_os_string();
    let target = root.with_file_name("copy").into_os_string();
    let check = OsString::from("--check-development-profile");
    let copy = OsString::from("--copy-development-profile");
    assert_eq!(
        inspection_args(&root, std::slice::from_ref(&check))?,
        Some(vec![check.clone(), root.clone().into_os_string()])
    );
    assert_eq!(
        inspection_args(&root, &[copy.clone(), target.clone()])?,
        Some(vec![
            copy.clone(),
            root.clone().into_os_string(),
            target.clone()
        ])
    );
    let mut args = vec![
        check.clone(),
        "--verify-artifacts".into(),
        "--verify-upgrade".into(),
        "--verify-copy".into(),
        target.clone(),
    ];
    let command = inspection_args(&root, &args)?.unwrap();
    args.insert(1, root.clone().into_os_string());
    assert_eq!(command, args);
    for bad in [
        vec![check.clone(), "--verify-copy".into(), inside.clone()],
        vec![check, target.clone()],
        vec![copy.clone(), inside],
        vec![copy.clone()],
        vec![copy.clone(), root.clone().into_os_string(), target.clone()],
        vec![
            "--copy-profile".into(),
            root.clone().into_os_string(),
            target.clone(),
        ],
        vec!["--check-profile".into(), root.clone().into_os_string()],
    ] {
        assert!(inspection_args(&root, &bad).is_err());
    }
    fs::create_dir(&target)?;
    assert!(inspection_args(&root, &[copy, target]).is_err());
    assert!(inspection_args(&root, &["--check".into()])?.is_none());
    Ok(())
}

#[test]
fn installed_electron_profile_commands_keep_the_selected_source_and_target() -> Result<()> {
    let home = tempfile::tempdir()?;
    let base = home.path().canonicalize()?;
    let root = base.join("checkout");
    let data = base.join("User Data Ω");
    fs::create_dir(&root)?;
    fs::create_dir(&data)?;
    let source = data.into_os_string();
    let target = base.join("trial").into_os_string();
    let check = OsString::from("--check-electron-profile");
    let copy = OsString::from("--copy-electron-profile");
    for args in [
        vec![
            check.clone(),
            source.clone(),
            "--verify-upgrade".into(),
            "--verify-copy".into(),
            target.clone(),
        ],
        vec![copy.clone(), source.clone(), target],
    ] {
        assert_eq!(inspection_args(&root, &args)?, Some(args));
    }
    for bad in [
        vec![check.clone()],
        vec![check, root.clone().into_os_string()],
        vec![copy.clone(), source.clone()],
        vec![copy.clone(), source.clone(), source.clone()],
        vec![copy, source, root.join("inside").into_os_string()],
    ] {
        assert!(inspection_args(&root, &bad).is_err());
    }
    Ok(())
}

#[test]
fn inspection_requires_an_explicit_profile_and_separate_copy_path() -> Result<()> {
    let base = tempfile::tempdir()?;
    let root = base.path().canonicalize()?.join("checkout");
    fs::create_dir(&root)?;
    let path = base.path().join("profile").into_os_string();
    let copy = base.path().join("backup Ω").into_os_string();
    let key = if cfg!(windows) {
        OsString::from("current-user")
    } else {
        base.path().join("secretstore.key").into_os_string()
    };
    validate_inspection(&root, std::slice::from_ref(&path))?;
    validate_inspection(
        &root,
        &[path.clone(), "--verify-history".into(), copy.clone()],
    )?;
    validate_inspection(
        &root,
        &[
            path.clone(),
            "--verify-copy".into(),
            copy.clone(),
            "--verify-upgrade".into(),
            "--verify-model-key".into(),
            key,
        ],
    )?;
    for invalid in [
        vec![],
        vec![path.clone(), "--verify-copy".into()],
        vec![path.clone(), "--verify-history".into()],
        vec![
            path.clone(),
            "--verify-history".into(),
            copy.clone(),
            "--verify-copy".into(),
            copy.clone(),
        ],
        vec![path.clone(), "--verify-model-key".into(), "raw".into()],
        vec![
            path.clone(),
            "--verify-copy".into(),
            root.join("inside").into_os_string(),
        ],
        vec![
            path.clone(),
            "--verify-copy".into(),
            copy.clone(),
            "--verify-copy".into(),
            copy.clone(),
        ],
        vec![path.clone(), "--profile-dir".into(), copy.clone()],
        vec![
            path.clone(),
            "--verify-upgrade".into(),
            "--verify-upgrade".into(),
        ],
        vec![
            path.clone(),
            "--verify-artifacts".into(),
            "--verify-artifacts".into(),
        ],
        vec![path.clone(), "--release".into()],
    ] {
        assert!(validate_inspection(&root, &invalid).is_err());
    }
    assert!(!Path::new(&copy).exists() && !Path::new(&path).exists());
    Ok(())
}

#[test]
fn source_options_do_not_change_the_compatibility_launcher() -> Result<()> {
    let args = Args::parse(
        ["--check", "--profile-dir", "manual Ω", "--release"].map(Into::into),
        Some("ignored".into()),
    )?;
    assert!(args.check && args.release);
    assert_eq!(args.data.as_deref(), Some(Path::new("manual Ω")));
    let defaults = Args::parse([], Some("test environment".into()))?;
    assert!(!defaults.release && !defaults.check);
    assert_eq!(
        defaults.data.as_deref(),
        Some(Path::new("test environment"))
    );
    let trial = Args::parse(
        ["--release", "--trial-profile", "copy Ω"].map(Into::into),
        Some("unrelated".into()),
    )?;
    assert!(trial.trial && trial.release && !args.trial && !defaults.trial);
    for mode in [None, Some(OsStr::new("")), Some(OsStr::new("native"))] {
        assert!(defaults.check_mode(mode).is_ok());
        assert!(trial.check_mode(mode).is_ok());
    }
    assert!(trial.check_mode(Some(OsStr::new("native-trial"))).is_ok());
    assert!(defaults
        .check_mode(Some(OsStr::new("native-trial")))
        .is_err());
    let launch = desktop(
        Path::new("source"),
        Path::new("desktop"),
        Path::new("host"),
        &trial,
    );
    let options = launch
        .get_envs()
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(
        options[std::ffi::OsStr::new("VARIANT1_RUST_HOST_MODE")],
        Some(std::ffi::OsStr::new("native-trial"))
    );
    assert_eq!(
        options[std::ffi::OsStr::new("VARIANT1_NATIVE_DATA_DIR")],
        Some(std::ffi::OsStr::new("copy Ω"))
    );
    let regular = desktop(
        Path::new("source"),
        Path::new("desktop"),
        Path::new("host"),
        &defaults,
    );
    for isolated in [
        "VARIANT1_RUST_PEER_DISCOVERY",
        "VARIANT1_RUST_GROK_HOME",
        "VARIANT1_RUST_GROK_EXECUTABLE",
        "VARIANT1_RUST_MESSAGING",
        "VARIANT1_RUST_PROVISION_CREDENTIALS",
        "VARIANT1_RUST_MODEL_CREDENTIALS",
        "VARIANT1_RUST_SERVICE_CREDENTIALS",
        "VARIANT1_CONFIG",
        "VARIANT1_AUTOMATIONS",
        "VARIANT1_CONVERSATION_DB",
        "VARIANT1_AGENT_SNAPSHOT_DIR",
        "VARIANT1_AGENT_SNAPSHOT_DB",
        "VARIANT1_WORK_DB",
        "VARIANT1_EXECUTION_DB",
        "VARIANT1_CODING_DB",
        "VARIANT1_CODING_WORKTREE_ROOT",
        "VARIANT1_BROWSER_FABRIC_DB",
        "VARIANT1_BROWSER_PROFILE_ROOT",
        "VARIANT1_DESKTOP_FABRIC_DB",
        "VARIANT1_MESSAGING_CONFIG",
        "VARIANT1_LLM_CONFIG",
        "VARIANT1_TOOLS_CONFIG",
        "VARIANT1_DEV_RESET",
    ] {
        assert_eq!(options[std::ffi::OsStr::new(isolated)], None);
        assert!(!regular.get_envs().any(|(name, _)| name == isolated));
    }
    for bad in [
        vec!["--profile-dir"],
        vec!["--trial-profile"],
        vec!["--trial-profile", "a", "--profile-dir", "b"],
        vec!["--profile-dir", "a", "--trial-profile", "a"],
        vec!["--trial-profile", "a", "--trial-profile", "b"],
        vec!["--check", "--check"],
        vec!["--release", "--release"],
        vec!["--adapter"],
        vec!["--profile-dir", "abc", "--profile-dir", "def"],
    ] {
        assert!(Args::parse(bad.into_iter().map(Into::into), None).is_err());
    }
    Ok(())
}

#[test]
fn profiles_cannot_contain_the_checkout_or_live_inside_it() -> Result<()> {
    let work = tempfile::tempdir()?;
    let root = work.path().join("source");
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let profile = work.path().join("test Ω").join("child");
    check_profile(&root, &profile)?;
    assert!(!profile.exists());
    for path in [
        &root,
        work.path(),
        &root.join("config"),
        &work.path().join("..").join("x"),
        Path::new("relative"),
    ] {
        assert!(check_profile(&root, path).is_err());
    }
    #[cfg(unix)]
    {
        let link = work.path().join("link");
        std::os::unix::fs::symlink(&root, &link)?;
        assert!(check_profile(&root, &link.join("child")).is_err());
    }
    Ok(())
}

#[test]
fn emitted_target_must_match_manifest_name_and_mode() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = |name: &str| -> Result<PathBuf> {
        let path = dir.path().join(name);
        fs::write(&path, [])?;
        Ok(path)
    };
    let manifest = file("Cargo.toml")?;
    let name = "variant1-desktop";
    let exe = file(&format!("{name}{}", env::consts::EXE_SUFFIX))?;
    let log = json!({"reason":"compiler-artifact","manifest_path":manifest,"target":{"kind":["bin"],"name":name},
        "profile":{"test":false},"features":[],"executable":exe});
    let parse = |row: Value| build::executable(row.to_string().as_bytes(), &manifest, name, false);
    assert_eq!(parse(log.clone())?, exe);
    let repeated = format!("{log}\n{log}\n");
    assert!(build::executable(repeated.as_bytes(), &manifest, name, false).is_err());
    for (features, accepted) in [
        (json!([]), false),
        (json!(["bundled"]), true),
        (json!(["bundled", "smoke"]), false),
        (json!(["bundled", null]), false),
    ] {
        let mut record = log.clone();
        record["features"] = features;
        let checked = build::executable(record.to_string().as_bytes(), &manifest, name, true);
        assert_eq!(checked.is_ok(), accepted);
    }
    for (key, value) in [
        ("features", json!(["smoke"])),
        ("features", json!(["bundled"])),
        ("manifest_path", json!(file("different")?)),
        ("profile", json!({"test":true})),
        ("executable", json!(manifest)),
        ("target", json!({"kind":["bin"],"name":"variant1-host"})),
        ("target", json!({"kind":["test"],"name":name})),
    ] {
        let mut bad = log.clone();
        bad[key] = value;
        assert!(parse(bad).is_err());
    }
    Ok(())
}

#[test]
fn source_starts_native_and_passes_the_approved_directory() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ui = dir.path().join("desktop");
    let host = dir.path().join("host");
    let data = dir.path().join("profile Ω");
    let command = desktop(
        dir.path(),
        &ui,
        &host,
        &Args {
            data: Some(data.clone()),
            ..Args::default()
        },
    );
    let value = |name| {
        command
            .get_envs()
            .find(|(key, _)| *key == std::ffi::OsStr::new(name))
            .unwrap()
            .1
    };
    assert_eq!(command.get_program(), ui);
    assert_eq!(command.get_current_dir(), Some(dir.path()));
    assert_eq!(value("VARIANT1_NATIVE_DATA_DIR"), Some(data.as_os_str()));
    assert_eq!(value("VARIANT1_RUST_HOST"), Some(host.as_os_str()));
    assert_eq!(
        value("VARIANT1_RUST_HOST_MODE"),
        Some(std::ffi::OsStr::new("native"))
    );
    assert!(value("VARIANT1_RUST_PACKAGED").is_none());
    assert!(value("VARIANT1_NATIVE_SMOKE").is_none());
    assert!(!data.exists());
    Ok(())
}

#[test]
fn incomplete_checkout_fails_before_launch() -> Result<()> {
    let missing = tempfile::tempdir()?;
    for verify_data in [false, true] {
        assert!(worker::check(missing.path(), verify_data).is_err());
    }
    assert_eq!(fs::read_dir(missing.path())?.count(), 0);
    Ok(())
}

#[test]
fn a_stalled_worker_probe_is_reaped() -> Result<()> {
    use std::time::Duration;
    const WAIT: &str = "VARIANT1_DEV_TEST_STALLED_PROBE";
    if env::var_os(WAIT).is_some() {
        std::thread::sleep(Duration::from_secs(10));
        return Ok(());
    }
    let mut process = Command::new(env::current_exe()?)
        .args(["--exact", "tests::a_stalled_worker_probe_is_reaped"])
        .env(WAIT, "1")
        .stdout(std::process::Stdio::null())
        .spawn()?;
    assert!(worker::wait(&mut process, Duration::from_millis(40)).is_err());
    assert!(process.try_wait()?.is_some_and(|status| !status.success()));
    Ok(())
}
