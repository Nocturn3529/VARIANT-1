use super::*;
use std::fs;
use variant1_execution_hosts::bounded::{run_bounded, Limits};

#[cfg(windows)]
#[test]
fn scratch_cleanup_handles_a_transient_windows_sharing_violation() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let root = tempfile::tempdir()?;
    let client = MutationWorkerClient::packaged(&std::env::current_exe()?, root.path())?;
    let scratch = client.root.mutation()?;
    let path = scratch.path().to_owned();
    let file = path.join("late-close");
    fs::write(&file, b"fixture")?;
    let handle = fs::File::options().read(true).share_mode(0).open(&file)?;
    let locked = fs::remove_file(&file).unwrap_err();
    assert_eq!(locked.raw_os_error(), Some(32));
    assert!(retry_workspace_remove(&locked));
    assert!(!retry_workspace_remove(&io::Error::from_raw_os_error(87)));
    let release = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        drop(handle);
    });
    remove_workspace(scratch)?;
    release.join().unwrap();
    assert!(!path.exists());
    Ok(())
}

const OVERRIDES: &[&str] = &[
    "PYTHONHOME",
    "PYTHONPATH",
    "PYTHONUSERBASE",
    "PYTHONEXECUTABLE",
    "__PYVENV_LAUNCHER__",
    "VIRTUAL_ENV",
    "CONDA_PREFIX",
    "CONDA_DEFAULT_ENV",
    "PythonHome",
    "PYTHONSTARTUP",
    "PYTHONINSPECT",
    "_PYI_APPLICATION_HOME_DIR",
    "LD_PRELOAD",
    "DYLD_INSERT_LIBRARIES",
    "DATABASE_URL",
    "UNRELATED",
    "VARIANT1_KERNEL_BRIDGE_SECRET",
    "VARIANT1_RUST_MODEL_CREDENTIALS",
];

fn spec(client: &MutationWorkerClient, cwd: &Path) -> Result<SpawnSpec> {
    let absent = path_text(&cwd.join("absent"))?;
    let mut variables = BTreeMap::from([
        ("HOME".to_owned(), path_text(cwd)?),
        ("USERPROFILE".to_owned(), path_text(cwd)?),
        ("PYTHONNOUSERSITE".to_owned(), "0".to_owned()),
        ("PYTHONIOENCODING".to_owned(), "ascii".to_owned()),
        ("PYTHONUTF8".to_owned(), "0".to_owned()),
        ("LANG".to_owned(), "C".to_owned()),
    ]);
    for key in OVERRIDES {
        variables.insert((*key).to_owned(), absent.clone());
    }
    #[cfg(windows)]
    for key in ["SystemRoot", "WINDIR"] {
        if let Ok(value) = std::env::var(key) {
            variables.insert(key.to_owned(), value);
        }
    }
    client.launch_spec(
        path_text(cwd)?,
        &cwd.join("gate"),
        "test",
        variables
            .into_iter()
            .map(|(key, value)| (key.into(), value.into())),
    )
}

fn interpreter(root: &Path) -> std::path::PathBuf {
    root.join(if cfg!(windows) {
        "worker/.venv/Scripts/python.exe"
    } else {
        "worker/.venv/bin/python"
    })
}

#[test]
fn all_mutation_launch_modes_isolate_host_variables() -> Result<()> {
    let home = tempfile::tempdir()?;
    let root = home.path();
    let scratch = root.join("work");
    let python = interpreter(root);
    let script = root.join("worker/kernel_runtime/mutation_worker.py");
    for path in [&python, &script] {
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, b"fixture")?;
    }
    let source = spec(&MutationWorkerClient::source(root, &scratch)?, root)?;
    assert_eq!(source.argv.last(), Some(&path_text(&script)?));
    assert!(OVERRIDES.iter().all(|key| !source.env.contains_key(*key)));
    assert_eq!(source.env["PYTHONNOUSERSITE"], "1");
    assert_eq!(source.env["VARIANT1_KERNEL_GATE_TOKEN"], "test");
    let custom = spec(
        &MutationWorkerClient::new(&scratch, source.argv.clone())?,
        root,
    )?;
    let packaged = spec(&MutationWorkerClient::packaged(&python, &scratch)?, root)?;
    assert_eq!(custom.argv, source.argv);
    assert_eq!(
        packaged.argv,
        [path_text(&python)?, "--mutation-worker".into()]
    );
    for launch in [&source, &custom, &packaged] {
        assert!(OVERRIDES.iter().all(|key| !launch.env.contains_key(*key)));
        assert_eq!(launch.env["LANG"], "C");
        assert_eq!(launch.env["HOME"], path_text(root)?);
        assert_eq!(launch.env["TMPDIR"], path_text(root)?);
        assert_eq!(launch.env["VARIANT1_KERNEL_GATE_TOKEN"], "test");
        assert_eq!(launch.env["PYTHONIOENCODING"], "utf-8");
    }
    Ok(())
}

#[test]
fn source_interpreter_ignores_a_stale_ambient_python_installation() -> Result<()> {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    let python = interpreter(app);
    if !python.is_file() {
        eprintln!("Skipping source interpreter launch without checkout Python");
        return Ok(());
    }
    let home = tempfile::tempdir()?;
    let root = home.path();
    let worker = MutationWorkerClient::source(app, &root.join("work"))?;
    let mut launch = spec(&worker, root)?;
    assert_eq!(launch.argv[0], path_text(&python)?);
    let script = launch.argv.last_mut().unwrap();
    assert_eq!(
        *script,
        path_text(&app.join("worker/kernel_runtime/mutation_worker.py"))?
    );
    let stand_in = root.join("worker Ω.py");
    *script = path_text(&stand_in)?;
    launch.env.insert(
        "EXPECTED_PREFIX".into(),
        path_text(&app.join("worker/.venv"))?,
    );
    fs::write(
        &stand_in,
        r#"import os, sys
assert all(k not in os.environ for k in ("DATABASE_URL", "PYTHONSTARTUP", "LD_PRELOAD", "UNRELATED"))
assert sys.flags.isolated and sys.flags.no_user_site and sys.flags.dont_write_bytecode
assert sys.stdin.encoding.lower() == sys.stdout.encoding.lower() == "utf-8"
assert sys.stdout.write_through and os.path.samefile(sys.prefix, os.environ["EXPECTED_PREFIX"])
print("checked")
"#,
    )?;
    let result = run_bounded(
        launch,
        b"",
        &Limits {
            timeout: Duration::from_secs(10),
            ..Default::default()
        },
        || false,
    )?;
    assert!(!result.timed_out);
    assert_eq!(result.returncode, 0);
    assert_eq!(result.stdout.trim_ascii(), b"checked");
    Ok(())
}
