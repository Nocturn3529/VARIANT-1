use super::*;
use std::cell::Cell;

fn row() -> Value {
    json!({"pid":50,"window_id":7,"app_name":"Fixture","title":"Notes","focused":true,
        "bounds":{"x":-480,"y":120,"width":420,"height":242}})
}

fn target() -> Value {
    windows(&json!({"windows":[row()]}), &|_| Ok(100.125))
        .unwrap()
        .pop()
        .unwrap()
}

fn state() -> Value {
    json!({"pid":50,"window_id":7,"snapshot_id":"s1","window_bounds":row()["bounds"],
        "elements":[{"element_token":"s1:4","label":"Confirm","role":"AXButton",
            "value":"not included","frame":{"x":-436,"y":195.5,"w":72,"h":30},
            "screenshot_frame":{"x":88,"y":151,"w":144,"h":60}}],
        "observations":[{"role":"AXStaticText","name":"Status","element_token":"s1:9",
            "bounds":[-450,165,-390,180]}],
        "screenshot_frame_valid":true,"screenshot_width":840,"screenshot_height":484,
        "screenshot_scale":2,"coordinate_frame":"window","_image_base64":"iVBORw0KGgo=",
        "_image_mime_type":"image/png"})
}

#[test]
fn catalog_canonicalizes_verified_windows_once_per_process() {
    let calls = Cell::new(0);
    let mut second = row();
    second.as_object_mut().unwrap().remove("app_name");
    second["executable"] = "/fixture/Synthetic".into();
    second["focused"] = false.into();
    second["window_id"] = json!(0x62A123456789u64);
    second.as_object_mut().unwrap().remove("bounds");
    second
        .as_object_mut()
        .unwrap()
        .extend(row()["bounds"].as_object().unwrap().clone());
    let result = windows(&json!({"items":[row(),second]}), &|pid| {
        assert_eq!(pid, 50);
        calls.set(calls.get() + 1);
        Ok(100.125)
    })
    .unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!(result.len(), 2);
    assert_eq!(
        result[0],
        json!({"window_id":"cua:50:7","app":"cua-app:50","pid":50,"hwnd":7,
        "executable":"Fixture","title":"Notes","foreground":true,"minimized":false,
        "live":true,"birth":100.125,"bounds":[-480,120,-60,362]})
    );
    assert_eq!(result[1]["foreground"], false);
    assert_eq!(result[1]["executable"], "Synthetic");
    assert_eq!(result[1]["bounds"], result[0]["bounds"]);
}

#[test]
fn catalog_rejects_ambiguous_invisible_or_malformed_windows_before_birth() {
    let mut bad = vec![row(), row()];
    for (field, value) in [
        ("pid", json!(1)),
        ("pid", json!(u64::MAX)),
        ("pid", json!(50.5)),
        ("window_id", json!(0)),
        ("window_id", json!("7")),
        ("window_id", json!(MAX_ID + 1)),
        ("hwnd", json!(8)),
        ("process_id", json!(8)),
        ("bounds", json!([0, 0, 1, 0])),
        ("bounds", json!([1, 2, 3, u64::MAX])),
        ("bounds", json!({"x":1,"y":0,"w":2,"width":5,"h":3})),
        ("title", json!("  ")),
        ("title", json!("two\nlines")),
        ("app_name", Value::Null),
        ("minimized", json!(true)),
        ("is_on_screen", json!(false)),
        ("hidden", json!(true)),
        ("focused", json!("true")),
        ("isError", json!(true)),
    ] {
        let mut r = row();
        r["window_id"] = json!(100 + bad.len());
        r[field] = value;
        bad.push(r);
    }
    assert!(windows(&json!(bad), &|_| panic!()).unwrap().is_empty());
    for malformed in [
        json!({}),
        json!({"items":[],"windows":[]}),
        json!({"isError":true,"windows":[]}),
        json!(vec![Value::Null; 4097]),
    ] {
        assert!(windows(&malformed, &|_| panic!()).is_err());
    }
}

#[test]
fn catalog_skips_unknown_or_impossible_start_times() {
    for started in [0., -1., f64::INFINITY, f64::NAN, f64::MAX] {
        assert!(windows(&json!([row()]), &|_| Ok(started))
            .unwrap()
            .is_empty());
    }
    assert!(windows(&json!([row()]), &|_| Err(
        std::io::ErrorKind::NotFound.into()
    ))
    .unwrap()
    .is_empty());
}

#[test]
fn explicit_text_and_screenshot_map_each_frame_to_its_own_units() {
    let win = target();
    let data = state();
    let minimal = view(&win, &data, false, false).unwrap();
    assert_eq!(
        minimal,
        json!({"width":420,"height":242,"snapshot_id":"s1","controls":[]})
    );
    let text = view(&win, &data, true, false).unwrap();
    assert_eq!(
        text["controls"],
        json!([
        {"ref":"s1:4","actionable":true,"name":"Confirm","role":"AXButton","bounds":[44,75,116,105]},
        {"ref":"","actionable":false,"name":"Status","role":"AXStaticText","bounds":[30,45,90,60]}])
    );
    assert!(text.get("data_b64").is_none());
    let shot = view(&win, &data, true, true).unwrap();
    assert_eq!(shot["width"], 840);
    assert_eq!(shot["height"], 484);
    assert_eq!(shot["data_b64"], data["_image_base64"]);
    assert_eq!(shot["controls"][0]["bounds"], json!([88, 151, 232, 211]));
    assert_eq!(shot["controls"][1]["bounds"], json!([60, 90, 180, 120]));
    let visual = view(&win, &data, false, true).unwrap();
    assert_eq!(visual["controls"], json!([]));
    assert_eq!(visual["data_b64"], shot["data_b64"]);
}

#[test]
fn rejects_unproven_identity_or_changed_geometry_in_every_view() {
    let win = target();
    for (field, bad) in [
        ("pid", json!(51)),
        ("window_id", json!(8)),
        ("window_id", Value::Null),
        ("birth", json!(100.126)),
        ("snapshot_id", json!(" ")),
        ("snapshot_id", json!("s1\n")),
        ("snapshot_id", json!("x".repeat(513))),
        ("hwnd", json!(6)),
        ("window_bounds", Value::Null),
        ("window_bounds", json!([-479, 120, -59, 362])),
        ("window_bounds", json!([-480, 120.1, -60, 362])),
        ("ok", json!(false)),
        ("is_on_screen", json!(false)),
        ("minimized", json!(true)),
    ] {
        let mut v = state();
        v[field] = bad;
        assert!(view(&win, &v, true, true).is_err(), "{field}");
        assert!(view(&win, &v, false, false).is_err(), "{field}");
    }
    for key in [
        "window_id",
        "pid",
        "hwnd",
        "app",
        "title",
        "executable",
        "live",
        "birth",
        "bounds",
    ] {
        let mut w = win.clone();
        w.as_object_mut().unwrap().remove(key);
        assert!(view(&w, &state(), true, true).is_err(), "{key}");
    }
}

#[test]
fn capture_requires_a_single_bounded_image_on_a_verified_window_frame() {
    let win = target();
    for (field, bad) in [
        ("screenshot_frame_valid", json!(false)),
        ("screenshot_frame_valid", Value::Null),
        (
            "screenshot_error",
            json!({"code":"surface_identity_unproven"}),
        ),
        ("screenshot_width", json!(0)),
        ("screenshot_scale", json!(1)),
        ("screenshot_height", json!(i64::MAX)),
        ("coordinate_frame", json!("desktop")),
        ("_image_mime_type", json!("image/jpeg")),
        ("image_base64", json!("AAAA")),
        ("_image_base64", json!("!bad")),
        ("_image_base64", json!("A===")),
        ("_image_base64", json!("")),
        ("_image_base64", Value::Null),
        ("_image_base64", json!("a".repeat(8_000_004))),
    ] {
        let mut v = state();
        v[field] = bad;
        assert!(view(&win, &v, false, true).is_err(), "{field}");
        assert!(view(&win, &v, true, false)
            .unwrap()
            .get("data_b64")
            .is_none());
    }
    let mut big = state();
    big["screenshot_width"] = json!(4200);
    big["screenshot_height"] = json!(4840);
    big["screenshot_scale"] = json!(10);
    big["window_bounds"] = json!([-480, 120, -60, 604]);
    let mut large_window = win;
    large_window["bounds"] = big["window_bounds"].clone();
    assert!(view(&large_window, &big, false, true).is_err());
}

#[test]
fn sensitive_or_unbound_controls_never_contribute_user_text() {
    let win = target();
    let mut v = state();
    v["document_text"] = "ignored".into();
    v["selected_text"] = "ignored".into();
    v["observations"] = json!([]);
    v["elements"] = json!([
        {"name":"ignored","role":"AXSecureTextField"},
        {"label":"ignored","protected":true},
        {"label":"ignored","is_password":true},
        {"label":"ignored","states":["protected"]},
        {"label":"ignored","state":{"is_sensitive":true}},
        {"label":"ignored","subrole":"AXSecureTextField"},
        {"label":"password=ignored"},
        {"label":"ignored","window_id":9},
        {"label":"ignored","snapshot_id":"another"},
        {"label":"ignored","pid":55},
        {"label":"ignored","offscreen":true},
        {"label":"ignored","frame":[100,100,150,150]},
        {"label":"ignored","frame":[-400,150,-390,160],"screenshot_frame":[30,40,60,70]},
        {"element_token":"driver:private","label":"driver:private"},
        {"label":"ignored driver:private"},
        {"name":"s1"},
        {"label":"\u{200b}ignored"},
        {"role":"ignored","value":"ignored","element_token":"s1:1"},
        {"name":"Confirm","value":"ignored","text":"ignored","id":0}
    ]);
    let shot = view(&win, &v, true, true).unwrap();
    assert_eq!(
        shot["controls"],
        json!([{"name":"Confirm","ref":"0","bounds":null,
        "actionable":true,"role":"control"}])
    );
    v["degraded"] = true.into();
    v["degraded_reason"] = "accessibility_window_identity_unproven: application-scoped".into();
    let image_only = view(&win, &v, true, true).unwrap();
    assert_eq!(image_only["controls"], json!([]));
    assert_eq!(image_only["data_b64"], shot["data_b64"]);
}

#[test]
fn duplicate_disabled_and_unbound_tokens_cannot_be_used_for_actions() {
    let mut v = state();
    v["elements"] = json!([
        {"name":"Other","element_token":"duplicate"},
        {"label":"First","element_token":"duplicate"},
        {"label":"Blocked","element_token":"s1:4","enabled":false},
        {"label":"Inactive","element_token":"s1:5","disabled":true},
        {"label":"Tokenless"},
        {"label":"Name","element_token":"s1:9"},
        {"label":"Malformed","element_token":"s1\n"},
        {"label":"Malformed","element_token":"x".repeat(1025)},
    ]);
    let projected = view(&target(), &v, true, false).unwrap();
    let controls = projected["controls"].as_array().unwrap();
    assert_eq!(controls.len(), 9);
    assert!(controls
        .iter()
        .all(|v| v["ref"] == "" && v["actionable"] == false));
}

#[test]
fn scans_all_tokens_before_applying_the_public_control_limit() {
    let mut v = state();
    let mut data = (0..401)
        .map(|i| json!({"name":format!("Button{i}"),"element_token":format!("s1:{i}")}))
        .collect::<Vec<_>>();
    data.push(data[0].clone());
    v["elements"] = data.into();
    let projected = view(&target(), &v, true, false).unwrap();
    let controls = projected["controls"].as_array().unwrap();
    assert_eq!(controls.len(), 400);
    assert_eq!(controls[0]["ref"], "");
    assert_eq!(controls[399]["ref"], "s1:399");
    v["elements"] = json!(vec![Value::Null; 5001]);
    assert!(view(&target(), &v, true, false).is_err());
    assert_eq!(
        view(&target(), &v, false, false).unwrap()["controls"],
        json!([])
    );
}

#[test]
fn whole_window_protection_blocks_titles_and_all_view_modes() {
    let mut row = row();
    row["is_sensitive"] = true.into();
    assert!(windows(&json!([row]), &|_| panic!()).unwrap().is_empty());
    row["is_sensitive"] = false.into();
    row["title"] = "password=ignored".into();
    assert!(windows(&json!([row]), &|_| panic!()).unwrap().is_empty());
    let mut v = state();
    v["protected"] = true.into();
    for text in [false, true] {
        for image in [false, true] {
            assert!(view(&target(), &v, text, image).is_err());
        }
    }
}
