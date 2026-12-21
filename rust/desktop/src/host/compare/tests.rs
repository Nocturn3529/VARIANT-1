mod artifacts;
mod jobs;

use super::*;
use serde_json::{Value, json};
use std::{ffi::OsStr, path::Path, sync::atomic::Ordering};

fn sample() -> Value {
    json!({
        "schema":"variant1.profile-check.v1", "status":"ok", "host_locks_verified":true,
        "warnings":[], "verified_upgrades":["conversations","astb"],
        "verified_history":{"branches":2,"extended_branches":1,"nodes":4,"edges":2,"turns":2},
        "verified_receipts":{"run_settlements":2},
        "trial_additions":{"live_branches":1,"nodes":4,"edges":2,"turns":2,"run_settlements":1,
            "tool_admissions":2,"tool_outcomes":1},
        "trial_profile":{"schema":"variant1.profile-check.v1","status":"ok","warnings":[],
            "host_locks_verified":true,"verified_upgrades":["astb","conversations","tools"]}
    })
}

fn parse(value: &Value) -> Result<Report, Failure> {
    report::parse(value.to_string().as_bytes(), 0, Source::Standalone, false)
}

#[test]
fn counts_keep_absent_stores_distinct_from_zero_and_split_trial_findings() {
    let mut data = sample();
    let result = parse(&data).unwrap();
    assert_eq!(result.rows.len(), 7);
    assert_eq!(
        result.rows[0],
        Row {
            label: "Live branches",
            retained: Some(2),
            added: 1
        }
    );
    assert_eq!(
        result.rows[5],
        Row {
            label: "Admitted tool calls",
            retained: None,
            added: 2
        }
    );
    assert_eq!(result.extended_branches, 1);
    assert!(result.original.is_empty() && result.trial.is_empty());
    data["status"] = json!("review");
    data["warnings"] = json!(["custom_settings_locations", "trial_needs_review"]);
    data["trial_profile"]["status"] = json!("review");
    data["trial_profile"]["warnings"] = json!(["pending_reply", "private-sentinel"]);
    let result = parse(&data).unwrap();
    assert_eq!(result.original.len(), 1);
    assert_eq!(result.trial.len(), 2);
    assert!(!format!("{result:?}").contains("private-sentinel"));
}

#[test]
fn separates_profile_and_config_permissions_on_each_side() {
    let mut data = sample();
    data["status"] = json!("review");
    data["warnings"] = json!(["profile_directory_permissions", "trial_needs_review"]);
    data["trial_profile"]["status"] = json!("review");
    data["trial_profile"]["warnings"] = json!(["config_directory_permissions"]);
    let result = parse(&data).unwrap();
    assert_eq!(result.original.len(), 1);
    assert!(result.original[0].contains("profile folder permissions"));
    assert_eq!(result.trial.len(), 1);
    assert!(result.trial[0].contains("config folder permissions"));
}

#[test]
fn requires_matched_scope_complete_counts_and_both_stopped_checks() {
    let mut data = sample();
    data["profile_scope"] = json!("electron");
    assert!(report::parse(data.to_string().as_bytes(), 0, Source::Electron, false).is_ok());
    assert_eq!(parse(&data), Err(INVALID));
    for (pointer, value) in [
        ("/verified_history/extended_branches", json!(3)),
        ("/trial_profile/schema", json!("old")),
        ("/trial_profile/status", json!("review")),
        ("/warnings", json!(["trial_needs_review"])),
        ("/host_locks_verified", json!(false)),
        ("/verified_upgrades", json!([])),
        ("/trial_additions/turns", json!("2")),
        ("/trial_additions/edges", Value::Null),
        ("/trial_additions/live_branches", json!(u64::MAX)),
        (
            "/verified_receipts",
            json!({"tool_outcomes":1,"budget_events":2}),
        ),
    ] {
        let mut item = sample();
        *item.pointer_mut(pointer).unwrap() = value;
        assert_eq!(parse(&item), Err(INVALID), "{pointer}");
    }
    let raw = sample()
        .to_string()
        .replace("\"nodes\":4", "\"nodes\":4,\"nodes\":4");
    assert_eq!(
        report::parse(raw.as_bytes(), 0, Source::Standalone, false),
        Err(INVALID)
    );
    assert_eq!(
        report::parse(
            sample().to_string().as_bytes(),
            1,
            Source::Standalone,
            false
        ),
        Err(INVALID)
    );
}

#[test]
fn blocked_results_never_expose_process_output_or_paths() {
    for reason in [
        "receipts_unverified",
        "history_unverified",
        "private-sentinel",
    ] {
        let raw = json!({"schema":"variant1.profile-check.v1","status":"blocked","reason":reason})
            .to_string();
        let failure = report::parse(raw.as_bytes(), 1, Source::Electron, false).unwrap_err();
        assert_ne!(failure, INVALID);
        assert!(!failure.message.contains("private-sentinel"));
        assert_eq!(
            report::parse(raw.as_bytes(), 0, Source::Electron, false),
            Err(INVALID)
        );
    }
}

#[test]
fn separated_inspection_uses_only_the_requested_profile_pair() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("checkout");
    let mut request = Request {
        source: Source::Electron,
        verify_artifacts: false,
        original: home.path().join("Original"),
        trial: home.path().join("Trial Ω"),
    };
    let exe = Path::new("only-a-fixture");
    let cmd = process::command(&request, &root, exe).unwrap();
    assert_eq!(
        cmd.get_args().collect::<Vec<_>>(),
        [
            OsStr::new("--check-electron-profile"),
            request.original.as_os_str(),
            OsStr::new("--verify-history"),
            request.trial.as_os_str(),
            OsStr::new("--verify-upgrade")
        ]
    );
    assert!(
        !cmd.get_envs()
            .any(|(name, _)| name == "VARIANT1_SECRETSTORE_KEY" || name == "VARIANT1_DATA_DIR")
    );
    request.verify_artifacts = true;
    let opted_in = process::command(&request, &root, exe).unwrap();
    assert!(
        opted_in
            .get_args()
            .eq(cmd.get_args().chain([OsStr::new("--verify-artifacts")]))
    );
    request.source = Source::Development;
    assert!(process::command(&request, &root, exe).is_err());
    request.original.clear();
    let command = process::command(&request, &root, exe);
    if cfg!(feature = "bundled") {
        assert!(command.is_err());
    } else {
        assert_eq!(command.unwrap().get_args().nth(1), Some(root.as_os_str()));
    }
    request.source = Source::Standalone;
    request.original = request.trial.join("nested");
    assert!(process::command(&request, &root, exe).is_err());
    let cancelled = Arc::new(AtomicBool::new(false));
    cancelled.store(true, Ordering::Release);
    assert_eq!(
        run(request, cancelled).unwrap_err().message,
        "Comparison cancelled."
    );
}

#[cfg(unix)]
#[test]
fn child_output_and_wait_are_bounded() {
    use std::{process::Command, time::Duration};
    let never = AtomicBool::new(false);
    let mut printf = Command::new("/usr/bin/printf");
    printf.args(["%s", "ok"]);
    assert_eq!(
        process::collect(printf, &never, Duration::from_secs(5)).unwrap(),
        (b"ok".to_vec(), 0)
    );
    let mut too_much = Command::new("/usr/bin/printf");
    too_much.args(["%150000s", "x"]);
    assert_eq!(
        process::collect(too_much, &never, Duration::from_secs(5)),
        Err(INVALID)
    );
    let mut sleep = Command::new("/bin/sleep");
    sleep.arg("5");
    let failure = process::collect(sleep, &never, Duration::from_millis(50)).unwrap_err();
    assert!(failure.message.contains("timed out"));
}
