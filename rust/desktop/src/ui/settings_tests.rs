use super::*;
use std::collections::HashMap;

fn reply(cmd: &Value) -> Value {
    json!({"type":"desktop:status", "ok":true, "request_id":cmd["request_id"],"platform":"darwin",
        "can_request_permissions":true, "driver":{"available":true,"state":"stopped","version":"0.57.0"},
        "permissions":{"accessibility":true,"screen_recording":null}})
}

fn frame(
    ctx: &Context,
    c: &mut Control,
    hit: Option<Pos2>,
    width: f32,
) -> (HashMap<String, Pos2>, Option<Value>) {
    let mut input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 620.))),
        ..RawInput::default()
    };
    if let Some(pos) = hit {
        input.events.push(Event::PointerMoved(pos));
        for pressed in [true, false] {
            input.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
    }
    let mut cmd = None;
    let mut out = ctx.run_ui(input, |ui| {
        if let Some(value) = controls(ui, c, &mut sidebar::Manager::default(), true) {
            assert!(cmd.replace(value).is_none());
        }
    });
    out.textures_delta.clear();
    let mut labels = HashMap::new();
    for shape in out.shapes {
        if let Shape::Text(text) = shape.shape {
            let center = text.visual_bounding_rect().center();
            assert!(center.x >= 0. && center.x < width);
            assert!(shape.clip_rect.contains(center));
            labels.insert(text.galley.text().to_string(), center);
        }
    }
    (labels, cmd)
}

#[test]
fn only_explicit_on_screen_confirmation_can_request_permissions() {
    for width in [280., 456.] {
        let ctx = Context::default();
        let mut c = Control::default();
        let (_, cmd) = frame(&ctx, &mut c, None, width);
        let read = cmd.unwrap();
        assert_eq!(read["type"], "desktop:status");
        assert!(read.get("user_initiated").is_none());
        c.receive(&reply(&read), Instant::now());
        assert!(c.query(Instant::now(), true).is_none());
        for cancel in [true, false] {
            let (labels, cmd) = frame(&ctx, &mut c, None, width);
            assert!(cmd.is_none());
            assert!(labels.contains_key("Allowed") && labels.contains_key("Unknown"));
            assert!(
                frame(&ctx, &mut c, Some(labels["Request permissions…"]), width)
                    .1
                    .is_none()
            );
            let (labels, cmd) = frame(&ctx, &mut c, None, width);
            assert!(cmd.is_none());
            let button = if cancel { "Cancel" } else { "Continue" };
            let (_, cmd) = frame(&ctx, &mut c, Some(labels[button]), width);
            if cancel {
                assert!(cmd.is_none());
                assert!(!c.confirm);
            } else {
                let request = cmd.unwrap();
                assert_eq!(request["type"], "desktop:permissions:request");
                assert_eq!(request["user_initiated"], true);
                assert_ne!(request["request_id"], read["request_id"]);
                assert!(!c.confirm);
                assert!(c.query(Instant::now(), true).is_none());
                assert!(frame(&ctx, &mut c, None, width).1.is_none());
            }
        }
    }
}

#[test]
fn refreshes_only_while_waiting_and_ignores_out_of_order_replies() {
    let start = Instant::now();
    let mut c = Control::default();
    let mut stale = reply(&c.tick(start).unwrap());
    stale["driver"]["state"] = "waiting_permissions".into();
    c.receive(&stale, start);
    assert!(!c.can_ask());
    assert!(c.tick(start).is_none());
    let later = start + Duration::from_secs(2);
    let read = c.tick(later).unwrap();
    assert_eq!(read["type"], "desktop:status");
    assert!(read.get("user_initiated").is_none());
    c.receive(&stale, later);
    assert!(c.matches(&read));
    let mut result = reply(&read);
    result["permissions"]["screen_recording"] = true.into();
    c.receive(&result, later);
    c.receive(&stale, later);
    assert_eq!(c.report.as_ref().unwrap().recording, Some(true));
    assert!(c.tick(start + Duration::from_secs(45)).is_none());
}

#[test]
fn disconnect_and_close_clear_confirmation_and_never_replay() {
    let now = Instant::now();
    let mut settings = Settings {
        open: true,
        control: Some(Control::default()),
        ..Default::default()
    };
    let c = settings.control.as_mut().unwrap();
    let read = c.tick(now).unwrap();
    c.receive(&reply(&read), now);
    c.confirm = true;
    let asked = c.query(now, true).unwrap();
    settings.disconnect();
    assert!(settings.receive(&reply(&asked)));
    let c = settings.control.as_mut().unwrap();
    assert!(!c.confirm);
    assert!(c.report.is_none());
    let read = c.tick(now).unwrap();
    assert_eq!(read["type"], "desktop:status");
    assert!(!settings.failed(&asked));
    assert!(settings.failed(&read));
    let c = settings.control.as_mut().unwrap();
    assert!(c.error.is_some());
    assert!(c.tick(now + Duration::from_secs(25)).is_none());
    let read = c.query(now, false).unwrap();
    settings.toggle();
    settings.receive(&reply(&read));
    assert!(settings.control.is_none());
}

#[test]
fn an_unacknowledged_request_needs_manual_status_refresh() {
    let now = Instant::now();
    let mut c = Control::default();
    let read = c.tick(now).unwrap();
    c.receive(&reply(&read), now);
    c.confirm = true;
    let asked = c.query(now, true).unwrap();
    let later = now + Duration::from_secs(12);
    assert!(c.tick(later).is_none());
    assert!(c.error.is_some());
    c.receive(&reply(&asked), later);
    assert!(!c.can_ask());
    assert!(c.tick(later + Duration::from_secs(40)).is_none());
    let read = c.query(later, false).unwrap();
    assert_eq!(read["type"], "desktop:status");
    assert_ne!(read["request_id"], asked["request_id"]);
}

#[test]
fn unsupported_platforms_and_invalid_results_never_offer_a_permission_request() {
    let now = Instant::now();
    for variant in [
        "linux",
        "win32",
        "unavailable",
        "owner",
        "rejected",
        "broken",
    ] {
        let mut c = Control::default();
        let mut response = reply(&c.tick(now).unwrap());
        match variant {
            "linux" | "win32" => response["platform"] = variant.into(),
            "unavailable" => response["driver"] = json!({"state":"unavailable","available":false}),
            "owner" => response["can_request_permissions"] = false.into(),
            "rejected" => response["ok"] = false.into(),
            _ => response["driver"]["available"] = false.into(),
        };
        response["driver"]["error"] = "sensitive host output".into();
        response["driver"]["version"] = "private text".into();
        c.receive(&response, now);
        let (labels, cmd) = frame(&Context::default(), &mut c, None, 300.);
        assert!(!labels.contains_key("Request permissions…"));
        assert!(
            !labels
                .keys()
                .any(|s| s.contains("private") || s.contains("sensitive"))
        );
        assert!(cmd.is_none());
        c.confirm = true;
        assert!(c.query(now, true).is_none());
    }
}
