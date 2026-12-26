use super::super::tests::{reply, selected};
use super::*;
use crate::ui::settings::tests::render;

const PATH: &str = if cfg!(windows) {
    r"C:\Notes\東京 chat.md"
} else {
    "/tmp/Notes/東京 chat.md"
};

fn select(panel: &mut Panel, format: Format, path: &str) {
    let Stage::Choose(choice) = &mut panel.export.as_mut().unwrap().stage else {
        panic!("Expected a local export form");
    };
    choice.format = format;
    choice.path = Zeroizing::new(path.into());
}

fn reviewed(format: Format) -> (Deck, Panel, Instant) {
    let (mut d, mut p, now) = selected();
    d.context_export = true;
    assert!(p.act(&d, Action::Export, now).is_none());
    select(&mut p, format, PATH);
    assert!(p.decide(&d, Decision::Review, now).is_none());
    assert!(p.editing_export());
    (d, p, now)
}

fn settings(p: Panel) -> Settings {
    Settings {
        open: true,
        external: Some(Box::new(p)),
        ..Default::default()
    }
}

fn pending() -> (Deck, Settings, Value, Instant) {
    let (d, mut p, now) = reviewed(Format::Markdown);
    let cmd = p.decide(&d, Decision::Confirm, now).unwrap();
    let mut s = settings(p);
    assert!(s.take_export(&d, &cmd, now));
    (d, s, cmd, now)
}

fn success(cmd: &Value) -> Value {
    reply(
        cmd,
        json!({
            "view_id":"saved", "path":PATH, "format":"markdown", "bytes":245,
            "sha256":"ab".repeat(32), "source_count":4, "part_count":5, "omission_count":1,
            "omissions":[{"source_id":"cell:1","part":"source","reason":"retained source part unavailable"}],
            "omissions_truncated":false
        }),
    )
}

fn result(s: &Settings) -> &Outcome {
    assert!(!s.editing() && !s.saving());
    let Stage::Done(_, result) = &s.external.as_ref().unwrap().export.as_ref().unwrap().stage
    else {
        panic!("Expected final export status");
    };
    result
}

#[test]
fn requires_capability_and_selection_and_preserves_viewer_on_back() {
    let (mut d, mut p, now) = selected();
    p.act(&d, Action::Export, now);
    assert!(p.export.is_none());
    d.context_export = true;
    p.query = "saved filter".into();
    p.act(&d, Action::Export, now);
    assert!(p.decide(&d, Decision::Confirm, now).is_none());
    for path in [
        "",
        "result.md",
        " /tmp/view.md",
        "/tmp/view.md/.",
        "C:/folder/../view.md",
    ] {
        select(&mut p, Format::JsonLines, path);
        assert!(p.decide(&d, Decision::Review, now).is_none());
        assert!(p.decide(&d, Decision::Confirm, now).is_none());
    }
    select(&mut p, Format::JsonLines, PATH);
    assert!(p.decide(&d, Decision::Review, now).is_none());
    assert!(p.act(&d, Action::Review, now).is_none());
    assert!(p.act(&d, Action::Page(true), now).is_none());
    assert!(p.decide(&d, Decision::Back, now).is_none());
    assert!(p.decide(&d, Decision::Confirm, now).is_none());
    assert!(p.decide(&d, Decision::Back, now).is_none());
    assert!(p.export.is_none() && p.pending.is_none());
    assert_eq!(p.query, "saved filter");
    p.act(&d, Action::Back, now);
    p.act(&d, Action::Export, now);
    assert!(p.export.is_none());
}

#[test]
fn only_one_dispatch_of_the_exact_reviewed_fields() {
    for format in [Format::Markdown, Format::JsonLines] {
        let (d, mut p, now) = reviewed(format);
        let cmd = p.decide(&d, Decision::Confirm, now).unwrap();
        let key = cmd["request_id"].as_str().unwrap();
        let uuid = Uuid::parse_str(key).unwrap();
        assert_eq!(uuid.get_version_num(), 4);
        assert_eq!(uuid.to_string(), key);
        assert_eq!(
            cmd,
            json!({
                "type":"external-context:request","operation":"export","chat_id":"home",
                "request_id":key,"view_id":"saved","user_initiated":true,"overwrite":false,
                "path":PATH,"approved_path":PATH,"format":format.wire()
            })
        );
        assert!(p.decide(&d, Decision::Confirm, now).is_none());
        let mut s = settings(p);
        assert!(s.saving() && !s.editing());
        for (k, bad) in [
            ("request_id", json!("another")),
            ("chat_id", json!("other")),
            ("type", json!("chat")),
            ("view_id", json!("other")),
            ("operation", json!("refresh")),
            ("user_initiated", json!(1)),
            ("overwrite", json!(true)),
            ("format", json!("text")),
            ("child_id", json!("child")),
            ("approved_path", json!("different")),
            ("path", json!("changed")),
        ] {
            let mut changed = cmd.clone();
            changed[k] = bad;
            assert!(!s.take_export(&d, &changed, now));
        }
        let mut swapped = cmd.clone();
        swapped["path"] = json!(format!("{PATH}.txt"));
        swapped["approved_path"] = swapped["path"].clone();
        assert!(!s.take_export(&d, &swapped, now));
        assert!(!s.take_export(&d, &cmd, now + TIMEOUT));
        assert!(s.take_export(&d, &cmd, now));
        assert!(!s.take_export(&d, &cmd, now));
        let mut ok = success(&cmd);
        ok["result"]["format"] = cmd["format"].clone();
        s.external.as_mut().unwrap().receive(&ok, now);
        assert!(
            matches!(result(&s), Outcome::Saved(v) if v.omitted == 1 && v.parts == 5 && v.bytes == 245)
        );
        assert!(!s.take_export(&d, &cmd, now));
    }
}

#[test]
fn a_lost_owner_view_or_connection_retires_review_before_return() {
    for reason in 0..9 {
        let (mut d, p, now) = reviewed(Format::JsonLines);
        let mut s = settings(p);
        assert!(s.editing() && !s.saving());
        match reason {
            0 => d.active = "other".into(),
            1 => {
                d.online(9);
                assert!(!d.context_export);
            }
            2 => {
                d.offline();
                assert!(!d.context_export);
            }
            3 => d.context_export = false,
            4 => s.external.as_mut().unwrap().selected = None,
            5 => s.external.as_mut().unwrap().selected.as_mut().unwrap().id = "changed".into(),
            6 => d.chats.get_mut("home").unwrap().history_unavailable = true,
            7 => s.open = false,
            _ => (),
        }
        s.check_external(&mut d, reason != 8);
        assert!(s.external.is_none());
        d.active = "home".into();
        d.context_export = true;
        s.check_external(&mut d, true);
        assert!(s.external.is_none() && !s.take_export(&d, &json!({}), now));
    }
}

#[test]
fn window_transfer_ends_drafts_and_makes_an_interrupted_write_visible() {
    for state in ["detached", "elsewhere"] {
        for phase in 0..3 {
            let (mut d, mut p, now) = reviewed(Format::Markdown);
            if phase == 0 {
                p.decide(&d, Decision::Back, now);
            }
            let cmd = (phase == 2).then(|| p.decide(&d, Decision::Confirm, now).unwrap());
            let mut s = settings(p);
            if let Some(request) = &cmd {
                assert!(s.take_export(&d, request, now));
            }
            let event = |id, state| json!({"type":"chat:window:state","session_id":id,"state":state,"ok":true});
            s.context_window(&mut d, &event("other", state));
            assert!(s.external.is_some());
            s.context_window(&mut d, &event("home", state));
            s.context_window(&mut d, &event("home", "docked"));
            assert!(s.external.is_none());
            assert_eq!(d.notice, if phase == 2 { UNKNOWN } else { "" });
            if let Some(cmd) = &cmd {
                assert!(s.receive(&success(cmd)));
                assert!(!s.take_export(&d, cmd, now));
            }
        }
    }
}

#[test]
fn only_two_exact_refusals_are_known_and_neither_reuses_the_choice() {
    for code in [
        "context_export_exists",
        "context_export_refused",
        "context_export_unconfirmed",
        "context_request_invalid",
    ] {
        let (d, mut s, cmd, now) = pending();
        let mut frame = json!({"type":"external-context:result","request_id":cmd["request_id"],
            "operation":"export","chat_id":"home","ok":false,"error":{"code":code,"message":"untrusted"}});
        if code == "context_export_unconfirmed" {
            frame["outcome_unconfirmed"] = json!(true);
        }
        assert!(s.receive(&frame));
        match code {
            "context_export_exists" => assert!(matches!(result(&s), Outcome::Exists)),
            "context_export_refused" => assert!(matches!(result(&s), Outcome::Refused)),
            _ => assert!(matches!(result(&s), Outcome::Unknown)),
        }
        assert!(!s.take_export(&d, &cmd, now));
        let p = s.external.as_mut().unwrap();
        assert!(p.decide(&d, Decision::Confirm, now).is_none());
        assert!(p.decide(&d, Decision::Done, now).is_none());
        assert!(p.export.is_none());
    }
}

#[test]
fn malformed_lost_or_late_results_are_never_retried() {
    for (path, value) in [
        ("/type", json!("different")),
        ("/operation", json!("capture")),
        ("/chat_id", json!("elsewhere")),
        ("/ok", json!(1)),
        ("/result/format", json!("jsonl")),
        ("/result/view_id", json!("older")),
        ("/result/path", json!(format!("{PATH}.txt"))),
        ("/result/bytes", json!(0)),
        ("/result/sha256", json!("AB".repeat(32))),
        ("/result/source_count", json!(5)),
        ("/result/part_count", json!(u64::MAX)),
        ("/result/omission_count", json!(2)),
        ("/result/omissions_truncated", json!(true)),
        ("/result/omissions", json!([])),
        ("/result/omissions/0/part", json!("text")),
        ("/result/omissions/0/source_id", json!("")),
        ("/result/omissions/0/reason", json!("open this file")),
        ("uncertain", json!(true)),
        ("extra", Value::Null),
        ("late", Value::Null),
        ("failed", Value::Null),
    ] {
        let (d, mut s, cmd, now) = pending();
        let mut frame = success(&cmd);
        let p = s.external.as_mut().unwrap();
        let mut stale = frame.clone();
        stale["request_id"] = json!("different");
        p.receive(&stale, now);
        assert!(p.sending_export());
        match path {
            "uncertain" => frame["outcome_unconfirmed"] = value,
            "extra" => frame["error"] = value,
            "failed" => assert!(p.failed(&cmd)),
            "late" => p.receive(&frame, now + TIMEOUT),
            _ => *frame.pointer_mut(path).unwrap() = value,
        }
        p.receive(&frame, now);
        p.receive(&success(&cmd), now);
        assert!(matches!(result(&s), Outcome::Unknown), "{path}");
        assert!(!s.take_export(&d, &cmd, now));
    }
}

#[test]
fn empty_views_large_omissions_and_overflow_are_handled() {
    let (d, s, cmd, now) = pending();
    let mut export = s.external.unwrap().export.unwrap();
    let mut frame = success(&cmd);
    for count in [0u64, 100, 101] {
        export.view.total = count;
        export.view.counts = [count, 0, 0];
        let v = &mut frame["result"];
        v["source_count"] = count.into();
        v["part_count"] = 0.into();
        v["omission_count"] = count.into();
        v["omissions_truncated"] = (count > 100).into();
        v["omissions"] = (0..count.min(100))
            .map(|i| {
                json!({"source_id":format!("message:{i}"),
            "part":"result","reason":"retained source part unavailable"})
            })
            .collect();
        assert!(matches!(
            export.outcome(&frame, &d.active, now),
            Outcome::Saved(_)
        ));
        frame["result"]["omissions_truncated"] = (count <= 100).into();
        assert!(matches!(
            export.outcome(&frame, &d.active, now),
            Outcome::Unknown
        ));
    }
    export.view.total = u64::MAX;
    export.view.counts = [0, u64::MAX, 0];
    frame["result"]["source_count"] = u64::MAX.into();
    assert!(matches!(
        export.outcome(&frame, &d.active, now),
        Outcome::Unknown
    ));
}

#[test]
fn the_form_and_review_are_local_even_when_a_filter_is_set() {
    for (width, trial) in [(280., true), (590., false)] {
        let (mut d, mut p, now) = selected();
        p.query = "a filter".into();
        let ctx = Context::default();
        crate::ui::desktop_style(&ctx);
        let draw = |d: &Deck, p: &mut Panel, hit| {
            render(&ctx, hit, width, |ui| {
                p.draw(ui, d, trial, &mut sidebar::Manager::default(), now)
            })
        };
        let (screen, cmd) = draw(&d, &mut p, None);
        assert!(cmd.is_none() && !screen.contains_key("Export view…"));
        d.context_export = true;
        let (screen, cmd) = draw(&d, &mut p, None);
        assert!(cmd.is_none());
        assert!(draw(&d, &mut p, Some(screen["Export view…"])).1.is_none());
        select(&mut p, Format::Markdown, PATH);
        let (screen, cmd) = draw(&d, &mut p, None);
        assert!(cmd.is_none() && !screen.contains_key("Create file"));
        assert!(draw(&d, &mut p, Some(screen["Review export"])).1.is_none());
        for back in [true, false] {
            let (screen, cmd) = draw(&d, &mut p, None);
            assert!(cmd.is_none());
            for label in ["home", "saved", PATH, "Create a Markdown file?"] {
                assert!(screen.contains_key(label), "{label}");
            }
            assert_eq!(
                screen.contains_key("This writes a file outside the trial copy."),
                trial
            );
            let button = if back { "Back" } else { "Create file" };
            let (_, cmd) = draw(&d, &mut p, Some(screen[button]));
            if back {
                assert!(cmd.is_none());
                let (screen, _) = draw(&d, &mut p, None);
                assert!(draw(&d, &mut p, Some(screen["Review export"])).1.is_none());
            } else {
                let cmd = cmd.unwrap();
                assert_eq!(cmd["path"], PATH);
                assert!(cmd.get("query").is_none() && cmd.get("kind").is_none());
                let mut s = settings(p);
                assert!(s.take_export(&d, &cmd, now));
                s.external.as_mut().unwrap().receive(&success(&cmd), now);
                p = *s.external.unwrap();
            }
        }
        let (screen, cmd) = draw(&d, &mut p, None);
        assert!(cmd.is_none() && screen.contains_key("Markdown file created"));
        assert!(screen.contains_key(&"ab".repeat(32)));
        assert!(screen.contains_key("Back to view"));
        assert!(!screen.contains_key("Create file"));
    }
}

#[test]
fn timeout_without_a_reply_and_disconnect_never_rearm_export() {
    let (mut d, mut s, cmd, now) = pending();
    let ctx = Context::default();
    let frame = |s: &mut Settings, now| {
        render(&ctx, None, 320., |ui| {
            s.external
                .as_mut()
                .unwrap()
                .draw(ui, &d, false, &mut sidebar::Manager::default(), now)
        })
    };
    assert!(frame(&mut s, now).1.is_none());
    assert!(frame(&mut s, now + TIMEOUT).1.is_none());
    let (screen, _) = frame(&mut s, now + TIMEOUT);
    assert!(screen.contains_key(UNKNOWN) && screen.contains_key(PATH));
    assert!(s.receive(&success(&cmd)));
    assert!(matches!(result(&s), Outcome::Unknown));
    let (_, mut lost, pending, _) = pending();
    lost.discard_external(&mut d);
    lost.disconnect();
    assert_eq!(d.notice, UNKNOWN);
    assert!(!lost.saving() && !lost.take_export(&d, &pending, now));
    assert!(lost.receive(&success(&pending)) && lost.external.is_none());
}

#[test]
fn agent_export_review_binds_the_exact_chat_agent_view_and_destination() {
    let (mut d, mut p, now) = super::super::tests::agent_selected();
    d.context_export = true;
    p.act(&d, Action::Export, now);
    select(&mut p, Format::Markdown, PATH);
    assert!(p.decide(&d, Decision::Review, now).is_none());
    assert!(p.act(&d, Action::Source(None), now).is_none());
    let command = p.decide(&d, Decision::Confirm, now).unwrap();
    assert_eq!(command["child_id"], "agent");
    assert_eq!(command["chat_id"], "home");
    assert_eq!(command["view_id"], "saved");
    let mut s = settings(p);
    let mut other = command.clone();
    other["child_id"] = json!("other");
    assert!(!s.take_export(&d, &other, now));
    other.as_object_mut().unwrap().remove("child_id");
    assert!(!s.take_export(&d, &other, now));
    assert!(s.take_export(&d, &command, now));
    assert!(!s.take_export(&d, &command, now));
}
