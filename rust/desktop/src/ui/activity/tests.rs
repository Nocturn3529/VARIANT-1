use super::*;
use crate::deck::Summary;
use serde_json::json;

fn connected() -> Activity {
    let mut log = Activity::default();
    log.online(false, false);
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
    for flags in [(true, false), (false, true)] {
        let mut log = connected();
        log.offline(false);
        log.offline(false);
        assert_eq!(log.entries.len(), 2);
        log.online(false, false);
        log.offline(true);
        assert_eq!(log.entries.back().unwrap().kind, EventKind::Failed);
        assert_eq!(log.entries.len(), 4);
        log.online(flags.0, flags.1);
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

#[test]
fn live_turn_progress_records_once_without_retaining_output_or_tool_details() {
    let (mut deck, mut frame) = turn();
    let mut log = connected();
    log.observe(&deck, &frame);
    deck.ingest(frame.clone());
    for (kind, action, status) in [
        ("thinking", "", "running"),
        ("activity", "tool:start", "running"),
        ("activity", "tool:result", "ok"),
        ("chat:queue_progress", "", "delivered"),
        ("token", "", ""),
        ("token", "", ""),
    ] {
        frame["type"] = json!(kind);
        frame["event"] = json!(action);
        frame["status"] = json!(status);
        frame["state"] = json!(status);
        frame["summary_source"] = json!("provider_summary");
        frame["summary_revision"] = json!(1);
        frame["tool"] = json!("private tool");
        frame["call_id"] = json!("private call");
        frame["token"] = json!("private token");
        frame["result_preview"] = json!("private output");
        let size = log.entries.len();
        for key in ["session_id", "ticket_id", "admission_id", "run_id"] {
            let mut wrong = frame.clone();
            wrong[key] = json!("foreign");
            log.observe(&deck, &wrong);
        }
        assert_eq!(log.entries.len(), size);
        log.observe(&deck, &frame);
        deck.ingest(frame.clone());
    }
    frame["type"] = json!("done");
    frame["status"] = json!("ok");
    frame["cancelled"] = json!(false);
    frame["durable"] = json!(true);
    frame["persistence_warning"] = json!("private path");
    log.observe(&deck, &frame);
    assert_eq!(
        log.entries
            .iter()
            .map(|entry| entry.kind)
            .collect::<Vec<_>>(),
        vec![
            EventKind::Connected,
            EventKind::Started,
            EventKind::Thinking,
            EventKind::ToolStarted,
            EventKind::ToolFinished,
            EventKind::Delivered,
            EventKind::Streaming,
            EventKind::Finished,
            EventKind::SaveWarning,
        ]
    );
    assert!(!log.summary().contains("private"));
}

#[test]
fn chat_and_model_events_follow_the_loaded_session_without_poll_noise() {
    let mut deck = Deck::default();
    let mut log = connected();
    deck.online(4);
    deck.active = "current".into();
    let frame = json!({"type":"chat:session","session":{"id":"current","messages":[]}});
    log.observe(&deck, &frame);
    deck.chats.entry(deck.active.clone()).or_default().loaded = true;
    log.observe(&deck, &frame);
    log.catalog(&deck);
    deck.catalog_loaded = true;
    deck.catalog_revision = 8;
    log.catalog(&deck);
    log.catalog(&deck);
    deck.switching = Some(("fresh".to_string(), Instant::now()));
    let mut switched = json!({"type":"chat:session","session":{"id":"other","messages":[]},
        "navigation":{"request_id":"late","effective_id":"other","status":"created"}});
    log.observe(&deck, &switched);
    switched["navigation"]["request_id"] = json!("fresh");
    log.observe(&deck, &switched);
    assert_eq!(
        log.entries
            .iter()
            .map(|entry| entry.kind)
            .collect::<Vec<_>>(),
        vec![
            EventKind::Connected,
            EventKind::ChatOpened,
            EventKind::CatalogReady,
            EventKind::ChatCreated
        ]
    );
    assert!(!log.summary().contains("current") && !log.summary().contains("other"));
}

#[test]
fn decline_and_tool_failure_remain_visible_after_clearing_the_log() {
    let (mut deck, mut frame) = turn();
    let mut log = connected();
    log.entries.clear();
    let denied = json!({"type":"chat:rejected", "session_id":deck.active,"ticket_id":frame["ticket_id"],
        "error":"sensitive server details"});
    log.observe(&deck, &denied);
    deck.ingest(frame.clone());
    frame["type"] = json!("activity");
    frame["event"] = json!("tool:result");
    frame["call_id"] = json!("call");
    for (status, expected) in [
        ("failed", EventKind::ToolFailed),
        ("unknown_effect", EventKind::ToolUnconfirmed),
    ] {
        frame["status"] = json!(status);
        log.observe(&deck, &frame);
        assert_eq!(log.entries.back().unwrap().kind, expected);
    }
    assert_eq!(log.entries.len(), 3);
    assert_eq!(log.entries.front().unwrap().kind, EventKind::Declined);
    assert!(!log.summary().contains("sensitive"));
}
