use super::*;
use serde_json::json;

const CHAT: &str = "Project / 東京";

fn fixture(runtime: Runtime, trial: bool, pinned: Option<&str>) -> (Greeting, Value) {
    let record = Record {
        pid: 100,
        ui_pid: 200,
        process_started_at: 1.0,
        port: 1234,
        token: "placeholder".into(),
        version: "1.2.3-test".into(),
        instance_id: "a".repeat(32),
    };
    let mut frame = json!({
        "type":"hello", "ready":true, "version":record.version, "instance_id":record.instance_id,
        "submission_origin":"window_id", "model_ready":false
    });
    if runtime == Runtime::Native {
        frame["host_runtime"] = "rust".into();
        frame["service_runtime"] = "native".into();
        frame["trial_profile"] = trial.into();
        frame["chat_windows"] = true.into();
        frame["view_role"] = if pinned.is_some() {
            "detached_chat"
        } else {
            "main"
        }
        .into();
        frame["view_chat_id"] = pinned.unwrap_or("current").into();
        frame["view_handoff"] = pinned.is_some().into();
    }
    (Greeting::new(&record, runtime, trial, pinned), frame)
}

#[test]
fn each_window_requires_the_launched_instance_version_and_explicit_readiness() {
    for (runtime, trial, pinned) in [
        (Runtime::Python, false, None),
        (Runtime::Adapter, false, None),
        (Runtime::Native, false, None),
        (Runtime::Native, true, None),
        (Runtime::Native, false, Some(CHAT)),
        (Runtime::Native, true, Some(CHAT)),
    ] {
        let (greeting, frame) = fixture(runtime, trial, pinned);
        assert!(greeting.accepts(&frame));
        for key in ["type", "ready", "instance_id", "version"] {
            let mut bad = frame.clone();
            bad.as_object_mut().unwrap().remove(key);
            assert!(!greeting.accepts(&bad), "{key}");
            for value in [
                Value::Null,
                json!(false),
                json!(1),
                json!("true"),
                json!(""),
            ] {
                bad[key] = value;
                assert!(!greeting.accepts(&bad), "{key}");
            }
        }
        for (key, value) in [
            ("type", "hello:ack"),
            ("version", "1.2.3"),
            ("instance_id", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab"),
        ] {
            let mut bad = frame.clone();
            bad[key] = value.into();
            assert!(!greeting.accepts(&bad));
        }
    }
}

#[test]
fn native_runtime_trial_and_window_scope_cannot_be_exchanged() {
    for trial in [false, true] {
        for pinned in [None, Some(CHAT)] {
            let (greeting, frame) = fixture(Runtime::Native, trial, pinned);
            for (key, value) in [
                ("host_runtime", json!("python")),
                ("service_runtime", json!("adapter")),
                ("trial_profile", json!(!trial)),
                ("view_handoff", json!(pinned.is_none())),
                (
                    "view_role",
                    json!(if pinned.is_none() {
                        "detached_chat"
                    } else {
                        "main"
                    }),
                ),
                ("view_chat_id", json!("")),
            ] {
                let mut bad = frame.clone();
                bad.as_object_mut().unwrap().remove(key);
                assert!(!greeting.accepts(&bad), "{key}");
                for v in [Value::Null, value, json!(0)] {
                    bad[key] = v;
                    assert!(!greeting.accepts(&bad), "{key}");
                }
            }
            for id in [" ", " malformed", "control\nchat", "trailing "] {
                let mut bad = frame.clone();
                bad["view_chat_id"] = id.into();
                assert!(!greeting.accepts(&bad));
            }
            let mut other = frame.clone();
            other["view_chat_id"] = "other".into();
            assert_eq!(greeting.accepts(&other), pinned.is_none());
        }
    }
}

#[test]
fn direct_and_adapted_python_require_unmarked_main_greetings() {
    let (_, native) = fixture(Runtime::Native, false, None);
    for runtime in [Runtime::Python, Runtime::Adapter] {
        let (greeting, mut frame) = fixture(runtime, false, None);
        frame.as_object_mut().unwrap().remove("submission_origin");
        assert!(greeting.accepts(&frame));
        assert!(!greeting.accepts(&native));
        assert!(!fixture(runtime, true, None).0.accepts(&frame));
        assert!(!fixture(runtime, false, Some(CHAT)).0.accepts(&frame));
        for key in [
            "host_runtime",
            "service_runtime",
            "trial_profile",
            "view_role",
            "view_chat_id",
            "view_handoff",
        ] {
            for value in [native[key].clone(), Value::Null] {
                let mut claimed = frame.clone();
                claimed[key] = value;
                assert!(!greeting.accepts(&claimed), "{key}");
            }
        }
    }
}
