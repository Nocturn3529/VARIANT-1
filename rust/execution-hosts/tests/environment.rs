use std::collections::BTreeMap;
use std::env;
use std::process::Command;
use variant1_execution_hosts::{
    bounded::{run_bounded, Limits},
    filter_environment, inherited_environment, SpawnSpec, Transport,
};

const HIDDEN: &[&str] = &[
    "VARIANT1_RUST_MODEL_CREDENTIALS",
    "variant1_rust_host",
    "VarianT1_RuSt_CUSTOM_SETTING",
    "VARIANT1_RUST_",
    "vArIaNt1_SeCrEtStOrE_kEy",
];
const PRESERVED: &[&str] = &[
    "VARIANT1_KERNEL_PARENT_PID",
    "VARIANT1_BACKEND_INSTANCE_ID",
    "VARIANT1_KERNEL_GATE_FILE",
    "VARIANT1_KERNEL_GATE_TOKEN",
    "VARIANT1_KERNEL_GATE_TIMEOUT_S",
    "VARIANT1_KERNEL_BRIDGE_SECRET",
    "VARIANT1_UI_PID",
    "VARIANT1_SECRETSTORE_KEY_SUFFIX",
    "APP_VARIANT1_RUST_TEST",
    "VARIANT1_RUST",
    "PROJECT_SETTING",
];

fn fixture_env() -> BTreeMap<String, String> {
    let mut vars: BTreeMap<String, String> = HIDDEN
        .iter()
        .chain(PRESERVED)
        .map(|&key| (key.into(), "synthetic".into()))
        .collect();
    vars.insert("LANG".into(), "C".into());
    if let Ok(root) = env::var("SystemRoot") {
        vars.insert("SystemRoot".into(), root);
    }
    vars
}

fn check(vars: &BTreeMap<String, String>, explicit: bool) {
    assert_eq!(vars["LANG"], "C");
    for key in HIDDEN {
        assert!(
            !vars.keys().any(|name| name.eq_ignore_ascii_case(key)),
            "unexpected {key}"
        );
    }
    for key in PRESERVED {
        assert_eq!(
            vars.get(*key).map(String::as_str),
            explicit.then_some("synthetic"),
            "{key}"
        );
    }
}

#[test]
#[ignore = "local subprocess fixture"]
fn verify_environment() {
    if env::var_os("CHECK_INHERITANCE").is_some() {
        for key in HIDDEN {
            assert_eq!(env::var(key).as_deref(), Ok("synthetic"));
        }
        check(&inherited_environment().collect(), false);
    } else {
        check(&env::vars().collect(), true);
    }
}

#[test]
fn only_explicit_environments_keep_gate_and_owner_bindings() {
    let exe = env::current_exe().unwrap();
    let args = ["--ignored", "--exact", "verify_environment", "--nocapture"];
    let inherited = Command::new(&exe)
        .args(args)
        .env_clear()
        .envs(fixture_env())
        .env("CHECK_INHERITANCE", "1")
        .output()
        .unwrap();
    assert!(
        inherited.status.success(),
        "{}",
        String::from_utf8_lossy(&inherited.stderr)
    );
    let spec = SpawnSpec {
        argv: std::iter::once(exe.to_str().unwrap())
            .chain(args)
            .map(str::to_owned)
            .collect(),
        cwd: env::current_dir().unwrap().display().to_string(),
        env: fixture_env(),
        shell: false,
        transport: Transport::Pipe,
        cols: 0,
        rows: 0,
    };
    let result = run_bounded(spec, b"", &Limits::default(), || false).unwrap();
    assert_eq!(
        result.returncode,
        0,
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn ambient_launch_keeps_absolute_paths_and_no_loader_or_startup_overrides() {
    let root = env::current_dir().unwrap();
    let path = env::join_paths([
        std::path::Path::new(""),
        std::path::Path::new("relative"),
        root.as_path(),
        std::path::Path::new("."),
    ])
    .unwrap();
    let vars = [
        "LD_LIBRARY_PATH",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_FRAMEWORK_PATH",
        "PYTHONINSPECT",
        "PYTHONPATH",
        "PYTHONSTARTUP",
        "PYTHONHOME",
        "pYtHoNeXeCuTaBlE",
        "_PYI_APPLICATION_HOME_DIR",
        "__PYVENV_LAUNCHER__",
        "VIRTUAL_ENV",
        "BASH_ENV",
        "ENV",
        "ZDOTDIR",
        "NODE_OPTIONS",
        "PIP_CONFIG_FILE",
        "SSH_AUTH_SOCK",
        "GIT_CONFIG_VALUE_0",
        "GIT_CONFIG_COUNT",
        "HTTP_PROXY",
        "DATABASE_URL",
        "SESSION_ID",
        "LC_PRIVATE",
        "CUSTOM",
        "TEMP",
        "SHELL",
    ]
    .into_iter()
    .map(|key| (key.into(), "private-marker".into()))
    .chain([
        ("LANG".into(), "C".into()),
        ("PATH".into(), path),
        ("HOME".into(), root.as_os_str().to_owned()),
    ]);
    let filtered: BTreeMap<_, _> = filter_environment(vars).collect();
    assert_eq!(filtered.len(), 3);
    assert_eq!(filtered["LANG"], "C");
    assert_eq!(std::path::Path::new(&filtered["HOME"]), root);
    assert_eq!(
        env::split_paths(&filtered["PATH"]).collect::<Vec<_>>(),
        [root]
    );
}
