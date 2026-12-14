use super::super::tests::render;
use super::*;

fn profile(command: &Value) -> Value {
    json!({"type":"doctor:result","request_id":command["request_id"],"summary":"warn",
        "findings":[{"level":"warn","title":"Model unavailable","detail":"No usable model.",
                     "fix":"Check the local model."}]})
}

fn runtime(command: &Value) -> Value {
    json!({"type":"inference:doctor","request_id":command["request_id"],"runtime_id":"","summary":"info",
        "targets":[{"executable":"private-path"}],
        "findings":[{"level":"ok","check":"Platform","detail":"macOS","fix":""},
                    {"level":"info","check":"Existing server","detail":"Review settings.","fix":""}]})
}

#[test]
fn clicking_once_runs_two_scoped_checks_without_rendering_private_inventory() {
    for width in [280., 540.] {
        let mut panel = Panel::new(7);
        let ctx = Context::default();
        let draw = |panel: &mut Panel, hit| {
            let mut sent = None;
            let (labels, _) = render(&ctx, hit, width, |ui| {
                if let Some(commands) = panel.draw(ui, 7, &mut sidebar::Manager::default()) {
                    assert!(sent.replace(commands).is_none());
                }
                None
            });
            (labels, sent)
        };
        let (start, sent) = draw(&mut panel, None);
        assert!(sent.is_none());
        let button = start["Run checks"];
        let [first, second] = draw(&mut panel, Some(button)).1.unwrap();
        for cmd in [&first, &second] {
            assert!(Uuid::parse_str(cmd["request_id"].as_str().unwrap()).is_ok());
        }
        assert_ne!(first["request_id"], second["request_id"]);
        assert_eq!(
            first,
            json!({"type":"doctor:run","request_id":first["request_id"]})
        );
        assert_eq!(
            second,
            json!({"type":"inference:doctor","request_id":second["request_id"],"runtime_id":"","findings_only":true})
        );
        let now = Instant::now();
        panel.receive(&runtime(&second), now);
        assert!(draw(&mut panel, Some(button)).1.is_none());
        panel.receive(&profile(&first), now);
        let (labels, sent) = draw(&mut panel, None);
        assert!(sent.is_none());
        for label in [
            "Model unavailable",
            "Check the local model.",
            "Existing server",
            "macOS",
            "Warning",
        ] {
            assert!(labels.contains_key(label), "{label} at {width}");
        }
        assert!(labels.keys().all(|s| !s.contains("private-path")));
        let [next, other] = draw(&mut panel, Some(labels["Run checks"])).1.unwrap();
        assert_ne!(first["request_id"], next["request_id"]);
        assert_ne!(second["request_id"], other["request_id"]);
        panel.receive(&runtime(&second), now);
        panel.receive(&profile(&first), now);
        let (pending, sent) = draw(&mut panel, None);
        assert!(
            sent.is_none()
                && !pending.contains_key("Model unavailable")
                && !pending.contains_key("macOS")
        );
    }
}

#[test]
fn report_names_and_deadlines_are_independent_and_never_trigger_another_read() {
    let now = Instant::now();
    let mut p = Panel::new(3);
    assert!(p.run(0, now).is_none() && p.run(4, now).is_none());
    let [first, second] = p.run(3, now).unwrap();
    assert!(p.run(3, now).is_none());
    assert!(!p.failed(&json!({"request_id":"other"})));
    p.receive(&runtime(&first), now);
    assert!(matches!(p.profile, Report::Failed));
    p.receive(&runtime(&second), now);
    assert!(matches!(p.runtime, Report::Ready(_)));
    assert!(!p.failed(&second));
    let [first, second] = p.run(3, now).unwrap();
    assert!(p.failed(&first));
    p.receive(&runtime(&second), now + Duration::from_secs(15));
    assert!(matches!(p.profile, Report::Failed) && matches!(p.runtime, Report::Failed));
    assert!(!p.waiting());
}

#[test]
fn invalid_findings_do_not_leave_a_partial_or_misleading_report() {
    let mut valid = runtime(&Value::Null);
    valid["findings"][1]["detail"] = "é".repeat(256).into();
    assert!(Report::parse(&valid, true).is_some());
    for (field, bad) in [
        ("/runtime_id", json!("mlx")),
        ("/runtime_id", Value::Null),
        ("/summary", json!("ok")),
        ("/summary", json!("bad")),
        ("/findings", json!([])),
        ("/findings", json!(vec![valid["findings"][1].clone(); 257])),
        ("/findings/0/check", json!("")),
        ("/findings/0/check", json!("x".repeat(257))),
        ("/findings/0/detail", json!("é".repeat(257))),
        ("/findings/0/detail", json!(" ")),
        ("/findings/0/detail", json!("label\u{202e}hidden")),
        ("/findings/0/fix", json!("first\nsecond")),
        ("/findings/0/fix", json!("x".repeat(513))),
        ("/findings/0/fix", Value::Null),
        ("/findings/0/level", json!("error")),
    ] {
        let mut value = valid.clone();
        *value.pointer_mut(field).unwrap() = bad;
        assert!(Report::parse(&value, true).is_none(), "{field}");
    }
    valid["error"] = json!("private");
    assert!(Report::parse(&valid, true).is_none());
}

#[test]
fn native_main_only_reports_are_forgotten_on_close_or_disconnect() {
    assert!(!Page::Diagnostics.visible(false));
    let mut deck = Deck::default();
    assert!(!Page::Diagnostics.enabled(&deck));
    deck.online(2);
    let ctx = Context::default();
    let draw = |owned, hit| {
        let mut selected = None;
        let (labels, _) = render(&ctx, hit, 780., |ui| {
            selected = navigation::sections(
                ui,
                Page::General,
                true,
                owned,
                &deck,
                &mut sidebar::Manager::default(),
            )
            .1;
            None
        });
        (labels, selected)
    };
    for owned in [false, true] {
        let (labels, _) = draw(owned, None);
        assert_eq!(
            draw(owned, Some(labels["Diagnostics"])).1,
            owned.then_some(Page::Diagnostics)
        );
    }
    for close in [true, false] {
        let mut settings = Settings {
            open: true,
            diagnostics: Some(Box::new(Panel::new(deck.epoch))),
            ..Default::default()
        };
        assert_eq!(settings.page(), Page::Diagnostics);
        let [one, two] = settings
            .diagnostics
            .as_mut()
            .unwrap()
            .run(deck.epoch, Instant::now())
            .unwrap();
        assert!(settings.receive(&profile(&one)));
        assert!(
            settings.receive(
                &json!({"type":"error","request_id":two["request_id"],"error":"untrusted"})
            )
        );
        if close {
            settings.toggle()
        } else {
            settings.disconnect()
        }
        assert!(settings.diagnostics.is_none());
        assert!(settings.receive(&runtime(&two)));
        assert!(settings.diagnostics.is_none());
    }
}
