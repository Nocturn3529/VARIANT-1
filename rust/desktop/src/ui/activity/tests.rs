use super::*;
use crate::deck::Summary;
use serde_json::json;

fn connected() -> Activity {
    let mut log = Activity::default();
    log.online(Runtime::Native, false, false);
    log
}

fn turn() -> (Deck, Value) {
    let mut deck = Deck::default();
    deck.online(5);
    deck.active = "private chat".into();
    deck.sessions.push(Summary {
        id: deck.active.clone(),
        ..Default::default()
    });
    let chat = deck.chats.entry(deck.active.clone()).or_default();
    chat.loaded = true;
    chat.draft = "private question".into();
    let send = deck.submit().unwrap();
    let frame = json!({
        "type":"start","session_id":deck.active,"ticket_id":send["ticket_id"],
        "admission_id":"private admission","run_id":"private run",
        "text":"/private/docs/sample","error":"private error"
    });
    (deck, frame)
}

#[test]
fn only_bound_main_window_events_contribute_fixed_labels() {
    let (mut deck, mut msg) = turn();
    let mut log = connected();
    for key in ["session_id", "ticket_id", "run_id", "admission_id"] {
        let mut missing = msg.clone();
        missing.as_object_mut().unwrap().remove(key);
        log.observe(&deck, &missing);
    }
    log.observe(&deck, &json!({"type":"error","error":"private error"}));
    assert_eq!(log.entries.len(), 1);
    log.observe(&deck, &msg);
    assert_eq!(log.entries.back().unwrap().kind, EventKind::Started);
    deck.ingest(msg.clone());
    log.observe(&deck, &msg);
    msg["type"] = json!("done");
    msg["durable"] = json!(true);
    msg["status"] = json!("ok");
    msg["cancelled"] = json!(false);
    for key in [
        "chat_id",
        "session_id",
        "ticket_id",
        "run_id",
        "admission_id",
    ] {
        let mut wrong = msg.clone();
        wrong[key] = json!("elsewhere");
        log.observe(&deck, &wrong);
    }
    assert_eq!(log.entries.len(), 2);
    log.observe(&deck, &msg);
    assert_eq!(log.entries.back().unwrap().kind, EventKind::Finished);
    for (field, value, expected) in [
        ("status", json!("error"), EventKind::Interrupted),
        ("cancelled", json!(true), EventKind::Cancelled),
        ("durable", json!(false), EventKind::Unconfirmed),
        ("status", json!("private status"), EventKind::Unconfirmed),
    ] {
        let mut terminal = msg.clone();
        terminal[field] = value;
        assert_eq!(EventKind::reply(&deck, &terminal), Some(expected));
    }
    let summary = log.summary();
    assert_eq!(summary.lines().count(), 3);
    assert!(!summary.contains("private") && !summary.contains(msg["ticket_id"].as_str().unwrap()));
    deck.offline();
    log.observe(&deck, &msg);
    assert_eq!(summary, log.summary());
}

#[test]
fn offline_and_reconnect_do_not_import_trial_or_detached_history() {
    for flags in [
        (Runtime::Native, true, false),
        (Runtime::Native, false, true),
        (Runtime::Python, false, false),
        (Runtime::Adapter, false, false),
    ] {
        let mut log = connected();
        log.offline(false);
        log.offline(false);
        assert_eq!(log.entries.len(), 2);
        log.online(Runtime::Native, false, false);
        log.offline(true);
        assert_eq!(log.entries.back().unwrap().kind, EventKind::Failed);
        assert_eq!(log.entries.len(), 4);
        log.online(flags.0, flags.1, flags.2);
        log.offline(true);
        assert!(log.entries.is_empty() && log.first.is_none() && !log.connected);
    }
}

#[test]
fn bounded_history_keeps_newest_events_and_only_elapsed_time() {
    let mut log = connected();
    for _ in 0..CAPACITY {
        log.record(EventKind::Started);
    }
    log.record(EventKind::Finished);
    assert_eq!(log.entries.len(), CAPACITY);
    assert!(log.entries.front().unwrap().kind == EventKind::Started);
    assert!(log.summary().ends_with("Reply finished"));
    let entry = Entry {
        seconds: 90123,
        kind: EventKind::Unconfirmed,
    };
    assert_eq!(entry.text(), "+25:02:03  Reply outcome unconfirmed");
}

fn render(ctx: &Context, log: &mut Activity, at: Option<Pos2>, size: Vec2) -> FullOutput {
    let mut input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
        ..Default::default()
    };
    if let Some(pos) = at {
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
    let mut out = ctx.run_ui(input, |ui| {
        log.panel(ui);
        assert!(ui.min_rect().right() <= size.x + 1.);
    });
    out.textures_delta.clear();
    out
}

fn point(out: &FullOutput, name: &str) -> Pos2 {
    out.shapes
        .iter()
        .find_map(|s| match &s.shape {
            Shape::Text(t) if t.galley.text() == name => Some(t.visual_bounding_rect().center()),
            _ => None,
        })
        .unwrap()
}

#[test]
fn copy_and_clear_are_explicit_and_local_in_small_and_wide_panels() {
    for size in [vec2(280., 230.), vec2(780., 460.)] {
        let ctx = Context::default();
        desktop_style(&ctx);
        let mut log = connected();
        let initial = render(&ctx, &mut log, None, size);
        assert!(initial.platform_output.commands.is_empty());
        let copy = point(&initial, "Copy summary");
        let clicked = render(&ctx, &mut log, Some(copy), size);
        assert_eq!(
            clicked.platform_output.commands,
            [OutputCommand::CopyText(log.summary())]
        );
        let clear = point(&clicked, "Clear list");
        let cleared = render(&ctx, &mut log, Some(clear), size);
        assert!(cleared.platform_output.commands.is_empty());
        assert!(log.entries.is_empty());
        let empty = render(&ctx, &mut log, Some(copy), size);
        assert!(empty.platform_output.commands.is_empty());
        log.offline(false);
        assert_eq!(log.entries.len(), 1);
        assert!(log.summary().ends_with("Disconnected from the host"));
    }
}
