use super::*;

#[test]
fn key_chords_are_single_and_explicit() {
    for bad in [
        "",
        "Ctrl+",
        "+Tab",
        "\t",
        "Shift+shift+q",
        "paste a sentence",
        "Meta+Bogus+Enter",
        "text\n",
        "++",
    ] {
        assert!(key(bad).is_none());
    }
    assert_eq!(
        key("Shift+Enter").unwrap(),
        json!({"key":"Enter", "code":"Enter", "shiftKey":true})
    );
    assert_eq!(key("Ctrl+ArrowLeft").unwrap()["ctrlKey"], true);
    assert_eq!(key("ControlOrMeta+A").unwrap()["metaKey"], true);
    assert_eq!(key("Meta++").unwrap()["key"], "+");
    assert_eq!(key("Tab").unwrap()["code"], "Tab");
    assert_eq!(key("control+shift+k").unwrap()["key"], "K");
    assert_eq!(key("Space").unwrap()["key"], " ");
}

#[test]
fn observation_rejects_foreign_ids_duplicates_and_undeclared_fields() {
    let state = json!({"document_epoch":42,"url":"about:blank"});
    let valid = json!({"ref":"b42-1","name":"Form","role":"textbox","input_type":"text","actions":["fill","keys"],"disabled":false});
    let read = |elements: Value| {
        observation(
            json!({"url":"about:blank","title":"Local","text":"こんにちは","elements":elements}),
            &json!({"max_chars":2}),
            state.clone(),
        )
    };
    let ok = read(json!([valid])).unwrap();
    assert_eq!(ok["elements"][0], valid);
    assert_eq!(ok["text"], "こん");
    assert!(read(json!([valid, valid])).is_none());
    for (name, value) in [
        ("ref", json!("b41-1")),
        ("ref", json!("b42-01")),
        ("ref", json!("b42-0")),
        ("ref", json!("b42-+2")),
        ("actions", json!(["evaluate"])),
        ("disabled", json!(true)),
        ("value", json!("sensitive")),
        ("checked", json!("true")),
        ("selected", json!(1)),
        ("checked", Value::Null),
        ("name", json!("x".repeat(501))),
    ] {
        let mut element = valid.clone();
        element[name] = value;
        assert!(read(json!([element])).is_none());
    }
}

#[test]
fn checked_and_selected_are_optional_booleans_with_an_exact_observation_limit() {
    let items: Vec<_> = (1..=1001)
        .map(|i| {
            json!({"ref": format!("b7-{i}"), "name":"Choice",
        "role":"tab","input_type":"","actions":["click"],"disabled":false,"selected":i==307,
        "checked":false})
        })
        .collect();
    let read = |count: usize, command: Value| {
        observation(
            json!({"url":"about:blank","title":"","text":"","elements":&items[..count]}),
            &command,
            json!({"document_epoch":7,"url":"about:blank"}),
        )
    };
    let got = read(1000, json!({})).unwrap();
    assert_eq!(got["elements"][306], items[306]);
    assert!(read(1001, json!({})).is_none());
    assert!(read(1001, json!({"max_elements":1500})).is_none());
    assert!(read(3, json!({"max_elements":2})).is_none());
    assert!(read(2, json!({"max_elements":2})).is_some());
}

#[test]
fn only_explicit_pre_input_rejections_are_certain() {
    let state = json!({"tab_id":"tab-a","owner_chat_id":"a","document_epoch":2,"loading":false});
    for action in ["click", "fill", "keys"] {
        let cmd = json!({"action":action,"text":"private-text"});
        let done = Operation::fixture(2, json!("applied"));
        assert_eq!(
            finish(&done, &cmd, state.clone()).unwrap(),
            json!({"ok":true,"state":state})
        );
        let changed = Operation::fixture(1, json!("applied"));
        for result in [
            changed,
            Operation::fixture(2, json!("private-text")),
            Operation::fixture(2, json!({"error":"private-text"})),
        ] {
            let receipt = finish(&result, &cmd, state.clone()).unwrap();
            assert_eq!(receipt["ok"], false);
            assert_eq!(receipt["phase"], "browser");
            assert!(!receipt.to_string().contains("private-text"));
        }
        for reason in ["stale", "unavailable"] {
            let result = Operation::fixture(2, json!(reason));
            let receipt = finish(&result, &cmd, state.clone()).unwrap();
            assert_eq!(receipt["ok"], false);
            assert_eq!(receipt["phase"], "element");
        }
    }
}

#[test]
fn wait_results_are_bounded_and_do_not_disclose_selectors() {
    let tab = Tab::default();
    tab.document.set(24);
    let state = json!({"tab_id":tab.meta.id,"document_epoch":24,"loading":false});
    let cmd = json!({"action":"wait","condition":"element","tab_id":tab.meta.id,"document_epoch":24,"run_id":"run",
        "selector":"#private","state":"visible","timeout_ms":20000});
    for (key, value) in [
        ("condition", json!("any")),
        ("selector", json!("  ")),
        ("selector", json!("\0")),
        ("selector", json!("x".repeat(4097))),
        ("state", json!("ready")),
        ("timeout_ms", json!(false)),
        ("timeout_ms", json!(-1)),
        ("timeout_ms", json!(20001)),
    ] {
        let mut bad = cmd.clone();
        bad[key] = value;
        let refusal = validate(&tab, &bad).unwrap_err();
        assert_eq!(refusal["phase"], "wait");
        assert!(!refusal.to_string().contains("private"));
    }
    for condition in ["visible", "hidden", "detached", "attached"] {
        let mut current = cmd.clone();
        current["state"] = condition.into();
        validate(&tab, &current).unwrap();
        let report = finish(
            &Operation::fixture(24, json!("matched")),
            &current,
            state.clone(),
        )
        .unwrap();
        assert_eq!(
            report,
            json!({"ok":true,"state":state,"value":{"state":condition,"condition":"element"}})
        );
    }
    for (raw, code) in [
        ("timeout", "WAIT_TIMEOUT"),
        ("invalid", "INVALID_WAIT_SELECTOR"),
        ("stale", "STALE_ELEMENT_REFERENCE"),
    ] {
        let receipt = finish(&Operation::fixture(24, json!(raw)), &cmd, state.clone()).unwrap();
        assert_eq!(receipt["code"], code);
        assert!(!receipt.to_string().contains("private"));
    }
    assert_eq!(
        finish(&Operation::fixture(23, json!("matched")), &cmd, state).unwrap()["ok"],
        false
    );
}

#[test]
fn selection_validates_values_before_dispatch_and_needs_an_exact_receipt() {
    let tab = Tab::default();
    tab.document.set(19);
    let cmd = json!({"action":"select","document_epoch":19,"run_id":"r","tab_id":tab.meta.id,"target":"b19-7","values":["red","青"]});
    validate(&tab, &cmd).unwrap();
    for values in [
        json!([]),
        json!("private"),
        json!(["private", "private"]),
        json!(["red", 2]),
        json!(["a\0b"]),
        json!(["x".repeat(4097)]),
        json!(vec!["a"; 129]),
    ] {
        let mut invalid = cmd.clone();
        invalid["values"] = values;
        let receipt = validate(&tab, &invalid).unwrap_err();
        assert_eq!(receipt["code"], "INVALID_SELECT_OPTION");
        assert_eq!(receipt["phase"], "select");
        assert!(!receipt.to_string().contains("private"));
    }
    let state = json!({"document_epoch":19,"tab_id":tab.meta.id,"loading":false});
    let completed = |raw| finish(&Operation::fixture(19, raw), &cmd, state.clone()).unwrap();
    assert_eq!(
        completed(json!(["red", "blue"])),
        json!({"ok":true,"state":state,"value":["red","blue"]})
    );
    assert_eq!(completed(json!("invalid"))["phase"], "select");
    for data in [
        json!("applied"),
        json!(["red"]),
        json!(["red", 42]),
        json!("unconfirmed"),
    ] {
        let receipt = completed(data);
        assert_eq!(receipt["ok"], false);
        assert_eq!(receipt["phase"], "browser");
    }
    assert_eq!(
        finish(&Operation::fixture(20, json!(["red", "blue"])), &cmd, state).unwrap()["ok"],
        false
    );
}

#[test]
fn navigation_receipts_require_a_verified_transition_after_input_on_the_original_tab() {
    let url = "https://example.invalid/next";
    let state =
        json!({"loading":false,"owner_chat_id":"one","tab_id":"t","document_epoch":43,"url":url});
    for action in ["click", "keys"] {
        let command = json!({"action":action,"owner_chat_id":"one","tab_id":"t","document_epoch":41,"target":"b41-2",
          "keys":"private-value","run_id":"run","ticket_id":"ticket","operation_id":"op"});
        let op = Operation::fixture(41, json!({"dispatched":action,"destination":url}));
        let result = finish(&op, &command, state.clone()).unwrap();
        assert_eq!(
            result,
            json!({"ok":true,"state":state,"navigated":true,"input_sent":true,
          "input_receipt":{"action":action,"owner_chat_id":"one","tab_id":"t","document_epoch":41,"target":"b41-2"}})
        );
        let mut pending = state.clone();
        pending["document_epoch"] = 41.into();
        assert!(finish(&op, &command, pending).is_none());
        let mut loading = state.clone();
        loading["loading"] = true.into();
        assert!(finish(&op, &command, loading).is_none());
        for (name, other) in [
            ("url", json!("https://example.invalid/redirect")),
            ("owner_chat_id", json!("two")),
            ("tab_id", json!("t2")),
            ("document_epoch", json!(0)),
        ] {
            let mut wrong = state.clone();
            wrong[name] = other;
            let reply = finish(&op, &command, wrong).unwrap();
            assert_eq!(reply["code"], "INPUT_UNCONFIRMED");
            assert!(reply.get("input_sent").is_none());
        }
        for (name, other) in [
            ("action", json!("fill")),
            ("target", json!("b43-2")),
            ("document_epoch", json!(43)),
        ] {
            let mut wrong = command.clone();
            wrong[name] = other;
            assert_eq!(finish(&op, &wrong, state.clone()).unwrap()["ok"], false);
        }
        let bare = Operation::fixture(41, json!("applied"));
        assert_eq!(finish(&bare, &command, state.clone()).unwrap()["ok"], false);
        op.previous_document.set(42);
        assert_eq!(finish(&op, &command, state.clone()).unwrap()["ok"], false);
    }
}
