use super::*;
use std::fs;

pub(crate) fn fixture(script: &str) -> Command {
    let init = r#"
        IFS= read -r input || exit 1
        case "$input" in *'"id":1,"method":"initialize"'*) ;; *) exit 2 ;; esac
        printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","serverInfo":{"version":"@VERSION@"}}}'
        IFS= read -r note || exit 3
        case "$note" in *'"method":"notifications/initialized"'*) ;; *) exit 4 ;; esac
    "#.replace("@VERSION@", crate::DRIVER_VERSION);
    let mut command = Command::new("/bin/sh");
    command
        .env_clear()
        .current_dir("/")
        .args(["-c", &format!("{init}\n{script}")]);
    command
}

#[test]
fn request_framing_is_exact_and_bounded() {
    let args = json!({"text":"α🌱\\\n\"{}"});
    let bytes = Frame::encode(7, Some("fixture"), &args).unwrap();
    assert_eq!(bytes.iter().filter(|b| **b == b'\n').count(), 1);
    assert_eq!(
        frame::parse(&bytes).unwrap(),
        json!({"jsonrpc":"2.0","method":"tools/call","id":7,"params":{"name":"fixture","arguments":args}})
    );
    assert!(Frame::encode(
        8,
        Some("fixture"),
        &json!({"text":"x".repeat(frame::REQUEST)})
    )
    .is_err());
}

#[test]
fn ambiguous_objects_and_inner_text_are_rejected() {
    for s in [
        r#"{"id":1,"id":2}"#,
        r#"{"id":1,"i\u0064":2}"#,
        r#"{"method":"notice","method":"request"}"#,
        r#"{"content":[{"type":"text","type":"image"}]}"#,
        r#"{"id":{"$serde_json::private::Number":"1"}}"#,
        r#"{"error":false,"error":true}"#,
        r#"{"a":"unclosed\"#,
        r#"{"a":1}{"a":1}"#,
        r#"[{"id":1}]"#,
    ] {
        assert!(frame::parse(s.as_bytes()).is_err());
    }
    assert!(frame::parse(&[0xff, b'\n']).is_err());
    let deep = format!("{{\"x\":{}0{}}}", "[".repeat(64), "]".repeat(64));
    assert!(frame::parse(deep.as_bytes()).is_err());
    assert!(frame::payload(
        json!({"content":[{"type":"text","text":"{\"ok\":false,\"ok\":true}"}]})
    )
    .is_err());
    assert!(frame::parse(br#"{"rows":[{"id":1},{"id":2}],"quote":"\"key\":{{}"}"#).is_ok());
}

#[test]
fn structured_content_text_and_first_image_match_driver_payloads() {
    let value = frame::payload(json!({"structuredContent":{"id":3},"content":[
        {"type":"text","text":"{\"id\":4}"},
        {"type":"image","data":"aGk="},
        {"type":"image","data":"eA=="}
    ]}))
    .unwrap();
    assert_eq!(
        value,
        json!({"id":3,"_image_base64":"aGk=","_image_mime_type":"image/png"})
    );
    assert_eq!(frame::payload(json!({"content":[{"type":"text","text":"header"},{"type":"text","text":" {\"id\":2}"}]})).unwrap(),json!({"id":2}));
    assert_eq!(
        frame::payload(json!({"ok":true,"content":[]})).unwrap(),
        json!({"ok":true})
    );
    assert_eq!(
        frame::payload(
            json!({"isError":true,"structuredContent":{"effect":"none","detail":"private-value"}})
        )
        .unwrap(),
        json!({"ok":false,"effect":"refused"})
    );
    let e =
        frame::payload(json!({"isError":true,"content":[{"type":"text","text":"private-value"}]}))
            .unwrap_err();
    assert!(!format!("{e:#}").contains("private-value"));
    assert!(frame::payload(json!({"isError":"false"})).is_err());
    assert!(frame::payload(json!({"_image_base64":"bad_data"})).is_err());
}

#[test]
fn conflicting_delivery_proof_never_becomes_a_safe_refusal() {
    for result in [
        json!({"isError":true,"effect":"refused","input_sent":true}),
        json!({"input_sent":true,"structuredContent":{"effect":"none"}}),
        json!({"isError":true,"structuredContent":{"effect":"none","input_sent":true}}),
        json!({"structuredContent":{"effect":"none","input_sent":"true"}}),
    ] {
        assert!(frame::payload(result).is_err());
    }
    assert_eq!(
        frame::payload(
            json!({"isError":true,"structuredContent":{"effect":"refused","input_sent":false}})
        )
        .unwrap(),
        json!({"ok":false,"effect":"refused"})
    );
}

#[test]
fn screenshot_capacity_is_bounded_independently_of_metadata() {
    let prefix = br#"{"content":[{"type":"image","data":""#;
    let mut full = prefix.to_vec();
    full.resize(prefix.len() + 8 * 1024 * 1024, b'A');
    full.extend_from_slice(b"\"}]}\n");
    let mut count = 0;
    frames(&full[..], frame::REPLY as u64, |reply| {
        let parsed = frame::payload(reply).unwrap();
        assert_eq!(
            parsed["_image_base64"].as_str().unwrap().len(),
            8 * 1024 * 1024
        );
        count += 1;
        true
    });
    assert_eq!(count, 1);
    let mut too_big = Value::from("A".repeat(8 * 1024 * 1024 + 4));
    let mut body = json!({});
    body["image_base64"] = too_big.take();
    assert!(frame::payload(body).is_err());
}

#[test]
fn synthetic_pipe_rechecks_grants_then_delivers_exactly_one_command() {
    let mut command = fixture(
        r#"
        IFS= read -r check
        case "$check" in *'"name":"check_permissions","arguments":{"prompt":false}'*) ;; *) exit 5 ;; esac
        printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"structuredContent":{"accessibility":true,"screen_recording":true}}}'
        IFS= read -r action
        case "$action" in *'"id":3,"method":"tools/call"'*'"name":"fixture","arguments":{"n":2}'*) ;; *) exit 6 ;; esac
        printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/progress"}' '{"jsonrpc":"2.0","id":3,"result":{"structuredContent":{"synthetic":true}}}'
    "#,
    );
    let shared = Shared::default();
    let mut proxy =
        Proxy::actions(&mut command, crate::DRIVER_VERSION, &shared, &|| false).unwrap();
    assert!(proxy.permissions(&shared, &|| false).unwrap().complete());
    let mut queued = false;
    assert_eq!(
        proxy
            .call("fixture", &json!({"n":2}), &shared, &|| false, &mut queued)
            .unwrap(),
        json!({"synthetic":true})
    );
    assert!(queued);
}

#[test]
fn no_replay_after_wrong_id_duplicate_reply_or_unconfirmed_result() {
    for raw in [
        r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":2,"id":2,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"call","result":{}}"#,
        r#"{"jsonrpc":"2.0","id":2,"error":{"message":"private-value"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"result":{"isError":true}}"#,
    ] {
        let root = tempfile::tempdir().unwrap();
        let receipt = root.path().join("sent");
        let mut command = fixture(
            r#"
            while IFS= read -r action; do
                printf 'sent\n' >> "$RECEIPT"
                printf '%s\n' "$REPLY"
            done
        "#,
        );
        command.env("RECEIPT", &receipt).env("REPLY", raw);
        let shared = Shared::default();
        let mut proxy =
            Proxy::actions(&mut command, crate::DRIVER_VERSION, &shared, &|| false).unwrap();
        for attempt in 0..2 {
            let mut queued = false;
            let error = proxy
                .call("fixture", &json!({}), &shared, &|| false, &mut queued)
                .unwrap_err();
            assert_eq!(queued, attempt == 0);
            assert!(!format!("{error:#}").contains("private-value"));
        }
        assert_eq!(fs::read_to_string(receipt).unwrap(), "sent\n");
    }
}

#[test]
fn cancellation_bounds_writes_and_responses_and_reaps_the_mock() {
    for script in [
        "exec /bin/sleep 10",
        "IFS= read -r action; exec /bin/sleep 10",
    ] {
        let mut command = fixture(script);
        let shared = Shared::default();
        let mut proxy =
            Proxy::actions(&mut command, crate::DRIVER_VERSION, &shared, &|| false).unwrap();
        let args = json!({"text":"x".repeat(220*1024)});
        let start = Instant::now();
        assert!(proxy
            .call(
                "fixture",
                &args,
                &shared,
                &|| start.elapsed() > Duration::from_millis(100),
                &mut false
            )
            .is_err());
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(proxy.child.try_wait().unwrap().is_some());
    }
}
