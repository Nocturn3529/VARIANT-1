use super::*;

fn owner() -> Owner {
    Owner {
        ui_pid: Some(process::id()),
        started_at: birth(process::id()).unwrap(),
    }
}

fn publish(path: &Path) -> Result<PortFile> {
    owner().publish(path, 44123, "token", "0.1.0", "instance")
}

#[test]
fn startup_uses_real_birth_and_rejects_reused_ui_identity() {
    let active = owner();
    assert!(active.started_at > 0.0);
    assert_eq!(active.started_at, birth(process::id()).unwrap());
    assert!(!active.desktop_gone());
    let reused = Owner {
        started_at: active.started_at - 1.0,
        ..active
    };
    assert!(reused.desktop_gone());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("backend.json");
    fs::write(&path, "prior").unwrap();
    assert!(reused.publish(&path, 123, "t", "v", "id").is_err());
    assert_eq!(fs::read(&path).unwrap(), b"prior");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn desktop_handshake_is_private_exclusive_and_scoped_to_its_lifetime() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile/backend.json");
    let registration = publish(&path).unwrap();
    let bytes = fs::read(&path).unwrap();
    let record: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        record,
        json!({
            "port": 44123, "pid": process::id(), "token": "token", "version": "0.1.0",
            "instance_id": "instance", "process_started_at": owner().started_at, "host_runtime": "rust",
            "ui_pid": process::id()
        })
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    }
    assert!(publish(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    drop(registration);
    assert!(!path.exists());
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 0);
}

#[test]
fn only_a_stale_record_can_be_replaced_and_foreign_edits_survive_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("backend.json");
    let independent = Owner {
        ui_pid: None,
        ..owner()
    };
    assert!(!independent.desktop_gone());
    fs::write(&path, json!({"pid": process::id()}).to_string()).unwrap();
    assert!(publish(&path).is_err());
    fs::write(
        &path,
        json!({"pid": process::id(), "process_started_at": independent.started_at - 1.0})
            .to_string(),
    )
    .unwrap();
    let registration = independent
        .publish(&path, 43123, "t", "v", "new-id")
        .unwrap();
    let record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(record.get("ui_pid").is_none());
    assert_eq!(record["instance_id"], "new-id");
    fs::write(&path, "replacement").unwrap();
    drop(registration);
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
}

#[test]
fn concurrent_publication_has_one_winner_even_with_a_stale_record() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("backend.json");
    fs::write(&path, "stale").unwrap();
    let barrier = std::sync::Barrier::new(6);
    std::thread::scope(|s| {
        let threads: Vec<_> = (0..6)
            .map(|_| {
                s.spawn(|| {
                    barrier.wait();
                    publish(&path)
                })
            })
            .collect();
        let registrations: Vec<_> = threads
            .into_iter()
            .filter_map(|t| t.join().unwrap().ok())
            .collect();
        assert_eq!(registrations.len(), 1);
        assert!(path.is_file());
    });
    assert!(!path.exists());
}

#[cfg(unix)]
#[test]
fn symlinks_and_identical_replacement_files_are_never_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("backend.json");
    let other = dir.path().join("other");
    fs::write(&other, "untouched").unwrap();
    std::os::unix::fs::symlink(&other, &path).unwrap();
    assert!(publish(&path).is_err());
    assert_eq!(fs::read(&other).unwrap(), b"untouched");
    fs::remove_file(&path).unwrap();
    let registration = publish(&path).unwrap();
    fs::copy(&path, &other).unwrap();
    fs::rename(&other, &path).unwrap();
    drop(registration);
    assert!(path.exists());
}

#[test]
fn only_the_matching_port_and_supported_launch_arguments_are_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("port file.json");
    let path_arg = path.as_os_str().to_owned();
    let args = vec!["--port-file".into(), path_arg.clone()];
    assert!(same_port_file(&args, &path));
    assert!(!same_port_file(&args, &dir.path().join("other")));
    assert!(!same_port_file(&args, Path::new("relative")));
    let mut extended = args.clone();
    extended.extend([
        "--port".into(),
        "0".into(),
        "--app-root".into(),
        dir.path().into(),
    ]);
    assert!(same_port_file(&extended, &path));
    let proof = [OsString::from("--recover-record"), "e2".repeat(32).into()];
    extended.extend(proof.clone());
    assert!(same_port_file(&extended, &path));
    extended.extend(proof);
    assert!(!same_port_file(&extended, &path));
    for suffix in [
        vec!["--recover-record".into(), "A".repeat(64).into()],
        vec!["--recover-record".into(), "0".repeat(63).into()],
        vec!["--port-file".into(), path_arg],
        vec!["--port".into(), "65536".into()],
        vec!["--other".into(), "junk".into()],
        vec!["--app-root".into(), "relative".into()],
        vec!["--port".into()],
    ] {
        let mut invalid = args.clone();
        invalid.extend(suffix);
        assert!(!same_port_file(&invalid, &path));
    }
}

#[test]
fn checked_recovery_revalidates_a_private_record_before_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("backend.json");
    let current = owner();
    let record = json!({
        "pid": process::id(), "ui_pid": process::id(), "process_started_at": current.started_at - 1.,
        "token": "test-token-123456789", "version": "prior", "instance_id": "prior-instance", "port": 40551
    });
    let bytes = record.to_string();
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let launch = || current.publish_checked(&path, 52222, "token", "new", "new-id", Some(&digest));
    assert!(launch().is_err());
    assert!(!path.exists());
    let file = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    fs::write(file.path(), &bytes).unwrap();
    drop(file.persist(&path).unwrap());
    let (guard, original) = read_record(&path).unwrap().unwrap();
    assert!(unchanged(&guard, &original).unwrap());
    #[cfg(unix)]
    {
        fs::write(&path, format!("{bytes} ")).unwrap();
        assert!(!unchanged(&guard, &original).unwrap());
        fs::write(&path, &bytes).unwrap();
    }
    drop(guard);
    let registration = launch().unwrap();
    assert_ne!(fs::read_to_string(&path).unwrap(), bytes);
    drop(registration);
    assert!(!path.exists());
}

#[test]
fn helpers_are_quiet_on_invalid_identity_and_do_not_handle_normal_startup() {
    for pid in ["", "bad", "-10", "0", "1", "2147483648"] {
        assert_eq!(valid_pid(pid), None);
    }
    assert_eq!(helper(&[]), None);
    assert_eq!(helper(&["--port-file".into()]), None);
    assert_eq!(helper(&["--check-backend-owner".into()]), Some(1));
    assert_eq!(helper(&["--check-backend-group".into()]), Some(1));
    let me = process::id().to_string();
    assert!(engine(std::slice::from_ref(&me)).is_none());
    let args = [
        me,
        owner().started_at.to_string(),
        "unrelated".into(),
        env::temp_dir().to_string_lossy().into_owned(),
    ];
    assert!(backend_owner(&args).is_none());
}

#[cfg(unix)]
#[test]
fn group_requires_gone_leader_living_member_and_matching_owner_and_nonce() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let me = process::id().to_string();
    if env::var("VARIANT1_TEST_GROUP_MEMBER").is_ok() {
        println!("member-ready {me}");
        io::copy(&mut io::stdin(), &mut io::sink()).unwrap();
        return;
    }
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", r#"exec 3<&0; "$1" --exact "$2" --nocapture <&3 & wait"#, "sh"])
        .arg(env::current_exe().unwrap())
        .arg("identity::tests::group_requires_gone_leader_living_member_and_matching_owner_and_nonce")
        .env("VARIANT1_TEST_GROUP_MEMBER", "1")
        .env(INSTANCE, "test-group")
        .env(UI_PID, &me)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut leader = command.spawn().unwrap();
    let lifetime = leader.stdin.take().unwrap();
    let mut lines = BufReader::new(leader.stdout.take().unwrap()).lines();
    let member = lines
        .find_map(|result| {
            let line = result.unwrap();
            valid_pid(line.split_once("member-ready ")?.1)
        })
        .unwrap();
    let mut args = [leader.id().to_string(), "test-group".into(), me];
    assert!(!owns_group(&args));
    leader.kill().unwrap();
    leader.wait().unwrap();
    assert_eq!(alive(leader.id(), f64::MAX), Some(false));
    assert!(owns_group(&args));
    args[1] = "different".into();
    assert!(!owns_group(&args));
    args[1] = "test-group".into();
    args[2] = leader.id().to_string();
    assert!(!owns_group(&args));
    assert_eq!(alive(member, f64::MAX), Some(true));
    drop(lifetime);
    for _ in 0..100 {
        if alive(member, f64::MAX) == Some(false) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("helper fixture did not exit");
}
