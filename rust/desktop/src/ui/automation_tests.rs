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
