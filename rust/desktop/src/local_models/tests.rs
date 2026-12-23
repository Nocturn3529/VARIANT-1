use super::*;

fn file(which: &str) -> String {
    std::env::temp_dir()
        .join(format!("{which}.gguf"))
        .to_string_lossy()
        .into_owned()
}

fn status(running: bool) -> Value {
    let mut result = json!({"guarded_controls":true,"supported_actions":["activate","eject"],
        "installed":[{"id":format!("local_{}","a".repeat(24)),"file_identity":"b".repeat(64),
            "active":false,"path":file("model"),"name":"Test","mmproj":"","size_bytes":800}],
        "runtime":{"switching":false,"active":false,"ready":running,"managed":true,"model":"","pid":null}});
    if running {
        result["runtime"]["pid"] = 42.into();
        result["runtime"]["model"] = file("other").into();
        result["runtime"]["instance_id"] = "c".repeat(64).into();
    }
    result
}

fn loaded(result: Value, now: Instant) -> Library {
    let mut library = Library::default();
    let read = library.refresh(now).unwrap();
    assert_eq!(read["type"], "local-models:get");
    assert!(
        library
            .receive(
                &json!({"type":"local-models:result","operation":"get",
        "request_id":read["request_id"],"ok":true,"result":result}),
                now
            )
            .is_none()
    );
    library
}

#[test]
fn confirmation_has_reviewed_file_and_engine_identity_and_no_paths_to_launch() {
    let now = Instant::now();
    for running in [true, false] {
        let data = status(running);
        let mut lib = loaded(data.clone(), now);
        assert!(lib.confirm(now).is_none());
        lib.choose(Action::Load(0), now);
        assert!(lib.refresh(now).is_none());
        lib.cancel();
        assert!(lib.confirm(now).is_none());
        lib.choose(Action::Load(0), now);
        let cmd = lib.confirm(now).unwrap();
        assert_eq!(
            cmd,
            json!({"type":"local-models:activate","request_id":cmd["request_id"],
            "model_id":data["installed"][0]["id"],"expected_file_identity":"b".repeat(64),
            "expected_current_model":data["runtime"]["model"],"expected_instance":if running {"c".repeat(64)}else{String::new()}})
        );
        assert!(lib.confirm(now).is_none());
        let mut response = json!({"type":"local-models:result","request_id":"prior","operation":"activate","ok":true,
            "result":{"id":cmd["model_id"],"status":"switched"}});
        assert!(lib.receive(&response, now).is_none());
        assert!(lib.busy());
        response["request_id"] = cmd["request_id"].clone();
        let read = lib.receive(&response, now).unwrap();
        assert_eq!(read["type"], "local-models:get");
        assert_ne!(read["request_id"], cmd["request_id"]);
        assert!(lib.receive(&response, now).is_none());
    }
}

#[test]
fn old_external_unverified_or_switching_runtimes_never_dispatch() {
    let now = Instant::now();
    for (key, value) in [
        ("managed", json!(false)),
        ("switching", json!(true)),
        ("pid", Value::Null),
        ("instance_id", json!("short")),
        ("instance_id", Value::Null),
        ("model", json!("relative.gguf")),
    ] {
        let mut data = status(true);
        data["runtime"][key] = value;
        let mut lib = loaded(data, now);
        for action in [Action::Load(0), Action::Eject] {
            lib.choose(action, now);
            assert!(lib.confirm(now).is_none());
        }
    }
    let mut old = status(true);
    old["guarded_controls"] = Value::Null;
    let lib = loaded(old, now);
    let data = lib.data.unwrap();
    assert!(data.read_only && data.models.len() == 1);
    assert!(!data.allowed(Action::Load(0)) && !data.allowed(Action::Eject));
    let mut invalid = status(false);
    invalid["installed"][0]["file_identity"] = Value::Null;
    assert!(!loaded(invalid, now).data.unwrap().allowed(Action::Load(0)));
    let mut stale = status(false);
    stale["runtime"]["instance_id"] = "a".repeat(64).into();
    assert!(loaded(stale, now).data.unwrap().read_only);
}

#[test]
fn malformed_model_rows_never_enable_changes() {
    for (k, v) in [
        ("path", json!("../x")),
        ("path", json!(std::env::temp_dir().join("../x"))),
        ("name", json!("X\u{202e}.gguf")),
        ("active", json!(true)),
        ("mmproj", json!("project.gguf")),
        ("id", json!("id")),
    ] {
        let mut data = status(false);
        data["installed"][0][k] = v;
        assert!(Inventory::parse(&data).unwrap().read_only);
    }
    let mut duplicate = status(false);
    let entry = duplicate["installed"][0].clone();
    duplicate["installed"].as_array_mut().unwrap().push(entry);
    assert!(Inventory::parse(&duplicate).unwrap().read_only);
}

#[test]
fn timeout_error_or_disconnection_never_replays_an_effect() {
    let now = Instant::now();
    let mut lib = loaded(status(true), now);
    lib.choose(Action::Eject, now);
    assert!(lib.confirm(now + Duration::from_secs(121)).is_none());
    assert!(lib.data.is_none());
    for lost in [true, false] {
        let mut lib = loaded(status(true), now);
        lib.choose(Action::Eject, now);
        let eject = lib.confirm(now).unwrap();
        assert_eq!(
            eject,
            json!({"type":"local-models:eject","request_id":eject["request_id"],"expected_instance":"c".repeat(64)})
        );
        if lost {
            assert!(lib.failed(&eject));
        } else {
            lib.tick(now + Duration::from_secs(121));
        }
        assert!(lib.confirm(now).is_none());
        assert!(lib.notice.is_some());
        assert!(lib.data.is_none());
        assert_eq!(lib.refresh(now).unwrap()["type"], "local-models:get");
    }
}
