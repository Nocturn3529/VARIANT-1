use super::*;

const MANAGED: &str = "sk-TEST-managed_credential_123456";

fn known() -> [(String, String); 1] {
    [("provider.test".into(), MANAGED.into())]
}

fn blocked(mut payload: Value) {
    assert_eq!(
        protect(&mut payload, &known()),
        Err(ResponseError::SecretEgress)
    );
}

#[test]
fn known_values_are_replaced_in_the_cloud_copy() {
    let mut payload = json!({"messages":[{"content":format!("accidental {MANAGED}")}]});
    protect(&mut payload, &known()).unwrap();
    assert_eq!(
        payload["messages"][0]["content"],
        "accidental {{VARIANT1_SECRET:provider.test}}"
    );
    assert!(!payload.to_string().contains(MANAGED));
}

#[test]
fn replacement_prefers_longest_and_first_label_and_handles_escaped_json() {
    let known = [
        ("short".into(), "FixtureValue".into()),
        ("provider/!untrusted".into(), "FixtureValueExtended".into()),
        ("other".into(), "FixtureValueExtended".into()),
    ];
    let mut payload = json!({
        "authorization":"Bearer FixtureValueExtended",
        "nested":r#"{"password":"Fixture\u0056alueExtended","text":"FixtureValue and FixtureValueExtended"}"#,
    });
    protect(&mut payload, &known).unwrap();
    let nested = super::super::parse_json(payload["nested"].as_str().unwrap()).unwrap();
    let marker = "{{VARIANT1_SECRET:provider__untrusted}}";
    assert_eq!(nested["password"], marker);
    assert_eq!(payload["authorization"], format!("Bearer {marker}"));
    assert_eq!(
        nested["text"],
        format!("{{{{VARIANT1_SECRET:short}}}} and {marker}")
    );
    assert!(!payload.to_string().contains("FixtureValue"));
}

#[test]
fn high_confidence_matches_are_blocked_without_disclosing_any_value() {
    for private in [
        "-----BEGIN RSA PRIVATE KEY-----\nnot a key\n-----END RSA PRIVATE KEY-----",
        "authorization: Bearer syntheticopaque12345",
        "Proxy-Authorization = Basic syntheticopaque12345",
        "sk-AAAAAAAAAAAAAAAA",
        "xai-AAAAAAAAAAAAAAAA",
        "ghp_AAAAAAAAAAAAAAAAAAAA",
        "github_pat_AAAAAAAAAAAAAAAAAAAA",
        "glpat-AAAAAAAAAAAAAAAA",
        "hf_AAAAAAAAAAAAAAAAAAAA",
        "AIzaAAAAAAAAAAAAAAAAAAAAAAAA",
        "AKIAAAAAAAAAAAAAAAAA",
        "eyJAAAAAAAA.BBBBBBBB.CCCCCCCC",
        "ACCESS-TOKEN: SyntheticCredential12345",
        "https://fixture.invalid/files?part=1&X-Amz-Signature=fixture12345678",
        "https://fixture.invalid/files?sig=fixture12345678",
        "password = SyntheticCredential98765",
    ] {
        let mut body = json!({"messages":[{"role":"user", "content":private}]});
        let err = protect(&mut body, &[]).expect_err(private);
        assert_eq!(err, ResponseError::SecretEgress);
        assert!(!format!("{err:?} {err}").contains(private));
    }
}

#[test]
fn named_fields_include_keys_and_nested_encoded_data() {
    for payload in [
        json!({"password":"SyntheticCredential98765"}),
        json!({"refresh_token": ["SyntheticCredential98765"]}),
        json!({"clientSecret":"SyntheticCredential98765"}),
        json!({"passwd":123456789}),
        json!({"arguments":r#"{"api\u005fkey":"a secret with spaces"}"#}),
        json!({"messages":[{"text":r#"{"nested":["{\"client_secret\":\"SyntheticCredential98765\"}"]}"#}]}),
        json!({"messages":[{"text":r#"{"password":"SyntheticCredential98765","password":""}"#}]}),
        json!({"tool":{"sk-AAAAAAAAAAAAAAAA":"text"}}),
        json!({"tool":{(MANAGED):"text"}}),
        json!({"tool":json!({(MANAGED):"text"}).to_string()}),
        json!({"text":"{{VARIANT1_SECRET:sk-AAAAAAAAAAAAAAAA}}"}),
        json!({"text":"{{VARIANT1_SECRET:password=FilteredFixtureValue}}"}),
        json!({"password":"{{VARIANT1_SECRET:arbitrary}}"}),
        json!({"access_token":"<secret-and-an-arbitrary-value>"}),
        json!({"tools":[{"description":"password=FilteredFixtureValue"}]}),
        json!({"image_url":{"url":"https://fixture.invalid/files?token=fixture12345678"}}),
        json!(["ok"]),
    ] {
        blocked(payload);
    }
}

#[test]
fn ordinary_schema_and_uneventful_requests_are_unchanged() {
    let mut payload = json!({
        "tools":[{"parameters":{"properties":{"api_key":{"type":"string"}}}}],
        "messages":[{"role":"user","content":"Discuss password storage and API keys."}],
        "meta":{"api_key":"<api-key>","access_token":"your-token"},
        "data":r#"{"escaped":"a\"b:c","example":"{a:b}"}"#,
    });
    let before = payload.clone();
    protect(&mut payload, &[]).unwrap();
    assert_eq!(payload, before);
}

fn pair(responses: bool, code: &str, output: &str) -> Value {
    let arguments = json!({"code":code}).to_string();
    if responses {
        json!({"input":[
            {"type":"function_call","name":"ipython","call_id":"a","arguments":arguments},
            {"type":"function_call_output","call_id":"a","output":output}
        ]})
    } else {
        json!({"messages":[
            {"role":"assistant","tool_calls":[{"id":"a","type":"function",
                "function":{"name":"ipython","arguments":arguments}}]},
            {"role":"tool","tool_call_id":"a","content":output}
        ]})
    }
}

#[test]
fn only_the_affected_fields_of_completed_history_are_withheld() {
    for responses in [true, false] {
        let (args, result) = if responses {
            ("/input/0/arguments", "/input/1/output")
        } else {
            (
                "/messages/0/tool_calls/0/function/arguments",
                "/messages/1/content",
            )
        };
        let mut payload = pair(
            responses,
            r#"password = "SyntheticCredential98765""#,
            "failure",
        );
        protect(&mut payload, &[]).unwrap();
        let arguments = payload.pointer(args).unwrap().as_str().unwrap();
        let body: Value = serde_json::from_str(arguments).unwrap();
        assert_eq!(body["code"], format!("# {WITHHELD}"));
        assert_eq!(payload.pointer(result).unwrap(), "failure");
        assert!(!payload.to_string().contains("SyntheticCredential98765"));

        let mut payload = pair(
            responses,
            "print(1)",
            "Authorization: Bearer syntheticopaque12345",
        );
        let original = payload.pointer(args).unwrap().clone();
        protect(&mut payload, &[]).unwrap();
        assert_eq!(payload.pointer(args).unwrap(), &original);
        assert_eq!(payload.pointer(result).unwrap(), WITHHELD);
    }
}

#[test]
fn expressions_and_exact_managed_replacements_preserve_usable_history() {
    for responses in [true, false] {
        let mut payload = pair(
            responses,
            "password=local_config.get('server_password')\nclient.connect(password)",
            "connected locally",
        );
        let before = payload.clone();
        protect(&mut payload, &known()).unwrap();
        assert_eq!(payload, before);
        let mut payload = pair(responses, &format!("password = '{MANAGED}'"), MANAGED);
        protect(&mut payload, &known()).unwrap();
        let projected = payload.to_string();
        assert!(!projected.contains(MANAGED));
        assert_eq!(
            projected.matches("VARIANT1_SECRET:provider.test").count(),
            2
        );
        assert!(!projected.contains(WITHHELD));
        let mut payload = pair(responses, "password=123456789", "ok");
        protect(&mut payload, &[]).unwrap();
        assert!(payload.to_string().contains(WITHHELD));
    }
}

#[test]
fn incomplete_unrelated_and_ambiguous_calls_do_not_grant_history_masks() {
    for responses in [true, false] {
        let key = if responses { "input" } else { "messages" };
        let payload = pair(responses, "password='SyntheticCredential98765'", "ok");
        let mut unanswered = payload.clone();
        unanswered[key].as_array_mut().unwrap().pop();
        blocked(unanswered);
        let mut reversed = payload.clone();
        reversed[key].as_array_mut().unwrap().reverse();
        blocked(reversed);
        let mut duplicate = payload.clone();
        duplicate[key]
            .as_array_mut()
            .unwrap()
            .push(payload[key][0].clone());
        blocked(duplicate);
        let mut unresolved = payload.clone();
        unresolved[key][1]["status"] = json!("in_progress");
        blocked(unresolved);
        let mut other = payload.clone();
        let mut mismatched = payload.clone();
        if responses {
            other[key][0]["name"] = json!("other");
            mismatched[key][1]["call_id"] = json!("b");
        } else {
            other[key][0]["tool_calls"][0]["function"]["name"] = json!("other");
            mismatched[key][1]["tool_call_id"] = json!("b");
            let mut user = payload.clone();
            user[key][0]["role"] = json!("user");
            blocked(user);
        }
        blocked(other);
        blocked(mismatched);
    }
}

#[test]
fn nested_or_lookalike_paths_never_inherit_outer_history_masks() {
    let mut payload = pair(true, "print(1)", "ok");
    let untrusted = "password='SyntheticCredential98765'";
    payload["other"] = json!(pair(true, untrusted, "ok").to_string());
    blocked(payload);
    let mut payload = pair(true, "print(1)", "ok");
    payload["input/0/arguments"] = json!(untrusted);
    blocked(payload);
    let mut payload = pair(false, "print(1)", "ok");
    payload["messages"][0]["content"] = json!(untrusted);
    blocked(payload);
    let mut payload = pair(true, "print(1)", "ok");
    payload["input"][1]["output"] = json!([{"text":untrusted}]);
    blocked(payload);
    blocked(json!({"input":{"0":{"type":"function_call","arguments":untrusted}}}));
}

#[test]
fn no_unverified_ciphertext_path_is_automatically_trusted() {
    for kind in ["reasoning", "message"] {
        blocked(json!({"input":[{"type":kind, "encrypted_content":"sk-AAAAAAAAAAAAAAAA"}]}));
        let mut payload = json!({"input":[{"type":kind,"encrypted_content":MANAGED}]});
        protect(&mut payload, &known()).unwrap();
        assert_eq!(
            payload["input"][0]["encrypted_content"],
            "{{VARIANT1_SECRET:provider.test}}"
        );
    }
    blocked(json!({"input":{"0":{"type":"reasoning","encrypted_content":"sk-AAAAAAAAAAAAAAAA"}}}));
}

#[test]
fn malformed_or_inconsistent_history_metadata_cannot_hide_credentials() {
    let code = r#"password = "SyntheticCredential98765""#;
    let mut malformed = pair(false, code, "ok");
    malformed["messages"][0]["tool_calls"][0]["id"] = json!("bad id");
    malformed["messages"][1]["tool_call_id"] = json!("bad id");
    blocked(malformed);
    let mut pending = pair(false, code, "ok");
    pending["messages"][0]["tool_calls"][0]["status"] = json!("in_progress");
    blocked(pending);
    let mut wrong_tool = pair(false, code, "ok");
    wrong_tool["messages"][1]["name"] = json!("different");
    blocked(wrong_tool);
    let mut user = pair(true, code, "ok");
    user["input"][0]["role"] = json!("user");
    blocked(user);
}

#[test]
fn defensive_limits_reject_excessive_growth_and_depth() {
    let mut nested = json!("ok");
    for _ in 0..65 {
        nested = Value::Array(vec![nested]);
    }
    blocked(json!({"nested":nested}));
    let mut payload = json!({"text":"abcd".repeat(100_000)});
    let rows = [("A".repeat(80), "abcd".into())];
    assert_eq!(
        protect(&mut payload, &rows),
        Err(ResponseError::SecretEgress)
    );
}

#[test]
fn structured_tool_masks_are_limited_to_completed_history_and_preserve_signatures() {
    let secret = "password='SyntheticCredential98765'";
    let large = format!("{} {secret}", "x".repeat(600_000));
    for (mut body, key, args, result, id) in [
        (
            json!({"messages":[
                {"role":"assistant","content":[{"type":"tool_use","id":"a","name":"ipython","input":{"code":secret}}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":large,"is_error":true}]}]}),
            "messages",
            "/messages/0/content/0/input/code",
            "/messages/1/content/0/content",
            "/messages/1/content/0/tool_use_id",
        ),
        (
            json!({"contents":[
                {"role":"model","parts":[{"functionCall":{"id":"a","name":"ipython","args":{"code":secret}},"thoughtSignature":"opaque"}]},
                {"role":"user","parts":[{"functionResponse":{"id":"a","name":"ipython","response":{"result":large}}}]}]}),
            "contents",
            "/contents/0/parts/0/functionCall/args/code",
            "/contents/1/parts/0/functionResponse/response/result",
            "/contents/1/parts/0/functionResponse/id",
        ),
    ] {
        let before = body.clone();
        protect(&mut body, &known()).unwrap();
        assert_eq!(body.pointer(args).unwrap(), &json!(format!("# {WITHHELD}")));
        assert_eq!(body.pointer(result).unwrap(), WITHHELD);
        assert_eq!(body.pointer(id).unwrap(), "a");
        assert_eq!(
            body.pointer("/contents/0/parts/0/thoughtSignature"),
            before.pointer("/contents/0/parts/0/thoughtSignature")
        );
        assert_eq!(
            body.pointer("/messages/1/content/0/is_error"),
            before.pointer("/messages/1/content/0/is_error")
        );
        assert!(!body.to_string().contains("SyntheticCredential"));
        let mut wrong = before.clone();
        *wrong.pointer_mut(id).unwrap() = json!("other");
        blocked(wrong);
        let mut reversed = before.clone();
        reversed[key].as_array_mut().unwrap().reverse();
        blocked(reversed);
        let mut extra = before.clone();
        extra[key]
            .as_array_mut()
            .unwrap()
            .push(before[key][1].clone());
        blocked(extra);
        let mut incomplete = before.clone();
        incomplete[key][1]["status"] = json!("pending");
        blocked(incomplete);
        let mut ordinary = before.clone();
        *ordinary.pointer_mut(args).unwrap() =
            json!("password=local_config.get('server_password')");
        *ordinary.pointer_mut(result).unwrap() = json!("ok");
        let copy = ordinary.clone();
        protect(&mut ordinary, &[]).unwrap();
        assert_eq!(ordinary, copy);
    }
}

#[test]
fn different_wire_formats_cannot_authorize_each_others_masks() {
    let secret = "password='SyntheticCredential98765'";
    blocked(json!({"messages":[
        {"role":"assistant","content":[{"type":"tool_use","id":"a","name":"ipython","input":{"code":secret}}]},
        {"role":"tool","tool_call_id":"a","content":"ok"}
    ]}));
    blocked(json!({"messages":[
        {"role":"assistant","tool_calls":[{"type":"function","id":"a","function":{"name":"ipython","arguments":"{}"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":secret}]}
    ]}));
}
