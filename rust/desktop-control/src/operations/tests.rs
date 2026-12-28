use super::*;

fn birth(pid: u32) -> std::io::Result<f64> {
    assert_eq!(pid, 50);
    Ok(100.125)
}

fn row() -> Value {
    json!({"pid":50,"window_id":7,"app_name":"Fixture","title":"Notes","focused":true,
        "bounds":{"x":-480,"y":120,"width":420,"height":242}})
}

fn state() -> Value {
    json!({"pid":50,"window_id":7,"snapshot_id":"s1","window_bounds":row()["bounds"],
        "elements":[{"element_token":"s1:4","label":"Confirm","role":"AXButton",
            "frame":{"x":-436,"y":195.5,"width":72,"height":30},
            "screenshot_frame":{"x":88,"y":151,"width":144,"height":60}}],
        "screenshot_frame_valid":true,"screenshot_width":840,"screenshot_height":484,
        "screenshot_scale":2,"coordinate_frame":"window","_image_base64":"iVBORw0KGgo=",
        "_image_mime_type":"image/png"})
}

fn request(action: &str) -> Value {
    let window = projection::windows(&json!([row()]), &birth)
        .unwrap()
        .remove(0);
    let mut req = json!({"schema":"variant1.desktop-operation.v1","action":action,
        "operation_id":"00112233445566778899aabbccddeeff",
        "binding":{"chat_id":"a","run_id":"r","generation":1},
        "details":{"window":null,"target":null,"view_id":null,"input":{},
            "include_text":false,"include_screenshot":false}});
    if action != "list_windows" {
        req["binding"]["window"] = window;
        req["details"]["window"] =
            json!({"window_id":"cua:50:7","app":"Fixture","title":"Notes","pid":50,"hwnd":7});
        req["details"]["include_text"] = true.into();
        req["details"]["include_screenshot"] = (action != "focus").into();
    }
    if !matches!(action, "observe" | "list_windows" | "focus") {
        req["details"]["view_id"] = "view".into();
        req["binding"]["width"] = 840.into();
        req["binding"]["height"] = 484.into();
        req["binding"]["snapshot_id"] = "s1".into();
        if matches!(action, "click" | "set_value") {
            req["binding"]["target"] = "s1:4".into();
            req["details"]["target"] = json!({"ref":"view:0","role":"AXButton","name":"Confirm"});
        }
    }
    req
}

fn snapshot() -> Option<Snapshot> {
    let mut last = None;
    let mut issued = false;
    let result = perform(
        &request("observe"),
        birth,
        &mut last,
        &mut issued,
        |name, args, _| match name {
            "list_windows" => Ok(json!([row()])),
            "get_window_state" => {
                assert_eq!(args["include_screenshot"], true);
                assert_eq!(args["include_accessibility_tree"], true);
                assert_eq!(args["window_id"], 7);
                Ok(state())
            }
            _ => panic!("unexpected call {name}"),
        },
    )
    .unwrap();
    assert!(!issued);
    assert_eq!(result["data_b64"], "iVBORw0KGgo=");
    assert!(result["view"].get("data_b64").is_none());
    assert!(!last.as_ref().unwrap().view.to_string().contains("iVBOR"));
    last
}

#[test]
fn private_lease_rejects_replays_missing_owners_and_invalid_actions() {
    let mut access = Access::default();
    let mut req = request("list_windows");
    let scope = access.reserve(&req).unwrap();
    assert_eq!(
        (scope.chat.as_str(), scope.run.as_str(), scope.generation),
        ("a", "r", 1)
    );
    req["binding"]["chat_id"] = "b".into();
    assert!(access.reserve(&req).is_err());
    for path in [
        "/action",
        "/schema",
        "/operation_id",
        "/binding/chat_id",
        "/binding/run_id",
        "/binding/generation",
        "/details/input",
        "/details/include_text",
        "/details/include_screenshot",
    ] {
        let mut bad = req.clone();
        *bad.pointer_mut(path).unwrap() = Value::Null;
        assert!(Access::default().reserve(&bad).is_err(), "{path}");
    }
    let root = tempfile::tempdir().unwrap();
    let controller = DesktopControl::new(root.path(), root.path(), true).with_birth(birth);
    assert_eq!(
        controller.execute(&req, &|| true).unwrap()["phase"],
        "denied"
    );
    assert!(controller.execute(&req, &|| true).is_err());
    assert_eq!(
        controller
            .execute(&request("click"), &|| false)
            .unwrap_err()
            .to_string(),
        INVALID
    );
    let mut other = request("click");
    other["operation_id"] = "10112233445566778899aabbccddeeff".into();
    let phase = controller.execute(&other, &|| false).unwrap();
    assert_eq!(phase["ok"], false);
    assert!(matches!(phase["phase"].as_str(), Some("denied" | "stale")));
}

#[test]
fn list_and_confirmed_foreground_focus_do_not_issue_input_or_collect_images() {
    let mut last = None;
    let mut issued = false;
    let windows = perform(
        &request("list_windows"),
        birth,
        &mut last,
        &mut issued,
        |name, args, _| {
            assert_eq!(name, "list_windows");
            assert_eq!(args, &json!({}));
            Ok(json!([row()]))
        },
    )
    .unwrap();
    assert_eq!(windows["windows"][0]["window_id"], "cua:50:7");
    let reply = perform(
        &request("focus"),
        birth,
        &mut last,
        &mut issued,
        |name, args, _| match name {
            "list_windows" => Ok(json!([row()])),
            "get_window_state" => {
                assert_eq!(args["include_screenshot"], false);
                assert_eq!(args["include_accessibility_tree"], true);
                Ok(state())
            }
            _ => panic!("unexpected call {name}"),
        },
    )
    .unwrap();
    assert!(!issued);
    assert_eq!(reply["window"]["foreground"], true);
    assert_eq!(reply["view"]["width"], 420);
    assert_eq!(reply["view"]["controls"][0]["ref"], "s1:4");
    assert!(reply.get("data_b64").is_none());
}

#[test]
fn busy_or_unavailable_controller_declines_without_dispatch() {
    let root = tempfile::tempdir().unwrap();
    let controller = DesktopControl::new(root.path(), root.path(), true);
    let request = request("type_text");
    let held = controller.access.lock().unwrap();
    let busy = controller.execute(&request, &|| false).unwrap();
    assert_eq!(busy, failure(&request, "stale"));
    drop(held);
    assert_eq!(
        controller.execute(&request, &|| false).unwrap(),
        failure(&request, "denied")
    );
}

#[test]
fn focus_refuses_background_or_missing_evidence_without_observing_content() {
    let mut req = request("focus");
    req["binding"]["window"]["foreground"] = false.into();
    let mut background = row();
    background["focused"] = false.into();
    let mut unknown = row();
    unknown.as_object_mut().unwrap().remove("focused");
    for target in [background, unknown] {
        let mut last = snapshot();
        let mut issued = false;
        let result = perform(&req, birth, &mut last, &mut issued, |name, args, queued| {
            assert_eq!(name, "list_windows");
            assert_eq!(args, &json!({"pid":50}));
            *queued = true;
            Ok(json!([target]))
        })
        .unwrap();
        assert_eq!(result, failure(&req, "denied"));
        assert!(!issued && last.is_none());
    }
}

#[test]
fn focus_must_stay_unique_and_on_the_bound_process_and_window_through_observation() {
    let mut other = row();
    other["window_id"] = 8.into();
    let mut ambiguous = row();
    ambiguous["foreground"] = false.into();
    let mut lost = row();
    lost["focused"] = false.into();
    let mut replaced = row();
    replaced["birth"] = 200.125.into();
    let mut contradicted = state();
    contradicted["foreground"] = false.into();
    let mut wrong_pid = state();
    wrong_pid["pid"] = 51.into();
    for (before, view, after) in [
        (json!([ambiguous]), state(), json!([row()])),
        (json!([row(), other]), state(), json!([row()])),
        (json!([row()]), contradicted, json!([row()])),
        (json!([row()]), wrong_pid, json!([row()])),
        (json!([row()]), state(), json!([other])),
        (json!([row()]), state(), json!([lost])),
        (json!([row()]), state(), json!([replaced])),
        (json!([row()]), state(), json!([row(), {"focused":true}])),
    ] {
        let mut last = snapshot();
        let mut issued = false;
        let mut read = false;
        assert!(perform(
            &request("focus"),
            birth,
            &mut last,
            &mut issued,
            |name, _, queued| {
                *queued = true;
                match name {
                    "list_windows" if !read => Ok(before.clone()),
                    "get_window_state" => {
                        read = true;
                        Ok(view.clone())
                    }
                    "list_windows" => Ok(after.clone()),
                    _ => panic!("unexpected call {name}"),
                }
            }
        )
        .is_err());
        assert!(last.is_none() && !issued);
    }
}

#[test]
fn background_typing_never_claims_focus_and_queue_boundary_is_explicit() {
    let mut req = request("type_text");
    req["binding"]["window"]["foreground"] = false.into();
    req["details"]["input"]["text"] = "hello".into();
    let mut background = row();
    background["focused"] = false.into();
    for (dispatch, confirm) in [(false, false), (true, false), (true, true)] {
        let mut last = snapshot();
        last.as_mut().unwrap().window["foreground"] = false.into();
        let mut issued = false;
        let mut attempts = 0;
        let reply = perform(
            &req,
            birth,
            &mut last,
            &mut issued,
            |name, args, queued| match name {
                "list_windows" => Ok(json!([background])),
                "get_window_state" => Ok(state()),
                "type_text" => {
                    attempts += 1;
                    assert_eq!(args["delivery_mode"], "background");
                    assert_eq!(args["window_id"], 7);
                    *queued = dispatch;
                    ensure!(confirm, "no reply");
                    Ok(json!({"input_sent":true}))
                }
                _ => panic!("unexpected call {name}"),
            },
        );
        assert_eq!(issued, dispatch);
        assert_eq!(attempts, 1);
        assert_eq!(last.is_some(), confirm);
        assert_eq!(reply.is_ok(), confirm);
    }
}

#[test]
fn send_once_recheck_owner_and_return_only_the_fresh_view() {
    let mut last = snapshot();
    let mut issued = false;
    let mut calls = Vec::new();
    let reply=perform(&request("click"),birth,&mut last,&mut issued,|name,args,queued|{
        calls.push(name.to_string());
        match name {
            "list_windows"=>Ok(json!([row()])),
            "click"=>{
                *queued = true;
                assert_eq!(args,&json!({"pid":50,"window_id":7,"delivery_mode":"background","element_token":"s1:4"}));
                Ok(json!({"effect":"confirmed","delivery":{"mode":"background"}}))
            }
            "get_window_state"=>{
                let mut fresh=state();
                fresh["snapshot_id"]="s2".into();
                fresh["elements"][0]["element_token"]="s2:9".into();
                Ok(fresh)
            }
            _=>panic!("unexpected call {name}"),
        }
    }).unwrap();
    assert_eq!(
        calls,
        [
            "list_windows",
            "click",
            "list_windows",
            "get_window_state",
            "list_windows"
        ]
    );
    assert!(issued);
    assert_eq!(reply["input_sent"], true);
    assert_eq!(reply["view"]["snapshot_id"], "s2");
    assert!(!reply.to_string().contains("s1:4"));
    let mut issued = false;
    assert!(perform(
        &request("click"),
        birth,
        &mut last,
        &mut issued,
        |name, _, _| {
            assert_eq!(name, "list_windows");
            Ok(json!([row()]))
        }
    )
    .is_err());
    assert!(!issued && last.is_none());
}

#[test]
fn ambiguity_after_dispatch_never_becomes_permission_to_retry() {
    for (response, denied) in [
        (json!({"effect":"refused","input_sent":false}), true),
        (json!({"effect":"none"}), true),
        (json!({"effect":"refused","input_sent":true}), false),
        (json!({"effect":"none","ok":true}), false),
        (json!({"effect":"unknown","input_sent":true}), false),
        (json!({"effect":"confirmed","input_sent":false}), false),
        (json!({"effect":"confirmed","pid":55}), false),
        (
            json!({"effect":"confirmed","delivery_mode":"foreground"}),
            false,
        ),
        (
            json!({"effect":"confirmed","delivery":{"mode":"foreground"}}),
            false,
        ),
        (json!({"effect":"confirmed"}), false),
        (Value::Null, false),
    ] {
        let mut last = snapshot();
        let mut issued = false;
        let mut sent = 0;
        let result = perform(
            &request("click"),
            birth,
            &mut last,
            &mut issued,
            |name, _, queued| match name {
                "list_windows" if sent == 0 => Ok(json!([row()])),
                "click" => {
                    *queued = true;
                    sent += 1;
                    ensure!(!response.is_null(), "lost reply");
                    Ok(response.clone())
                }
                "list_windows" => Ok(json!([])),
                _ => panic!("unexpected call {name}"),
            },
        );
        assert_eq!(sent, 1);
        assert!(last.is_none());
        assert_eq!(issued, !denied, "{response}");
        if denied {
            assert_eq!(result.unwrap()["phase"], "denied");
        } else {
            assert!(result.is_err());
        }
    }
}

#[test]
fn stale_or_edited_target_is_rejected_before_any_input() {
    for (path, value) in [
        ("/binding/window/birth", json!(99.0)),
        ("/binding/window/pid", json!(1)),
        ("/binding/snapshot_id", json!("new")),
        ("/binding/width", json!(420)),
        ("/details/include_screenshot", json!(false)),
        ("/details/include_text", json!(false)),
        ("/details/target/ref", json!("other:0")),
        ("/details/target/name", json!("Discard")),
        ("/binding/target", json!("s1:8")),
        ("/details/window/title", json!("Other")),
        ("/details/window/app", json!("Other")),
        ("/details/input", json!({"action":"open"})),
    ] {
        let mut req = request("click");
        *req.pointer_mut(path).unwrap() = value;
        let mut last = snapshot();
        let mut issued = false;
        assert!(
            perform(&req, birth, &mut last, &mut issued, |name, _, _| {
                assert_eq!(name, "list_windows", "{path}");
                Ok(json!([row()]))
            })
            .is_err(),
            "{path}"
        );
        assert!(!issued && last.is_none());
    }
    for (path, value) in [
        ("/title", json!("New")),
        ("/focused", json!(false)),
        ("/bounds/width", json!(1)),
    ] {
        let mut changed = row();
        *changed.pointer_mut(path).unwrap() = value;
        let mut issued = false;
        assert!(perform(
            &request("click"),
            birth,
            &mut snapshot(),
            &mut issued,
            |name, _, _| {
                assert_eq!(name, "list_windows");
                Ok(json!([changed]))
            }
        )
        .is_err());
        assert!(!issued);
    }
}

#[test]
fn gestures_are_exact_and_frame_bounded_with_no_foreground_fallback() {
    let view = snapshot().unwrap().view;
    for (action, input, method) in [
        (
            "click",
            json!({"x":839,"y":483,"button":"left","count":2}),
            "double_click",
        ),
        (
            "click",
            json!({"x":2,"y":1,"button":"right","count":1}),
            "right_click",
        ),
        ("press_key", json!({"keys":"cmd+a"}), "hotkey"),
        ("press_key", json!({"keys":["Enter"]}), "press_key"),
        ("type_text", json!({"text":"例λ"}), "type_text"),
        ("set_value", json!({"value":"Example"}), "set_value"),
        ("scroll", json!({"x":0,"y":0,"delta":-201}), "scroll"),
        (
            "drag",
            json!({"from_x":0,"from_y":0,"to_x":839,"to_y":483}),
            "drag",
        ),
        (
            "drag",
            json!({"from_x":0,"from_y":0,"to_x":840,"to_y":0}),
            "",
        ),
        (
            "click",
            json!({"x":0,"y":484,"button":"left","count":1}),
            "",
        ),
        (
            "click",
            json!({"x":1,"y":1,"button":"middle","count":1}),
            "",
        ),
        ("press_key", json!({"keys":"cmd++"}), ""),
        ("type_text", json!({"text":"invisible\n"}), ""),
        ("type_text", json!({"text":"a","retry":true}), ""),
    ] {
        let mut req = request(action);
        if action == "click" {
            req["details"]["target"] = Value::Null;
            req["binding"]["target"] = Value::Null;
        }
        req["details"]["input"] = input;
        let result = input::prepare(&req, &view);
        if method.is_empty() {
            assert!(result.is_err());
            continue;
        }
        let (name, args) = result.unwrap();
        assert_eq!(name, method);
        if name == "set_value" {
            assert_eq!(args["element_token"], "s1:4");
            assert!(args.get("delivery_mode").is_none());
        } else {
            assert_eq!(args["delivery_mode"], "background");
        }
    }
}
