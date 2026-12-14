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
        ("name", json!("x".repeat(501))),
    ] {
        let mut element = valid.clone();
        element[name] = value;
        assert!(read(json!([element])).is_none());
    }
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
