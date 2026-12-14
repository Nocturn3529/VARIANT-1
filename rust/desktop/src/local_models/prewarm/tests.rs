use super::*;

fn library() -> Library {
    let data = super::super::Inventory::parse(
        &json!({"runtime":{"managed":true,"ready":false,"switching":false,"model":"","pid":null},"installed":[]}),
    );
    assert!(data.is_some());
    Library {
        data,
        startup_supported: true,
        ..Default::default()
    }
}

fn read(now: Instant, enabled: bool) -> (Box<State>, Value) {
    let mut library = library();
    let cmd = library.review_startup(now).unwrap();
    assert_eq!(
        cmd,
        json!({"type":"local:prewarm:review","request_id":cmd["request_id"]})
    );
    assert!(library.review_startup(now).is_none() && library.refresh(now).is_none());
    let file = |s: &str| {
        if enabled {
            String::new()
        } else {
            std::env::temp_dir().join(s).to_string_lossy().into_owned()
        }
    };
    let reply = json!({"type":"local:prewarm:result","request_id":cmd["request_id"],"operation":"review","ok":true,
      "result":{"schema":SCHEMA,"enabled":enabled,"next_launch_only":true,"action":if enabled{"disable"}else{"enable"},
      "binary":file("engine"),"projector":file("vision.gguf"),"model":file("model 本.gguf"),"remaining_ms":120000,"review_id":"d".repeat(32)}});
    (library.startup.take().unwrap(), reply)
}

#[test]
fn manual_changes_and_back_use_the_exact_review_once() {
    let now = Instant::now();
    for enabled in [true, false] {
        for approved in [true, false] {
            let (mut state, msg) = read(now, enabled);
            let mut peer = msg.clone();
            peer["request_id"] = json!("someone-else");
            state.receive(&peer, now);
            assert!(state.decide(true, now).is_none());
            state.receive(&msg, now);
            let cmd = state.decide(approved, now).unwrap();
            assert_ne!(cmd["request_id"], msg["request_id"]);
            assert_eq!(
                cmd,
                json!({"type":"local:prewarm:confirm","request_id":cmd["request_id"],
                "enabled":!enabled,"approved":approved,"review_id":"d".repeat(32)})
            );
            assert!(state.decide(approved, now).is_none());
            state.receive(&json!({"type":"local:prewarm:result","request_id":cmd["request_id"],"operation":"confirm","ok":true,
            "result":{"schema":SCHEMA,"enabled":enabled^approved,"changed":approved,"next_launch_only":true,"review_id":cmd["review_id"]}}),now);
            let State::Complete(note) = state.as_ref() else {
                panic!()
            };
            assert!(note.contains(if !approved {
                "cancelled"
            } else if enabled {
                "is off"
            } else {
                "is on"
            }));
            assert!(state.decide(true, now).is_none());
        }
    }
}

#[test]
fn unsupported_busy_and_unconfigured_models_cannot_be_enabled() {
    let now = Instant::now();
    let mut l = library();
    l.startup_supported = false;
    assert!(l.review_startup(now).is_none());
    l.startup_supported = true;
    l.data.as_mut().unwrap().switching = true;
    assert!(l.review_startup(now).is_none());
    let (mut state, mut msg) = read(now, false);
    msg["result"]["action"] = "unavailable".into();
    for field in ["model", "projector", "binary", "review_id"] {
        msg["result"][field] = "".into();
    }
    msg["result"]["remaining_ms"] = 0.into();
    state.receive(&msg, now);
    assert!(matches!(state.as_ref(), State::Notice(UNAVAILABLE)));
    assert!(state.decide(true, now).is_none());
}

#[test]
fn invalid_review_and_path_data_never_enable_controls() {
    let now = Instant::now();
    for (field, bad) in [
        ("review_id", json!("d".repeat(31))),
        ("review_id", json!("D".repeat(32))),
        ("schema", json!("old")),
        ("enabled", json!(true)),
        ("remaining_ms", json!(0)),
        ("remaining_ms", json!(120001)),
        ("next_launch_only", json!(false)),
        ("model", json!("")),
        ("binary", json!("relative")),
        ("projector", json!("/bad\ntext")),
        ("binary", json!("/bad\u{202e}path")),
        ("model", json!(format!("/{}", "a".repeat(4096)))),
    ] {
        let (mut state, mut msg) = read(now, false);
        msg["result"][field] = bad;
        state.receive(&msg, now);
        assert!(!matches!(state.as_ref(), State::Review(_)), "{field}");
        assert!(state.decide(true, now).is_none());
    }
}

#[test]
fn changes_and_expiry_retire_both_open_and_pending_reviews() {
    let now = Instant::now();
    for after in [false, true] {
        let (mut state, msg) = read(now, false);
        if after {
            state.receive(&msg, now);
        }
        state.changed();
        state.receive(&msg, now);
        assert!(state.decide(true, now).is_none());
    }
    let (mut state, mut msg) = read(now, false);
    msg["result"]["remaining_ms"] = 800.into();
    state.receive(&msg, now + Duration::from_millis(650));
    assert!(
        state
            .decide(true, now + Duration::from_millis(800))
            .is_none()
    );
    assert!(matches!(state.as_ref(), State::Notice(EXPIRED)));
    let (mut state, msg) = read(now, false);
    state.receive(&msg, now + Duration::from_secs(20));
    assert!(state.decide(false, now).is_none());
}

#[test]
fn no_replay_or_success_on_wrong_or_lost_save_receipts() {
    let now = Instant::now();
    for (k, v) in [
        ("enabled", json!(false)),
        ("review_id", json!("a".repeat(32))),
        ("changed", json!(false)),
        ("next_launch_only", json!(false)),
        ("schema", json!("wrong")),
        ("timeout", json!(false)),
    ] {
        let (mut state, msg) = read(now, false);
        state.receive(&msg, now);
        let cmd = state.decide(true, now).unwrap();
        let mut receipt = json!({"type":"local:prewarm:result","request_id":cmd["request_id"],"operation":"confirm","ok":true,
         "result":{"schema":SCHEMA,"enabled":true,"changed":true,"next_launch_only":true,"review_id":cmd["review_id"]}});
        if k == "timeout" {
            state.tick(now + Duration::from_secs(25))
        } else {
            receipt["result"][k] = v;
        }
        state.receive(&receipt, now);
        assert!(matches!(state.as_ref(), State::Notice(UNKNOWN)), "{k}");
        assert!(state.decide(true, now).is_none());
    }
}
