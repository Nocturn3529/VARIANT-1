use super::*;
use serde_json::json;
use std::collections::HashSet;

fn schedules(items: Value) -> Automations {
    let mut tasks = Automations::default();
    tasks.open();
    let read = tasks.tick(true).unwrap();
    assert_eq!(read["type"], "automation:list");
    tasks.receive(&json!({"type":"automations","request_id":read["request_id"],"items":items}));
    assert!(tasks.loaded && !tasks.busy());
    tasks
}

#[test]
fn modal_and_utility_each_show_the_current_automation_title_once() {
    let ctx = Context::default();
    ctx.set_fonts(crate::art::desktop_fonts());
    let check = |tasks: &Automations, expected: &str| {
        let title = panel_title(tasks);
        assert_eq!(title, expected);
        for detached in [false, true] {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(460., 390.))),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                if detached {
                    crate::ui::windows::utility_title(ui, title);
                }
                ui.horizontal(|ui| body_heading(ui, title, detached));
            });
            output.textures_delta.clear();
            let count = output
                .shapes
                .iter()
                .filter(|shape| match &shape.shape {
                    Shape::Text(text) => text.galley.text().contains(title),
                    _ => false,
                })
                .count();
            assert_eq!(count, 1, "{title}, detached={detached}");
        }
    };
    let mut tasks = schedules(json!([{"id":"one","name":"Daily","trigger":{"type":"daily"}}]));
    check(&tasks, "Automations");
    tasks.edit(Some(tasks.tasks[0].clone()), &Deck::default());
    check(&tasks, "Edit automation");
    tasks.cancel();
    tasks.confirm = Some((Action::Run, tasks.tasks[0].clone()));
    check(&tasks, "Run now");
    assert!(tasks.tick(true).is_none());
}

fn panel(tasks: &mut Automations, trial: bool) -> HashSet<String> {
    let mut manager = sidebar::Manager::default();
    let mut deck = Deck::default();
    deck.online(1);
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(360., 650.))),
        ..RawInput::default()
    };
    let mut output = Context::default().run_ui(input, |ui| {
        manager.toolbar(ui, tasks, &deck, trial);
        assert!(manager.list(ui, tasks, &deck, trial).is_none());
    });
    output.textures_delta.clear();
    assert!(tasks.tick(true).is_none());
    output
        .shapes
        .into_iter()
        .filter_map(|s| match s.shape {
            Shape::Text(t) => Some(t.galley.text().to_owned()),
            _ => None,
        })
        .collect()
}

#[test]
fn trial_shows_only_saved_state_and_read_controls_even_for_pending_reviews() {
    let mut tasks = schedules(json!([
        {"id":"a","name":"Digest","trigger":{"type":"daily"},"enabled":true,
            "runtime":{"busy":true}},
        {"id":"b","name":"Report","trigger":{"type":"daily"},"enabled":false,
            "runtime":{"worker_review_available":true}}
    ]));
    let regular = panel(&mut tasks, false);
    let trial = panel(&mut tasks, true);
    for label in ["Schedules", "Run history", "Refresh", "Digest", "Report"] {
        assert!(trial.contains(label) && regular.contains(label), "{label}");
    }
    for label in [
        "New automation",
        "Edit",
        "Delete",
        "Pause",
        "Resume",
        "Run now",
        "Running",
        "Review category…",
    ] {
        assert!(regular.contains(label) && !trial.contains(label), "{label}");
    }
    assert!(trial.contains("Saved as enabled") && trial.contains("Saved as paused"));
    assert!(trial.iter().any(|s| s.contains("read-only")));
    assert!(trial.iter().any(|s| s.contains("outside the trial")));
}

#[test]
fn trial_empty_state_has_no_create_prompt() {
    let mut tasks = schedules(json!([]));
    let trial = panel(&mut tasks, true);
    assert!(trial.contains("No saved schedules in this profile."));
    assert!(!trial.contains("New automation"));
    assert!(!trial.iter().any(|s| s.contains("recurring task")));
}

#[test]
fn trial_refusal_is_correlated_and_does_not_repeat_the_request() {
    let mut tasks = schedules(json!([{"id":"a","enabled":true,"trigger":{"type":"daily"}}]));
    let mut deck = Deck::default();
    deck.online(1);
    tasks.confirm = Some((Action::Pause, tasks.tasks[0].clone()));
    let cmd = tasks.submit(&deck).unwrap();
    let mut response = json!({"type":"automation:error","action":"update",
        "request_id":"another","error":"trial_profile"});
    tasks.receive(&response);
    assert!(tasks.busy() && tasks.confirm.is_some());
    response["request_id"] = cmd["request_id"].clone();
    tasks.receive(&response);
    assert!(!tasks.busy() && tasks.confirm.is_none() && tasks.tasks[0].enabled);
    assert!(tasks.error.contains("read-only"));
    assert!(tasks.tick(true).is_none());
}

#[test]
fn filters_keep_saved_status_separate_from_the_kind_of_trigger() {
    use summary::Filter::*;
    let tasks = schedules(json!([
        {"id":"a","trigger":{"type":"weekdays"},"enabled":false,"runtime":{"busy":true}},
        {"id":"b","trigger":{"type":"webhook"},"enabled":true},
        {"id":"c","trigger":{"type":"cron"},"enabled":true},
        {"id":"d","trigger":{"type":"other"},"enabled":false}
    ]));
    let ids = |filter: summary::Filter| {
        tasks
            .tasks
            .iter()
            .filter(|t| filter.includes(t))
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(All), ["a", "b", "c", "d"]);
    assert_eq!(ids(Enabled), ["b", "c"]);
    assert_eq!(ids(Scheduled), ["a", "c"]);
    assert_eq!(ids(Events), ["b"]);
}

#[test]
fn a_filter_click_is_local_and_expires_with_the_connection() {
    let ctx = Context::default();
    let mut tasks = schedules(json!([
        {"id":"a","name":"Digest","trigger":{"type":"daily"},"enabled":false},
        {"id":"b","name":"Report","trigger":{"type":"webhook"},"enabled":true}
    ]));
    let mut deck = Deck::default();
    deck.online(1);
    let mut draw = |hit: Option<Pos2>, deck: &Deck, trial| {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(280., 680.))),
            ..Default::default()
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
        let mut out = ctx.run_ui(input, |ui| {
            let mut manager = sidebar::Manager::default();
            assert!(manager.list(ui, &mut tasks, deck, trial).is_none());
        });
        out.textures_delta.clear();
        assert!(tasks.tick(true).is_none() && !tasks.busy());
        assert!(tasks.confirm.is_none() && tasks.editor.is_none() && tasks.review.is_none());
        assert!(out.platform_output.commands.is_empty());
        out.shapes
            .into_iter()
            .filter_map(|clipped| match clipped.shape {
                Shape::Text(t) => Some((
                    t.galley.text().to_owned(),
                    t.visual_bounding_rect().center(),
                )),
                _ => None,
            })
            .collect::<std::collections::HashMap<_, _>>()
    };
    let first = draw(None, &deck, false);
    assert!(first.contains_key("Digest") && first.contains_key("Report"));
    draw(Some(first["Events (1)"]), &deck, false);
    let events = draw(None, &deck, false);
    assert!(!events.contains_key("Digest") && events.contains_key("Report"));
    let trial = draw(None, &deck, true);
    assert!(trial.contains_key("Digest") && !trial.contains_key("Edit"));
    deck.online(2);
    assert!(draw(None, &deck, false).contains_key("Digest"));
}

#[test]
fn history_summary_uses_only_actual_dated_rows_in_the_displayed_slice() {
    use crate::automations::Run;
    let now = 2_000_000.;
    let week = 7. * 86_400.;
    let row = |status: &str, finished| Run {
        task: "one".into(),
        status: status.into(),
        summary: String::new(),
        finished,
    };
    let runs = [
        row("ok", now),
        row("succeeded", now - week),
        row("cancelled", now - 300.),
        row("ok", now - week - 1.),
        row("ok", now + 300.),
        row("ok", 0.),
        row("error", f64::NAN),
    ];
    assert_eq!(
        summary::recent(&runs, now),
        "7 shown · Last 7 days in this list · 2 of 3 succeeded (67%)"
    );
    let old = summary::recent(&runs[3..], now);
    assert!(old.contains("4 shown") && !old.contains('%'));
}

#[test]
fn a_calendar_preview_never_arms_or_changes_a_paused_draft() {
    let mut tasks = schedules(json!([
        {"id":"a","name":"Digest","prompt":"What changed?","enabled":false,
         "trigger":{"type":"daily","time":"12:00"}}
    ]));
    let deck = Deck::default();
    tasks.edit(Some(tasks.tasks[0].clone()), &deck);
    let mut manager = sidebar::Manager::default();
    for frequency in ["daily", "weekly", "weekdays", "cron", "interval"] {
        let editor = tasks.editor.as_mut().unwrap();
        editor.fields.frequency = frequency.into();
        let before = editor.fields.clone();
        let display = crate::automations::calendar::preview(&before);
        let mut out =
            Context::default().run_ui(RawInput::default(), |ui| manager.editor(ui, editor));
        out.textures_delta.clear();
        assert!(editor.fields == before && !editor.enable);
        let preview = out.shapes.iter().find_map(|shape| match &shape.shape {
            Shape::Text(t) => t.galley.text().strip_prefix("Next local time · "),
            _ => None,
        });
        assert_eq!(preview, display.as_deref());
        if matches!(frequency, "cron" | "interval") {
            assert!(preview.is_none());
        }
        assert!(tasks.tick(true).is_none() && tasks.confirm.is_none());
    }
}

#[test]
fn event_and_latest_result_are_visible_without_credentials_or_schedule_controls() {
    let mut tasks = schedules(json!([]));
    let secret = "private-event-token";
    tasks.receive(&json!({"type":"automations","items":[{
        "id":"hook","name":"Event","prompt":"Summarize","enabled":true,
        "webhook_text_editable":true,"definition_revision":"a".repeat(64),
        "trigger":{"type":"webhook","token":secret},"schedule":secret
    }],"latest_results":{
        "hook":{"status":"failed","finished_at":1000.0,"summary":secret},
        "gone":{"status":"ok","finished_at":2000.0}
    }}));
    let mut deck = Deck::default();
    deck.online(1);
    deck.recovery.native = true;
    deck.automation_revision = true;
    let mut manager = sidebar::Manager::default();
    let mut draw = |tasks: &mut Automations| {
        let mut output = Context::default().run_ui(RawInput::default(), |ui| {
            if let Some(edit) = &mut tasks.editor {
                manager.editor(ui, edit);
            } else {
                assert!(manager.list(ui, tasks, &deck, false).is_none());
            }
        });
        output.textures_delta.clear();
        output
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let list = draw(&mut tasks);
    assert!(list.contains("Webhook") && list.contains("Last result · Failed"));
    assert!(list.contains("Edit instructions") && !list.contains("Run now"));
    assert!(!list.contains(secret));
    assert_eq!(tasks.latest.as_ref().unwrap().len(), 1);
    tasks.edit(Some(tasks.tasks[0].clone()), &deck);
    let edit = draw(&mut tasks);
    assert!(edit.contains("Event · Webhook") && edit.contains("stays enabled"));
    assert!(
        !edit.contains(secret) && !edit.contains("Skip missed runs") && !edit.contains("Schedule")
    );
    assert!(tasks.tick(true).is_none() && !tasks.busy());
}
