use super::*;
use std::ffi::OsStr;

fn base() -> &'static Path {
    Path::new(if cfg!(windows) {
        r"C:\source"
    } else {
        "/source"
    })
}

fn interpreter(root: &Path) -> PathBuf {
    root.join(if cfg!(windows) {
        "backend/.venv/Scripts/python.exe"
    } else {
        "backend/.venv/bin/python"
    })
}

fn environment() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("PYTHONEXECUTABLE".into(), "other".into()),
        ("__PyVenv_Launcher__".into(), "other".into()),
        ("PYTHONEXECUTABLE_EXTRA".into(), "keep".into()),
        ("PATH".into(), "keep".into()),
    ])
}

fn verify_checkout(name: &OsStr) {
    let root = base().join(name);
    let python = interpreter(&root);
    let script = root.join("backend/kernel_runtime/worker_main.py");
    for main in [None, Some(script.as_path())] {
        let mut env = environment();
        isolate_checkout_python(&mut env, &python, main);
        assert_eq!(
            env,
            BTreeMap::from([
                ("PYTHONEXECUTABLE_EXTRA".into(), "keep".into()),
                ("PATH".into(), "keep".into()),
            ])
        );
    }
    let wrong_checkout = base()
        .join("other")
        .join("backend/kernel_runtime/worker_main.py");
    let custom = root.join("backend/kernel_runtime/custom.py");
    for main in [wrong_checkout, custom] {
        let mut env = environment();
        isolate_checkout_python(&mut env, &python, Some(&main));
        assert_eq!(env, environment());
    }
}

#[test]
fn checkout_script_must_match_the_interpreter_location() {
    verify_checkout(OsStr::new("checkout Ω"));
}

#[cfg(unix)]
#[test]
fn directory_names_are_compared_as_os_paths() {
    use std::os::unix::ffi::OsStrExt;
    let first = base().join(OsStr::from_bytes(b"checkout-\xff"));
    let second = base().join(OsStr::from_bytes(b"checkout-\xfe"));
    verify_checkout(first.file_name().unwrap());
    let mut env = environment();
    isolate_checkout_python(
        &mut env,
        &interpreter(&first),
        Some(&second.join("backend/kernel_runtime/worker_main.py")),
    );
    assert_eq!(env, environment());
}

#[test]
fn unrelated_interpreters_keep_their_environment() {
    let root = base();
    let script = root.join("backend/kernel_runtime/worker_main.py");
    for python in [
        root.join("bin/variant1-worker"),
        root.join("bin/python"),
        root.join("Scripts/python.exe"),
        interpreter(Path::new("relative")),
    ] {
        for main in [None, Some(script.as_path())] {
            let mut env = environment();
            isolate_checkout_python(&mut env, &python, main);
            assert_eq!(env, environment());
        }
    }
}
