use std::collections::BTreeMap;
use std::env;
use std::process::Command;
use variant1_execution_hosts::{
    bounded::{run_bounded, Limits},
    inherited_environment, SpawnSpec, Transport,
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
];

fn fixture_env() -> BTreeMap<String, String> {
    let mut vars: BTreeMap<String, String> = HIDDEN
        .iter()
        .chain(PRESERVED)
        .map(|&key| (key.into(), "synthetic".into()))
        .collect();
    if let Ok(root) = env::var("SystemRoot") {
        vars.insert("SystemRoot".into(), root);
    }
    vars
}

fn check(vars: &BTreeMap<String, String>) {
    for key in HIDDEN {
        assert!(
            !vars.keys().any(|name| name.eq_ignore_ascii_case(key)),
            "unexpected {key}"
        );
    }
    for key in PRESERVED {
        assert_eq!(
            vars.get(*key).map(String::as_str),
            Some("synthetic"),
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
        check(&inherited_environment().collect());
    } else {
        check(&env::vars().collect());
    }
}

#[test]
fn inherited_and_explicit_environments_keep_gate_and_owner_bindings() {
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
