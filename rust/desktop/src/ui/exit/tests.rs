use super::review::Report;
use super::*;
use serde_json::json;
use uuid::Uuid;

#[test]
fn hidden_account_save_blocks_idle_exit_until_a_reply_or_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    let now = Instant::now();
    for success in [true, false] {
        let ctx = Context::default();
        let mut app = Desktop::surface(
            Config::fixture(tmp.path()),
            Link::disconnected(),
            logo(&ctx),
            false,
        );
        app.deck.online(1);
        let (mut panel, _) = crate::accounts::Accounts::open(now);
        let id = format!("native-accounts-{}", Uuid::new_v4());
        panel.stage = crate::accounts::Stage::SavingAccess {
            id: id.clone(),
            deadline: now + Duration::from_secs(15),
            next: Default::default(),
        };
        app.accounts = Some(panel);
        app.sync_accounts(&ctx, false);
        assert!(app.accounts.is_none());
        let risks = app.exit_risk();
        assert_eq!(risks.pending, 1);
        app.exit.state.begin(1, "", risks, Some(false), now);
        assert!(app.exit.state.report().is_some() && !app.exit.state.send_close());
        app.exit.state.cancel();
        let reply = |id: &str| {
            crate::accounts::parse(
                json!({"type":"credentials:access:saved","ok":true,"request_id":id}),
                now,
            )
        };
        app.settings_receipts.account_reply(
            &mut app.deck,
            reply(&format!("native-accounts-{}", Uuid::new_v4())),
            now,
        );
        assert_eq!(app.exit_risk().pending, 1);
        let later = now + Duration::from_secs(if success { 2 } else { 20 });
        app.settings_receipts
            .account_reply(&mut app.deck, reply(&id), later);
        assert_eq!(app.exit_risk().pending, 0);
        assert_eq!(app.deck.notice.contains("unconfirmed"), !success);
        app.deck.notice.clear();
        app.settings_receipts
            .account_reply(&mut app.deck, reply(&id), later);
        assert!(app.deck.notice.is_empty());
    }
}

#[test]
fn settings_reads_stay_idle_and_an_open_edit_survives_the_quit_check() {
    let mut settings = settings::Settings::default();
    let now = Instant::now();
    let (mut accounts, _) = crate::accounts::Accounts::open(now);
    let (voice, _) = crate::voice::Panel::open(&Deck::default(), now);
    settings.voice = Some(voice);
    let count = |s: &settings::Settings, a: &crate::accounts::Accounts| {
        let mut local = Local::default();
        local.count_settings(s, Some(a));
        local
    };
    assert_eq!(count(&settings, &accounts), Local::default());
    settings.voice.as_mut().unwrap().key.push_str("fixture");
    assert_eq!(count(&settings, &accounts).edits, 1);
    assert_eq!(settings.voice.as_ref().unwrap().key.as_str(), "fixture");
    accounts.stage = crate::accounts::Stage::SavingAccess {
        id: "fixture".into(),
        deadline: now,
        next: Default::default(),
    };
    assert_eq!(count(&settings, &accounts).pending, 1);
    settings.voice.as_mut().unwrap().key.clear();
    assert_eq!(count(&settings, &accounts).edits, 0);
}

#[test]
fn the_root_decision_keeps_all_choices_reachable_and_file_writes_block_quit() {
    for width in [320., 480., 1180.] {
        let ctx = Context::default();
        let mut local = Local {
            drafts: 0,
            edits: 1,
            files: 1,
            detached: 1,
            pending: 1,
            file_busy: false,
        };
        let mut main = Deck::default();
        main.chats.entry("here".into()).or_default().draft = "retain the input".into();
        local.count_chats(&main);
        assert_eq!(local.drafts, 1);
        let draw = |local: Local, pointer: Option<Pos2>| {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 400.))),
                ..Default::default()
            };
            if let Some(pos) = pointer {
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
            let mut choice = None;
            let mut out = ctx.run_ui(input, |ui| {
                choice = decision(
                    ui.ctx(),
                    local,
                    Some(Report::Counts([2; 8])),
                    &mut sidebar::Manager::default(),
                );
            });
            out.textures_delta.clear();
            let mut buttons = std::collections::HashMap::new();
            for shape in &out.shapes {
                if let Shape::Text(text) = &shape.shape {
                    let name = text.galley.text();
                    assert!(!name.contains("retain the input"));
                    if matches!(name, "Keep working" | "Minimize" | "Discard and quit") {
                        let pos = text.visual_bounding_rect().center();
                        assert!(shape.clip_rect.contains(pos) && pos.x < width && pos.y < 400.);
                        buttons.insert(name.to_owned(), pos);
                    }
                }
            }
            (buttons, choice)
        };
        let _ = draw(local, None);
        let _ = draw(local, None);
        for (label, expected) in [
            ("Keep working", Choice::Keep),
            ("Minimize", Choice::Minimize),
            ("Discard and quit", Choice::Quit),
        ] {
            let (labels, action) = draw(local, None);
            assert!(action.is_none());
            assert_eq!(draw(local, Some(labels[label])).1, Some(expected));
        }
        let busy = Local {
            file_busy: true,
            ..local
        };
        let (labels, _) = draw(busy, None);
        assert!(draw(busy, Some(labels["Discard and quit"])).1.is_none());
        assert_eq!(main.chats["here"].draft, "retain the input");
    }
}

fn begin(review: &mut Review, local: Local, now: Instant) -> Value {
    let request = review.begin(9, "here", local, Some(true), now).unwrap();
    let key = &request["request_id"];
    let parsed = Uuid::parse_str(key.as_str().unwrap()).unwrap();
    assert_eq!(parsed.get_version_num(), 4);
    assert_eq!(
        request,
        json!({"type":"desktop:exit:activity","request_id":parsed.to_string()})
    );
    assert!(review.checking());
    assert!(review.begin(9, "here", local, Some(true), now).is_none());
    json!({"type":RESULT,"request_id":key,"ok":true,"active_chats":0,"queued_inputs":0,
        "active_jobs":0,"processes":0,"terminals":0,"idle_kernels":0,"busy_kernels":0,"messaging_active":0})
}

#[test]
fn a_single_current_zero_snapshot_can_close_the_idle_app_once() {
    let mut state = Review::default();
    let now = Instant::now();
    let local = Local::default();
    state.advance(9, "here", local, now);
    assert!(!state.active());
    let reply = begin(&mut state, local, now);
    state.receive(&reply, now);
    assert!(!state.send_close());
    state.advance(9, "here", local, now);
    assert!(state.send_close());
    assert!(!state.send_close() && !state.wake());
}

#[test]
fn each_count_requires_explicit_quit_and_malformed_totals_are_unknown() {
    let now = Instant::now();
    let local = Local::default();
    for key in [
        "active_chats",
        "queued_inputs",
        "active_jobs",
        "processes",
        "terminals",
        "idle_kernels",
        "busy_kernels",
        "messaging_active",
    ] {
        for value in [
            json!(1),
            json!(null),
            json!("0"),
            json!(false),
            json!(-1),
            json!(0.0),
        ] {
            let mut state = Review::default();
            let mut reply = begin(&mut state, local, now);
            reply[key] = value.clone();
            state.receive(&reply, now);
            state.advance(9, "here", local, now);
            assert!(state.wake() && !state.wake() && !state.permitted());
            if value == 1 {
                assert!(matches!(state.report(), Some(Report::Counts(_))));
            } else {
                assert_eq!(state.report(), Some(Report::Missing));
            }
            state.confirm(local);
            assert!(state.send_close());
        }
    }
}

#[test]
fn missing_late_stale_or_unexpected_results_never_claim_the_app_is_idle() {
    let now = Instant::now();
    let local = Local::default();
    for reason in 0..10 {
        let mut state = Review::default();
        let mut reply = begin(&mut state, local, now);
        let mut epoch = 9;
        let mut viewer = "here";
        let mut then = now;
        match reason {
            0 => reply["ok"] = false.into(),
            1 => {
                reply.as_object_mut().unwrap().remove("queued_inputs");
            }
            2 => reply["extra"] = true.into(),
            3 => {
                state.failed();
            }
            4 => epoch = 10,
            5 => viewer = "another",
            6 => then += Duration::from_secs(3),
            7 => {
                state.receive(&reply, now);
            }
            8 => reply["type"] = "unexpected".into(),
            _ => reply["request_id"] = "another".into(),
        }
        state.receive(&reply, then);
        state.advance(epoch, viewer, local, then);
        if reason >= 8 {
            assert!(state.checking());
            state.advance(epoch, viewer, local, now + Duration::from_secs(3));
        }
        assert_eq!(state.report(), Some(Report::Missing), "{reason}");
        assert!(!state.send_close());
        state.cancel();
        state.receive(&reply, then);
        state.advance(9, "here", local, then);
        assert!(!state.active());
    }
}

#[test]
fn typing_or_changing_windows_while_waiting_retires_permission_to_auto_close() {
    let now = Instant::now();
    let empty = Local::default();
    let drafts = Local {
        drafts: 1,
        detached: 1,
        ..Default::default()
    };
    let mut state = Review::default();
    let old = begin(&mut state, empty, now);
    state.advance(9, "here", drafts, now);
    state.receive(&old, now);
    state.advance(9, "here", empty, now);
    assert!(!state.permitted() && state.report().is_some());
    state.cancel();
    let next = begin(&mut state, empty, now);
    assert_ne!(old["request_id"], next["request_id"]);
    state.receive(&old, now);
    state.advance(9, "here", empty, now);
    assert!(state.checking());
    state.receive(&next, now);
    state.advance(9, "here", empty, now);
    assert!(state.send_close());
    state.advance(9, "here", drafts, now);
    assert!(!state.permitted());
}

#[test]
fn draft_and_edit_risk_spans_the_current_chat_and_another_surface() {
    let mut main = Deck::default();
    main.chats.entry("other".into()).or_default().draft = "unsent".into();
    let mut other = Deck::default();
    other.chats.entry("detached".into()).or_default().draft = "here too".into();
    let mut local = Local::default();
    local.count_chats(&main);
    local.count_chats(&other);
    assert_eq!(local.drafts, 2);
    let now = Instant::now();
    for risk in [
        local,
        Local {
            edits: 1,
            ..Default::default()
        },
        Local {
            pending: 1,
            ..Default::default()
        },
        Local {
            files: 1,
            ..Default::default()
        },
    ] {
        let mut state = Review::default();
        let reply = begin(&mut state, risk, now);
        state.receive(&reply, now);
        state.advance(9, "here", Local::default(), now);
        assert!(!state.send_close());
        state.cancel();
        assert!(state.begin(9, "here", risk, Some(false), now).is_none());
        assert_eq!(state.report(), Some(Report::LocalOnly));
    }
    assert_eq!(main.chats["other"].draft, "unsent");
    assert_eq!(other.chats["detached"].draft, "here too");
}

#[test]
fn scripted_and_signal_exits_remain_direct_but_cannot_bypass_file_protections() {
    let now = Instant::now();
    let mut state = Review::default();
    let pending = Local {
        file_busy: true,
        ..Default::default()
    };
    let dirty = Local {
        files: 1,
        ..Default::default()
    };
    state.direct(pending);
    state.confirm(pending);
    assert!(!state.send_close() && state.finishing_file());
    state.advance(0, "", dirty, now);
    assert_eq!(state.report(), Some(Report::LocalOnly));
    state.confirm(pending);
    assert!(!state.send_close());
    state.confirm(dirty);
    assert!(state.send_close());
    state.direct(pending);
    state.advance(0, "", Local::default(), now);
    assert!(state.send_close());
    state.direct(Local {
        drafts: 1,
        pending: 1,
        ..Default::default()
    });
    assert!(state.send_close());
}

#[test]
fn older_hosts_use_only_local_protections_and_a_missing_native_connection_is_unknown() {
    let now = Instant::now();
    let mut state = Review::default();
    let empty = Local::default();
    assert!(state.begin(9, "here", empty, Some(false), now).is_none());
    assert!(state.send_close());
    for support in [None, Some(true)] {
        state.cancel();
        assert!(state.begin(0, "", empty, support, now).is_none());
        assert_eq!(state.report(), Some(Report::Missing));
        assert!(!state.send_close());
    }
}
