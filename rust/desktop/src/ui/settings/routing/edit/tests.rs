use super::super::super::tests::render;
use super::*;

fn snapshot() -> Value {
    json!({"revision":"1".repeat(64),"profiles":["internal_json","internal_prose","vision"],
        "capabilities":{"automatic_retry":false,"automatic_reroute":false,"manual_offers":true,
            "auxiliary_dispatch":false,"confirmation_required":true},
        "config":{"enabled":false,"max_attempts":3,"max_wait_seconds":0.125,
           "fallback_routes":[{"mode":"local","provider":"local","model":"old","reasoning_enabled":false}],
           "auxiliary_routes":{"internal_prose":[]}}})
}

fn edit_data() -> Value {
    let mut result = snapshot();
    result["edit_id"] = json!("3".repeat(32));
    result["choices_truncated"] = json!(false);
    result["python_reapproval_required"] = json!(true);
    result["valid_ms"] = json!(300000);
    result["choices"] = json!([
        {"mode":"cloud","provider":"test","model":"first","reasoning_efforts":["low","high"],"reasoning_toggle":false},
        {"mode":"cloud","provider":"test","model":"second","reasoning_efforts":[],"reasoning_toggle":true}]);
    result
}

fn answer(request: &Value, result: Value) -> Value {
    json!({"type":"provider-recovery:result","operation":request["type"].as_str().unwrap().strip_prefix("provider-recovery:").unwrap(),
        "request_id":request["request_id"],"ok":true,"result":result})
}

fn opened(now: Instant, editable: bool) -> (Deck, Panel) {
    let mut deck = Deck::default();
    deck.online(2);
    deck.recovery.native = true;
    deck.provider_recovery_edit = editable;
    deck.active = "viewer".into();
    deck.chats.entry("viewer".into()).or_default().loaded = true;
    let (mut panel, request) = Panel::open(&deck, now);
    panel.receive(&answer(&request, snapshot()), now);
    (deck, panel)
}

fn editing(now: Instant) -> Panel {
    let (_, mut panel) = opened(now, true);
    assert!(!panel.editing() && !panel.saving());
    let start = panel.begin_edit(now).unwrap();
    assert_eq!(
        start,
        json!({"type":"provider-recovery:edit","request_id":start["request_id"]})
    );
    assert!(Uuid::parse_str(start["request_id"].as_str().unwrap()).is_ok());
    assert!(panel.begin_edit(now).is_none());
    panel.receive(&answer(&start, edit_data()), now);
    assert!(panel.draft.is_some());
    assert!(panel.editing() && !panel.saving());
    panel
}

fn submitting(now: Instant) -> (Panel, Value) {
    let mut panel = editing(now);
    let draft = panel.draft.as_mut().unwrap();
    draft.limits(true, 1);
    draft.wait = "60".into();
    draft.reviewing = draft.proposal();
    let request = panel.confirm(now).unwrap();
    assert!(panel.draft.is_none() && panel.confirm(now).is_none());
    assert!(!panel.editing() && panel.saving());
    (panel, request)
}

fn saved(request: &Value) -> Value {
    let mut result = snapshot();
    result["config"] = request["config"].clone();
    result["config"]["max_wait_seconds"] = json!(60.0);
    result["edit_id"] = request["edit_id"].clone();
    result["previous_revision"] = request["expected_revision"].clone();
    result["revision"] = json!("2".repeat(64));
    result["status"] = json!("saved");
    result["python_reapproval_required"] = json!(true);
    answer(request, result)
}

#[test]
fn draft_rejects_unverifiable_choices_and_proofs() {
    let valid = edit_data();
    let now = Instant::now();
    for (field, value) in [
        ("python_reapproval_required", json!(false)),
        ("choices_truncated", json!(1)),
        ("valid_ms", json!(300001)),
        ("edit_id", json!("A".repeat(32))),
        ("revision", json!("a".repeat(63))),
        ("extra", Value::Null),
        (
            "choices",
            Value::Array(vec![valid["choices"][0].clone(); 2049]),
        ),
        ("choices", json!([valid["choices"][0], valid["choices"][0]])),
    ] {
        let mut bad = valid.clone();
        bad[field] = value;
        assert!(Draft::read(&bad, now).is_none(), "{field}");
    }
    for (field, value) in [
        ("mode", json!("local")),
        ("reasoning_toggle", Value::Null),
        ("reasoning_efforts", json!(["a", "a"])),
        ("reasoning_efforts", json!(["#".repeat(33)])),
        ("provider", json!("sk-synthetic")),
        ("model", json!("model\u{ad}id")),
        ("account_id", json!("synthetic")),
    ] {
        let mut bad = valid.clone();
        bad["choices"][0][field] = value;
        assert!(Draft::read(&bad, now).is_none(), "{field}");
    }
}

#[test]
fn reorder_preserves_existing_routes_and_only_offered_settings_can_be_added() {
    let now = Instant::now();
    let mut d = Draft::read(&edit_data(), now).unwrap();
    assert!(d.proposal().is_none() && d.candidate().is_none());
    d.selected = Some(0);
    d.reasoning = Reasoning::Toggle(true);
    assert!(d.candidate().is_none());
    d.reasoning = Reasoning::Effort(1);
    d.add();
    d.selected = Some(0);
    assert!(d.candidate().is_none());
    d.selected = Some(1);
    d.reasoning = Reasoning::Effort(0);
    assert!(d.candidate().is_none());
    d.reasoning = Reasoning::Toggle(false);
    d.add();
    d.change(0, Some(2));
    let draft = d.proposal().unwrap();
    assert_eq!(
        draft["fallback_routes"],
        json!([
        {"mode":"cloud","provider":"test","model":"first","reasoning_effort":"high"},
        {"mode":"cloud","provider":"test","model":"second","reasoning_enabled":false},
        snapshot()["config"]["fallback_routes"][0]])
    );
    assert_eq!(draft["auxiliary_routes"], json!({"internal_prose":[]}));
    d.chain = Chain::Vision;
    d.selected = Some(0);
    d.add();
    assert_eq!(
        d.rows()[0],
        json!({"provider":"test","model":"first","mode":"cloud"})
    );
    d.change(0, None);
    assert_eq!(d.proposal().unwrap(), draft);
    d.chain = Chain::Prose;
    d.selected = Some(0);
    d.add();
    d.change(0, None);
    assert_eq!(d.proposal().unwrap(), draft);
    d.current["auxiliary_routes"]["vision"] = json!([snapshot()["config"]["fallback_routes"][0]]);
    assert!(d.proposal().is_none());
}

#[test]
fn wait_and_attempt_bounds_preserve_fractions_and_reject_rounded_or_unchanged_values() {
    let mut d = Draft::read(&edit_data(), Instant::now()).unwrap();
    for wait in [
        "0.1250",
        "",
        "NaN",
        "-1",
        "600.1",
        "0.12500000000000000000001",
        "1e-999",
    ] {
        d.wait = wait.into();
        assert!(d.proposal().is_none(), "{wait}");
    }
    d.wait = "0.375".into();
    assert_eq!(d.proposal().unwrap()["max_wait_seconds"], 0.375);
    d.limits(true, 13);
    assert!(d.proposal().is_none());
    d.limits(true, 0);
    assert!(d.proposal().is_none());
    d.limits(true, 12);
    assert!(d.proposal().is_some());
}

#[test]
fn edit_is_gated_by_the_current_main_profile_and_refresh_retires_the_review() {
    let now = Instant::now();
    let (_, mut old) = opened(now, false);
    assert!(old.begin_edit(now).is_none());
    let (mut deck, mut panel) = opened(now, true);
    assert!(panel.current(&deck));
    let start = panel.begin_edit(now).unwrap();
    let mut stray = answer(&start, edit_data());
    stray["request_id"] = json!("another");
    panel.receive(&stray, now);
    assert!(panel.pending.is_some() && panel.draft.is_none());
    panel.receive(&answer(&start, edit_data()), now);
    let fresh = panel.request(now);
    assert!(panel.draft.is_none() && panel.confirm(now).is_none());
    assert_ne!(fresh["request_id"], start["request_id"]);
    panel.receive(&answer(&start, edit_data()), now);
    assert!(panel.draft.is_none() && panel.pending.is_some());
    deck.active = "other".into();
    assert!(!panel.current(&deck));
    deck.active = "viewer".into();
    deck.provider_recovery_edit = false;
    assert!(!panel.current(&deck));
    deck.online(3);
    assert!(!panel.current(&deck));
}

#[test]
fn approval_needs_an_unchanged_review_and_expires_from_the_edit_request() {
    let now = Instant::now();
    for case in 0..4 {
        let mut panel = editing(now);
        let d = panel.draft.as_mut().unwrap();
        if case != 0 {
            d.limits(true, 2);
        }
        if case != 1 {
            d.reviewing = d.proposal();
        }
        if case == 2 {
            d.limits(true, 3);
        }
        let when = if case == 3 { now + LIFETIME } else { now };
        assert!(panel.confirm(when).is_none());
        assert!(panel.draft.is_none() && panel.pending.is_none());
    }
}

#[test]
fn only_exact_save_receipts_enable_a_fresh_edit() {
    let now = Instant::now();
    let (mut panel, cmd) = submitting(now);
    let mut expected = snapshot()["config"].clone();
    expected["enabled"] = json!(true);
    expected["max_attempts"] = json!(1);
    expected["max_wait_seconds"] = json!(60);
    assert_eq!(
        cmd,
        json!({"type":"provider-recovery:confirm","approved":true,"request_id":cmd["request_id"],
        "expected_revision":"1".repeat(64),"edit_id":"3".repeat(32),"config":expected})
    );
    panel.receive(&saved(&cmd), now);
    assert!(panel.policy.as_ref().unwrap().enabled && panel.note.starts_with("Saved"));
    assert!(panel.note.contains("You choose") && !panel.note.contains("Python"));
    assert!(!panel.saving() && !panel.editing());
    assert!(panel.confirm(now).is_none() && panel.begin_edit(now).is_some());
    for (field, value) in [
        ("edit_id", json!("4".repeat(32))),
        ("revision", json!("1".repeat(64))),
        ("status", json!("declined")),
        ("previous_revision", json!("4".repeat(64))),
        ("python_reapproval_required", json!(false)),
        ("config", snapshot()["config"].clone()),
    ] {
        let (mut panel, cmd) = submitting(now);
        let mut receipt = saved(&cmd);
        receipt["result"][field] = value;
        panel.receive(&receipt, now);
        assert!(panel.policy.is_none() && panel.begin_edit(now).is_none());
        assert_eq!(panel.note, UNCERTAIN);
        panel.receive(&saved(&cmd), now);
        assert!(panel.policy.is_none());
    }
}

#[test]
fn only_explicit_refusals_are_known_and_lost_saves_never_replay() {
    let now = Instant::now();
    for code in [
        "revision_conflict",
        "invalid_routing_setting",
        "routing_setting_failed",
        "lost",
        "late",
    ] {
        let (mut panel, cmd) = submitting(now);
        match code {
            "lost" => assert!(panel.failed(&cmd)),
            "late" => panel.receive(&saved(&cmd), now + WAIT),
            _ => panel.receive(
                &json!({"type":"provider-recovery:result","request_id":cmd["request_id"],
                "operation":"confirm","ok":false,"error":{"code":code,"message":"private text"}}),
                now,
            ),
        }
        assert_eq!(
            panel.note == UNCERTAIN,
            !matches!(code, "revision_conflict" | "invalid_routing_setting")
        );
        assert!(!panel.note.contains("private text"));
        assert!(
            panel.pending.is_none()
                && panel.confirm(now).is_none()
                && panel.begin_edit(now).is_none()
        );
    }
}

#[test]
fn review_is_a_separate_local_step_with_explicit_save_and_discard() {
    let now = Instant::now();
    let ctx = Context::default();
    let mut panel = editing(now);
    panel.draft.as_mut().unwrap().search = "test".into();
    let draw = |p: &mut Panel, hit: Option<Pos2>| {
        render(&ctx, hit, 600., |ui| {
            p.draw(ui, &mut sidebar::Manager::default(), now)
        })
    };
    let (labels, cmd) = draw(&mut panel, None);
    assert!(cmd.is_none() && !labels.contains_key("Save changes"));
    let hit = labels["Suggest backup models after eligible failures"];
    assert!(draw(&mut panel, Some(hit)).1.is_none());
    let (labels, _) = draw(&mut panel, None);
    assert!(draw(&mut panel, Some(labels["Review changes"])).1.is_none());
    let (labels, cmd) = draw(&mut panel, None);
    assert!(
        cmd.is_none() && labels.contains_key("Unconfigured") && labels.contains_key("Empty list")
    );
    assert!(draw(&mut panel, Some(labels["Back"])).1.is_none());
    let (labels, _) = draw(&mut panel, None);
    assert!(draw(&mut panel, Some(labels["Discard"])).1.is_none());
    assert!(panel.draft.is_none());
}

#[test]
fn manual_routes_are_host_scoped_and_only_approved_once_reviewed() {
    let now = Instant::now();
    let mut data = edit_data();
    data["explicit_providers"] = json!(["local", "test"]);
    let mut d = Draft::read(&data, now).unwrap();
    d.manual_provider = "unoffered".into();
    d.manual_model = "manual".into();
    assert!(d.manual_candidate().is_none());
    d.manual_provider = "local".into();
    for bad in ["../file", "/tmp/example", "https://invalid", "sk-key"] {
        d.manual_model = bad.into();
        assert!(d.manual_candidate().is_none());
    }
    d.manual_model = "manual.gguf".into();
    d.add_manual();
    assert_eq!(d.rows()[1]["mode"], "local");
    d.manual_provider = "test".into();
    d.manual_model = "org/model-2".into();
    d.add_manual();
    assert_eq!(d.rows()[2]["provider"], "test");
    d.reviewing = d.proposal();
    let (cmd, _) = d.approve("manual", now).unwrap();
    assert_eq!(cmd["allow_explicit"], true);
}
