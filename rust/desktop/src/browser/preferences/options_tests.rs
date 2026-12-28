use super::*;
use options::{Editor, Mode};

fn inventory(cmd: &Value) -> Value {
    let mut reply = catalog(cmd, true);
    let modes = json!(["managed", "personal", "cdp", "cloud"]);
    let fields: Vec<_> = [
        "headed",
        "record_sessions",
        "dialog_policy",
        "command_timeout_s",
        "click_timeout_s",
        "navigation_timeout_s",
        "cdp_url",
        "cloud_provider",
        "project_id",
        "allow_private_urls",
        "executable_path",
    ]
    .into_iter()
    .map(|key| json!({"key":key,"modes":modes}))
    .collect();
    reply["catalog"] = json!({"modes":modes,"fields":fields,"external_confirmation_required":true,
        "agent_evaluation":false,"headed_available":true,"headless_available":true,"local_only":false,
        "cloud_providers":[{"id":"browserbase","credential_service":"browser"},
            {"id":"browser-use","credential_service":"browser"},{"id":"firecrawl","credential_service":"browser"}]});
    reply["options"] = json!({"version":1,"chat_id":"a","scope":"d".repeat(64),"revision":0,"copies_verified":true,
        "copies":[{"mode":"personal","browser_id":"browserA","profile_id":"copy1","record_sessions":true,"headed":false}],
        "saved":{"mode":"managed","command_timeout_s":17,"headed":false}});
    reply
}

fn draft() -> Box<Editor> {
    Editor::read(&inventory(&json!({})), "a").unwrap()
}

fn configured(waiting: bool) -> (Preferences, Deck, Instant) {
    let now = Instant::now();
    let mut p = Preferences::default();
    let d = if waiting { turn() } else { ready() };
    let req = if waiting {
        assert!(p.receive(&d, &prompt(), now).is_none());
        p.waiting_options(&d, now).unwrap()
    } else {
        p.refresh(&d, now).unwrap()
    };
    assert_eq!(req["profile_chat_id"], "a");
    let read = p.receive(&d, &inventory(&req), now);
    if waiting {
        assert!(read.is_none());
    } else {
        let mut status = managed("selection_required", &read.unwrap());
        status["revision"] = 0.into();
        p.receive(&d, &status, now);
    }
    assert!(p.can_configure(&d));
    let editor = p.options.as_mut().unwrap();
    editor.reset();
    editor.draft.mode = Mode::Cdp;
    editor.draft.endpoint = "http://localhost:9222".into();
    (p, d, now)
}

fn review(p: &mut Preferences) {
    let edit = p.options.as_mut().unwrap();
    edit.review = Some(edit.selection().unwrap());
}

#[test]
fn only_viewed_chat_and_complete_supported_host_capabilities_enable_choices() {
    let mut msg = inventory(&json!({}));
    assert!(Editor::read(&msg, "b").is_none());
    for (key, bad) in [
        (
            "copies",
            json!([{"mode":"personal","browser_id":"unsafe","profile_id":"../path"}]),
        ),
        ("scope", json!("stale")),
        ("revision", json!(-1)),
    ] {
        let mut changed = msg.clone();
        changed["options"][key] = bad;
        assert!(Editor::read(&changed, "a").is_none());
    }
    msg["catalog"]["local_only"] = true.into();
    msg["options"]["copies_verified"] = false.into();
    msg["catalog"]["headless_available"] = false.into();
    let edit = Editor::read(&msg, "a").unwrap();
    assert!(!edit.supports(Mode::Cloud) && !edit.supports(Mode::Personal));
    assert!(edit.selection().is_err());
    msg["catalog"]["managed_only"] = true.into();
    assert!(Editor::read(&msg, "a").is_none());
}

#[test]
fn per_mode_fields_do_not_carry_an_endpoint_or_recording_to_another_browser() {
    let mut e = draft();
    assert_eq!(e.draft.seconds, [17, 4, 30]);
    e.draft.accept = true;
    e.draft.recording = true;
    e.draft.engine = Some("Chromium");
    e.draft.private = true;
    e.draft.seconds = [1, 300, 30];
    let managed = e.selection().unwrap();
    assert_eq!(
        managed["executable_path"],
        "/Applications/Chromium.app/Contents/MacOS/Chromium"
    );
    assert_eq!(managed["record_sessions"], true);
    assert_eq!(managed["dialog_policy"], "auto_accept");
    assert_eq!(managed["click_timeout_s"], 300);
    e.draft.seconds[1] = 301;
    assert!(e.selection().is_err());
    e.draft.seconds[1] = 4;
    e.draft.mode = Mode::Cdp;
    for bad in [
        "https://example.invalid",
        "http://localhost:0",
        "http://user@localhost:9222",
        "http://localhost:9/?token=yes",
        "ws://localhost/x#y",
        "file:///temp",
        "http://localhost:9/\n",
    ] {
        e.draft.endpoint = bad.into();
        assert!(e.selection().is_err());
    }
    for address in [
        "ws://[::1]:9222/devtools/browser/synthetic",
        "http://127.0.0.1:9222",
    ] {
        e.draft.endpoint = address.into();
        let cdp = e.selection().unwrap();
        assert_eq!(cdp["cdp_url"], address);
        assert!(cdp.get("executable_path").is_none() && cdp.get("record_sessions").is_none());
        assert!(options::public(&cdp).get("cdp_url").is_none());
    }
    e.draft.mode = Mode::Cloud;
    e.draft.provider = "browserbase";
    assert!(e.selection().is_err());
    e.draft.project = "sk-not-a-project".into();
    assert!(e.selection().is_err());
    e.draft.project = "project_1".into();
    assert_eq!(e.selection().unwrap()["project_id"], "project_1");
    for provider in ["browser-use", "firecrawl"] {
        e.draft.provider = provider;
        let cloud = e.selection().unwrap();
        assert_eq!(cloud["cloud_provider"], provider);
        assert!(cloud.get("cdp_url").is_none() && cloud.get("project_id").is_none());
    }
    e.draft.mode = Mode::Personal;
    assert!(e.selection().is_err());
    e.draft.profile = Some(0);
    assert_eq!(e.selection().unwrap(), e.copies[0]);
    e.close();
    assert!(!e.open && e.draft.endpoint.is_empty() && e.draft.project.is_empty());
    assert_eq!(e.draft.seconds, [17, 4, 30]);
}

#[test]
fn cancellation_edits_turn_changes_and_chat_switches_invalidate_review() {
    for reason in ["not-reviewed", "cancel", "edit", "turn", "switch", "expire"] {
        let (mut p, mut d, mut now) = configured(reason == "expire");
        if reason != "not-reviewed" {
            review(&mut p);
        }
        match reason {
            "cancel" => p.cancel_managed(),
            "edit" => p.options.as_mut().unwrap().draft.endpoint = "http://localhost:8444".into(),
            "turn" => d = turn(),
            "switch" => d.active = "other".into(),
            "expire" => now += Duration::from_secs(130),
            _ => {}
        }
        assert!(p.confirm_options(&d, now).is_none());
    }
}

fn receipt(cmd: &Value) -> Value {
    let mut result = saved(cmd);
    result["selection"] = options::public(&cmd["selection"]);
    result["approved_for_process"] = true.into();
    result["reviewed_sha256"] = options::digest(&cmd["selection"]).into();
    result
}

#[test]
fn scoped_review_requires_matching_private_target_and_a_separate_retry() {
    for variant in [
        "correct",
        "wrong-address",
        "wrong-state",
        "unapproved",
        "stale-revision",
    ] {
        let (mut p, d, now) = configured(true);
        review(&mut p);
        let cmd = p.confirm_options(&d, now).unwrap();
        assert_eq!(cmd["scope"], "chat");
        assert_eq!(cmd["review_scope"], "d".repeat(64));
        assert_eq!(cmd["operation_id"], "op");
        assert_eq!(cmd["expected_revision"], 0);
        assert_eq!(cmd["selection"]["cdp_url"], "http://localhost:9222");
        assert_eq!(cmd["confirmed"], true);
        assert!(cmd.get("allow_next_trace").is_none());
        assert!(p.confirm_options(&d, now).is_none());
        let mut result = receipt(&cmd);
        if variant == "wrong-address" {
            let mut other = cmd.clone();
            other["selection"]["cdp_url"] = "http://localhost:9999".into();
            result = receipt(&other);
        }
        if variant == "unapproved" {
            result["approved_for_process"] = false.into();
        }
        if variant == "stale-revision" {
            result["revision"] = 0.into();
        }
        let read = p.receive(&d, &result, now);
        assert!(p.decide(&d, Action::Retry, now).is_none());
        if let Some(read) = read {
            assert_eq!(read["type"], "browser:state:get");
            let mut state = updated(&read);
            state["selection"] = result["selection"].clone();
            state["approved_for_process"] = (variant != "wrong-state").into();
            assert!(p.receive(&d, &state, now).is_none());
        }
        let retry = p.decide(&d, Action::Retry, now);
        assert_eq!(retry.is_some(), variant == "correct");
        if let Some(retry) = retry {
            assert_eq!(retry["operation_id"], "op");
            assert_eq!(retry["action"], "retry");
        }
    }
}

#[test]
fn idle_review_reloads_settings_and_state_after_exact_receipt() {
    let (mut p, d, now) = configured(false);
    review(&mut p);
    let cmd = p.confirm_options(&d, now).unwrap();
    assert!(cmd.get("operation_id").is_none());
    let result = receipt(&cmd);
    let read = p.receive(&d, &result, now).unwrap();
    assert_eq!(read["type"], "browser:settings:get");
    let mut next = inventory(&read);
    next["options"]["revision"] = 1.into();
    next["options"]["saved"] = result["selection"].clone();
    let state = p.receive(&d, &next, now).unwrap();
    let mut view = managed("idle", &state);
    view["selection"] = result["selection"].clone();
    view["approved_for_process"] = true.into();
    assert!(p.receive(&d, &view, now).is_none());
    assert!(p.can_configure(&d));
    assert!(p.options.as_ref().unwrap().draft.endpoint.is_empty());
    assert_eq!(
        p.current.as_ref().unwrap().selection.label,
        "Existing browser (CDP)"
    );
}
