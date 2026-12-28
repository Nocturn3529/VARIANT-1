use super::*;
use crate::deck::attachments::File;
use serde_json::json;

pub(super) fn fixture(ctx: &Context, path: &std::path::Path) -> Desktop {
    let mut app = Desktop::surface(
        Config::fixture(path),
        Link::disconnected(),
        logo(ctx),
        false,
    );
    app.deck.recovery.native = true;
    app.deck.online(1);
    app.deck.mention_owner = true;
    app.deck
        .ingest(json!({"type":"chat:sessions","active_id":"a","items":[{"id":"a"},{"id":"b"}]}));
    app.deck.ingest(json!({"type":"chat:session","inline_attachments":true,"draft_mentions":true,"session":{"id":"a","messages":[],"model_route":{}}}));
    assert!(app.deck.ready());
    app
}

fn key(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

fn click_at(pos: Pos2) -> Vec<Event> {
    let button = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    vec![Event::PointerMoved(pos), button(true), button(false)]
}

fn render(app: &mut Desktop, ctx: &Context, events: Vec<Event>) {
    let rect = Rect::from_min_size(Pos2::ZERO, vec2(630., 500.));
    let mut frame = ctx.run_ui(
        RawInput {
            screen_rect: Some(rect),
            events,
            ..Default::default()
        },
        |ui| {
            let chips = if app.deck.current().unwrap().files.is_empty() {
                0.
            } else {
                56.
            };
            let bounds = app.composer_bounds(ui, rect, 600., chips);
            app.turn_strip(ui, bounds, bounds.top() - 10.);
            app.render_composer(ui, bounds, chips);
        },
    );
    frame.textures_delta.clear();
}

#[test]
fn first_model_welcome_is_centered_in_the_window_at_both_workspace_sizes() {
    for size in [vec2(760., 520.), vec2(1470., 838.)] {
        let ctx = Context::default();
        desktop_style(&ctx);
        let tmp = tempfile::tempdir().unwrap();
        let mut app = fixture(&ctx, tmp.path());
        let screen = Rect::from_min_size(Pos2::ZERO, size);
        app.open_model_onboarding(&ctx);
        let mut dialog = None;
        for _ in 0..3 {
            let mut frame = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| app.picker(ui),
            );
            frame.textures_delta.clear();
            dialog = frame.shapes.iter().find_map(|s| match &s.shape {
                Shape::Rect(rect)
                    if rect.rect.width() > 460.
                        && rect.rect.width() < 490.
                        && rect.rect.height() > 370. =>
                {
                    Some(rect.rect)
                }
                _ => None,
            });
        }
        let rect = dialog.expect("visible welcome dialog");
        assert!(screen.contains_rect(rect));
        assert!(rect.center().distance(screen.center()) <= 1.);
    }
}

#[test]
fn no_model_opens_setup_on_click_or_enter_and_preserves_the_whole_draft() {
    for enter in [false, true] {
        let ctx = Context::default();
        let tmp = tempfile::tempdir().unwrap();
        let mut app = fixture(&ctx, tmp.path());
        let chat = app.deck.chats.get_mut("a").unwrap();
        chat.draft = "Keep 東京".into();
        chat.files
            .add(vec![
                File::from_bytes("hello.txt", b"one".to_vec()).unwrap(),
            ])
            .unwrap();
        render(&mut app, &ctx, vec![]);
        let events = if enter {
            suggestions::set_cursor(&ctx, "a", 7);
            vec![key(Key::Enter)]
        } else {
            click_at(app.send.center())
        };
        render(&mut app, &ctx, events);
        assert!(app.menu && !app.settings.open);
        let chat = app.deck.current().unwrap();
        assert!(chat.pending.is_none());
        assert_eq!(chat.draft, "Keep 東京");
        assert_eq!(chat.files.items().len(), 1);
        assert!(chat.notice.is_empty());
    }
}

#[test]
fn bare_goal_opens_the_existing_goal_editor_without_starting_a_turn() {
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = fixture(&ctx, tmp.path());
    sync_controls(&mut app);
    app.deck.chats.get_mut("a").unwrap().draft = "/goal".into();
    render(&mut app, &ctx, vec![]);
    suggestions::set_cursor(&ctx, "a", 5);
    render(&mut app, &ctx, vec![key(Key::Enter)]);
    assert!(app.showing_control(turns::Control::Goal));
    let chat = &app.deck.chats["a"];
    assert!(chat.pending.is_none() && !chat.goals.waiting());
    assert!(!app.menu && !app.settings.open);
}

#[test]
fn message_tools_and_context_open_above_their_controls_without_moving_the_draft() {
    let tmp = tempfile::tempdir().unwrap();
    for kind in ["attach", "usage"] {
        let ctx = Context::default();
        let mut app = fixture(&ctx, tmp.path());
        app.deck.chats.get_mut("a").unwrap().draft = "stay here".into();
        render(&mut app, &ctx, vec![]);
        let bounds = app.composer;
        let id = Id::unique((kind, &app.deck.active, app.deck.epoch));
        let trigger = ctx.read_response(id).unwrap();
        let popup = Popup::default_response_id(&trigger);
        render(&mut app, &ctx, click_at(trigger.rect.center()));
        render(&mut app, &ctx, vec![]);
        render(&mut app, &ctx, vec![]);
        assert!(Popup::is_id_open(&ctx, popup), "{kind}");
        let rect = ctx.memory(|m| m.area_rect(popup)).unwrap();
        assert!(rect.bottom() <= trigger.rect.top() + 1., "{kind} {rect:?}");
        assert_eq!(app.composer, bounds);
        assert!(!app.footer_ui.blocking());
        assert_eq!(app.deck.chats["a"].draft, "stay here");
        assert!(app.deck.chats["a"].pending.is_none());
    }
}

#[test]
fn continue_setup_opens_the_picker_without_sending() {
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = fixture(&ctx, tmp.path());
    app.deck.chats.get_mut("a").unwrap().draft = "keep this".into();
    render(&mut app, &ctx, vec![]);
    let pos = app.model.center();
    render(&mut app, &ctx, click_at(pos));
    assert!(app.menu && !app.settings.open);
    assert_eq!(app.deck.chats["a"].draft, "keep this");
    assert!(app.deck.chats["a"].pending.is_none());
}

#[test]
fn goal_and_status_are_local_routes_even_without_a_model() {
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = fixture(&ctx, tmp.path());
    for (draft, setup) in [
        (" /SySTem-status ", false),
        ("/remember sample", false),
        ("/goal read notes", false),
        ("/system-status-other", true),
        ("hello", true),
    ] {
        app.deck.chats.get_mut("a").unwrap().draft = draft.into();
        assert_eq!(app.draft_needs_setup(), setup, "{draft}");
    }
}

#[test]
fn completion_accepts_enter_or_tab_without_posting_and_escape_dismisses_suggestions() {
    for (prefix, key_press, expected) in [
        ("/g", Key::Enter, "/goal "),
        ("/sy", Key::Tab, "/system-status"),
    ] {
        let ctx = Context::default();
        let tmp = tempfile::tempdir().unwrap();
        let mut app = fixture(&ctx, tmp.path());
        app.deck.chats.get_mut("a").unwrap().draft = prefix.into();
        render(&mut app, &ctx, vec![]);
        suggestions::set_cursor(&ctx, "a", prefix.len());
        render(&mut app, &ctx, vec![]);
        assert!(app.dismiss_composer(&ctx));
        assert_eq!(app.deck.current().unwrap().draft, prefix);
        assert!(!app.dismiss_composer(&ctx));
        app.deck.chats.get_mut("a").unwrap().draft.clear();
        render(&mut app, &ctx, vec![]);
        app.deck.chats.get_mut("a").unwrap().draft = prefix.into();
        suggestions::set_cursor(&ctx, "a", prefix.len());
        render(&mut app, &ctx, vec![key(key_press)]);
        let chat = app.deck.current().unwrap();
        assert_eq!(chat.draft, expected);
        assert!(chat.pending.is_none() && !app.settings.open);
    }
}

#[test]
fn tab_completion_keeps_the_draft_focused_for_the_next_keystroke() {
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = fixture(&ctx, tmp.path());
    app.deck.chats.get_mut("a").unwrap().draft = "/g".into();
    render(&mut app, &ctx, vec![]);
    suggestions::set_cursor(&ctx, "a", 2);
    render(&mut app, &ctx, vec![]);
    render(&mut app, &ctx, vec![key(Key::Tab)]);
    assert!(ctx.memory(|m| m.has_focus(Id::unique(("draft", "a")))));
    render(&mut app, &ctx, vec![Event::Text("review".into())]);
    let chat = app.deck.current().unwrap();
    assert_eq!(chat.draft, "/goal review");
    assert!(chat.pending.is_none() && !app.settings.open);
}

#[test]
fn composer_grows_with_wrapped_and_multiline_text_then_shrinks_without_losing_drafts() {
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = fixture(&ctx, tmp.path());
    render(&mut app, &ctx, vec![]);
    let initial = app.composer;
    assert_eq!(initial.height(), 108.);
    for draft in [
        "one\ntwo\nthree\nfour".to_owned(),
        "long word ".repeat(40),
        "東京".repeat(1000),
    ] {
        app.deck.chats.get_mut("a").unwrap().draft = draft.clone();
        render(&mut app, &ctx, vec![]);
        assert!(app.composer.height() > initial.height());
        assert!(app.composer.height() <= 70. + 500. * 0.18);
        assert_eq!(app.composer.bottom(), initial.bottom());
        assert_eq!(app.deck.chats["a"].draft, draft);
        assert!(!app.dismiss_composer(&ctx));
    }
    app.deck.chats.get_mut("a").unwrap().draft.clear();
    render(&mut app, &ctx, vec![]);
    assert_eq!(app.composer, initial);
}

#[test]
fn clicking_a_suggestion_keeps_typing_at_the_completed_cursor() {
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = fixture(&ctx, tmp.path());
    app.deck.chats.get_mut("a").unwrap().draft = "/g".into();
    render(&mut app, &ctx, vec![]);
    suggestions::set_cursor(&ctx, "a", 2);
    // Let the one-row suggestion area finish its initial sizing pass.
    render(&mut app, &ctx, vec![]);
    render(&mut app, &ctx, vec![]);
    let area = ctx
        .memory(|m| m.area_rect(Id::unique(("suggestions", "a"))))
        .unwrap();
    render(&mut app, &ctx, click_at(area.left_center() + vec2(25., 0.)));
    assert_eq!(app.deck.chats["a"].draft, "/goal ");
    assert!(ctx.memory(|m| m.has_focus(Id::unique(("draft", "a")))));
    render(&mut app, &ctx, vec![Event::Text("review".into())]);
    assert_eq!(app.deck.chats["a"].draft, "/goal review");
    assert!(app.deck.chats["a"].pending.is_none() && !app.settings.open);
}

#[test]
fn keyboard_removal_keeps_the_first_chip_and_preview_tracks_bytes_not_filename() {
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = fixture(&ctx, tmp.path());
    let make = |name, &color: &[u8; 3]| {
        let mut png = vec![];
        PngEncoder::new(&mut png)
            .write_image(&color, 1, 1, ExtendedColorType::Rgb8)
            .unwrap();
        File::from_bytes(name, png).unwrap()
    };
    let chat = app.deck.chats.get_mut("a").unwrap();
    chat.files
        .add(vec![
            make("one.png", &[0, 255, 0]),
            make("one-2.png", &[255, 0, 0]),
        ])
        .unwrap();
    let thumbnails: Vec<_> = chat
        .files
        .items()
        .iter()
        .map(|file| file.thumbnail.as_ref().unwrap().texture(&ctx).id())
        .collect();
    assert_ne!(thumbnails[0], thumbnails[1]);
    render(&mut app, &ctx, vec![]);
    suggestions::set_cursor(&ctx, "a", 0);
    render(&mut app, &ctx, vec![key(Key::Backspace)]);
    let files = app.deck.current().unwrap().files.items();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].chip.name, "one.png");
    assert_eq!(files[0].kind(), "PNG");
    assert_eq!(
        files[0].thumbnail.as_ref().unwrap().texture(&ctx).id(),
        thumbnails[0]
    );
}

#[test]
fn follow_up_choice_is_scoped_to_a_single_run_and_posted_only_on_submit() {
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = fixture(&ctx, tmp.path());
    start_turn(&mut app);
    let deck = &mut app.deck;
    let delivery = &mut app.compose.delivery;
    delivery.bind(deck);
    delivery.queued = true;
    deck.chats.get_mut("a").unwrap().draft = "later".into();
    delivery.bind(deck);
    let command = deck.turn_action(delivery.action()).unwrap();
    assert_eq!(command["delivery"], "follow_up");
    assert_eq!(command["text"], "later");
    assert!(deck.turn_action(delivery.action()).is_none());
    deck.active = "b".into();
    delivery.bind(deck);
    assert!(!delivery.queued);
    deck.active = "a".into();
    delivery.bind(deck);
    assert!(matches!(delivery.action(), Action::Steer));
    delivery.queued = true;
    deck.epoch += 1;
    delivery.bind(deck);
    assert!(!delivery.queued);
}

#[cfg(feature = "smoke")]
#[test]
fn delivery_click_focuses_the_draft_before_the_next_text_event() {
    use crate::deck::turns::Pause;
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = fixture(&ctx, tmp.path());
    start_turn(&mut app);
    app.deck.chats.get_mut("a").unwrap().controls.pause = Pause::Pausing;
    for (name, queued, send) in [
        ("Queue", true, "Queue follow-up"),
        ("Steer", false, "Send steering message"),
    ] {
        app.deck.chats.get_mut("a").unwrap().draft.clear();
        app.manager.targets.clear();
        render(&mut app, &ctx, vec![]);
        let pos = app.manager.targets[name];
        render(&mut app, &ctx, click_at(pos));
        assert_eq!(app.compose.delivery.queued, queued);
        assert!(ctx.memory(|m| m.has_focus(Id::unique(("draft", "a")))));
        render(&mut app, &ctx, vec![Event::Text("next message".into())]);
        app.manager.targets.clear();
        render(&mut app, &ctx, vec![]);
        let chat = app.deck.current().unwrap();
        assert_eq!(chat.draft, "next message");
        assert!(chat.controls.ready() && chat.controls.items.is_empty());
        assert!(app.manager.targets.contains_key(send));
        assert!(!app.compose.delivery.focus_draft);
    }
}

#[test]
fn only_the_foreground_new_chat_acknowledgement_claims_the_composer() {
    let tmp = tempfile::tempdir().unwrap();
    for foreground in [true, false] {
        let ctx = Context::default();
        let mut app = fixture(&ctx, tmp.path());
        let request = app.deck.navigate(None).unwrap();
        let key = request["request_id"].as_str().unwrap();
        app.compose.new_chat = Some((app.deck.epoch, key.to_owned()));
        let id = Id::unique(("draft", "new"));
        let frame = |request: &str| {
            json!({
                "type":"chat:session","navigation":{"request_id":request,"effective_id":"new"},
                "session":{"id":"new","messages":[]}
            })
        };
        let mut output = ctx.run_ui(
            RawInput {
                focused: foreground,
                ..Default::default()
            },
            |_| {
                app.receive_chat_frame(&ctx, frame("late"));
                assert!(!ctx.memory(|m| m.has_focus(id)));
                app.receive_chat_frame(&ctx, frame(key));
                assert_eq!(app.deck.active, "new");
                assert_eq!(ctx.memory(|m| m.has_focus(id)), foreground);
                assert!(app.compose.new_chat.is_none());
            },
        );
        output.textures_delta.clear();
    }
}

fn sync_controls(app: &mut Desktop) {
    let deck = &mut app.deck;
    deck.bind_origin("attach_demo");
    let queries = deck.refresh_control_state();
    let q = &queries[0];
    deck.ingest(json!({"type":"chat:execution","request_id":q["request_id"],"session_id":"a","observed_run_id":"","observed_admission_id":"","ticket_id":q["ticket_id"],"submission":{"status":"","ticket_id":q["ticket_id"]},"queue":{"type":"chat:queue_snapshot","schema":"variant1.input-queue.v1","session_id":"a","revision":0,"items":[]}}));
    deck.ingest(json!({"type":"goal:current","request_id":queries[1]["request_id"],"session_id":"a","operation":"current","result":{"goal":null}}));
}

fn start_turn(app: &mut Desktop) {
    sync_controls(app);
    let deck = &mut app.deck;
    deck.chats.get_mut("a").unwrap().draft = "first".into();
    let first = deck.submit().unwrap();
    deck.ingest(json!({"type":"start","session_id":"a","ticket_id":first["ticket_id"],"run_id":"r","admission_id":"m"}));
}

fn modified(key: Key, modifiers: Modifiers, repeat: bool) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat,
        modifiers,
    }
}

#[test]
fn shift_enter_edits_instead_of_completing_sending_or_queueing() {
    for (draft, waiting) in [("plain text", false), ("/g", false), ("later", true)] {
        let ctx = Context::default();
        let tmp = tempfile::tempdir().unwrap();
        let mut app = fixture(&ctx, tmp.path());
        if waiting {
            start_turn(&mut app);
        }
        app.deck.chats.get_mut("a").unwrap().draft = draft.into();
        render(&mut app, &ctx, vec![]);
        app.compose.delivery.queued = waiting;
        suggestions::set_cursor(&ctx, "a", draft.chars().count());
        render(&mut app, &ctx, vec![]);
        render(
            &mut app,
            &ctx,
            vec![modified(Key::Enter, Modifiers::SHIFT, false)],
        );
        let chat = app.deck.current().unwrap();
        assert_eq!(chat.draft, format!("{draft}\n"));
        assert!(!app.settings.open && chat.notice.is_empty());
        assert_eq!(chat.pending.is_some(), waiting);
        assert!(chat.controls.items.is_empty());
    }
}

#[test]
fn repeat_or_modified_press_cannot_trigger_plain_composer_actions() {
    for (key, modifiers, repeat) in [
        (Key::Enter, Modifiers::NONE, true),
        (Key::Enter, Modifiers::ALT, false),
        (Key::Enter, Modifiers::SHIFT | Modifiers::ALT, false),
        (Key::ArrowUp, Modifiers::SHIFT, false),
        (Key::ArrowDown, Modifiers::ALT, false),
        (Key::Tab, Modifiers::SHIFT, false),
        (Key::Backspace, Modifiers::ALT, false),
    ] {
        let mut input = InputState::default();
        input.events.push(modified(key, modifiers, repeat));
        assert!(!plain_key(&mut input, key));
        assert_eq!(input.events.is_empty(), repeat);
        if key == Key::Enter && modifiers.shift {
            assert!(newline_shortcut(&input).is_none());
        }
    }
}

#[test]
fn toolbar_keeps_distinct_hit_targets_across_sidebar_and_dock_widths() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = Context::default();
    desktop_style(&ctx);
    let mut app = fixture(&ctx, tmp.path());
    app.deck.chats.get_mut("a").unwrap().draft = "Hold this draft".into();
    for w in [230., 274., 320., 374., 440., 520., 650., 760.] {
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(w + 32., 420.));
        let mut keycap = None;
        // read_response uses the previous frame's hit rectangles. Let the new size settle.
        for _ in 0..2 {
            let mut frame = ctx.run_ui(
                RawInput {
                    screen_rect: Some(rect),
                    ..Default::default()
                },
                |ui| {
                    let bounds = app.composer_bounds(ui, rect, w, 0.);
                    keycap = Some(ui.make_persistent_id("composer commands"));
                    app.render_composer(ui, bounds, 0.);
                },
            );
            frame.textures_delta.clear();
        }
        let control = |kind| {
            ctx.read_response(Id::unique((kind, &app.deck.active, app.deck.epoch)))
                .unwrap()
                .rect
        };
        let mut controls = vec![control("attach"), app.model, control("usage")];
        if w >= 520. {
            controls.push(ctx.read_response(keycap.unwrap()).unwrap().rect);
        }
        #[cfg(target_os = "macos")]
        controls.push(
            ctx.read_response(Id::unique(("dictate", &app.deck.active)))
                .unwrap()
                .rect,
        );
        controls.push(app.send);
        assert!(controls.iter().all(|r| app.composer.contains_rect(*r)));
        assert!(
            controls.windows(2).all(|r| r[0].right() <= r[1].left()),
            "{w}: {controls:?}"
        );
    }
    assert_eq!(app.deck.current().unwrap().draft, "Hold this draft");
}

#[test]
fn composer_shortcut_opens_the_same_palette_without_posting_the_draft() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = Context::default();
    let mut app = fixture(&ctx, tmp.path());
    app.deck.chats.get_mut("a").unwrap().draft = "Work in progress".into();
    render(&mut app, &ctx, vec![]);
    let mut id = None;
    let mut frame = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(630., 500.))),
            ..Default::default()
        },
        |ui| {
            id = Some(ui.make_persistent_id("composer commands"));
            app.render_composer(ui, app.composer, 0.);
        },
    );
    frame.textures_delta.clear();
    let pos = ctx.read_response(id.unwrap()).unwrap().rect.center();
    render(&mut app, &ctx, click_at(pos));
    assert!(app.commands.is_some());
    let chat = app.deck.current().unwrap();
    assert!(chat.pending.is_none() && chat.draft == "Work in progress");
}

#[cfg(feature = "smoke")]
#[test]
fn detached_and_split_delivery_controls_remain_separate_and_clickable_when_narrow() {
    let tmp = tempfile::tempdir().unwrap();
    for w in [309., 348., 420., 540., 713.] {
        let ctx = Context::default();
        desktop_style(&ctx);
        let mut app = fixture(&ctx, tmp.path());
        app.pinned = true;
        start_turn(&mut app);
        app.deck.chats.get_mut("a").unwrap().draft = "Keep the draft".into();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(w + 32., 375.));
        let draw = |app: &mut Desktop, events| {
            app.manager.targets.clear();
            let mut frame = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let bounds = app.composer_bounds(ui, screen, w, 0.);
                    app.turn_strip(ui, bounds, bounds.top() - 8.);
                    app.render_composer(ui, bounds, 0.);
                },
            );
            frame.textures_delta.clear();
            for clip in frame.shapes {
                if let Shape::Text(t) = clip.shape
                    && matches!(
                        t.galley.text(),
                        "Next step" | "After reply" | "Queue" | "Steer" | "Pending 0"
                    )
                {
                    assert!(
                        clip.clip_rect
                            .expand(1.)
                            .contains_rect(t.visual_bounding_rect()),
                        "{} at {w}",
                        t.galley.text()
                    );
                }
            }
        };
        draw(&mut app, vec![]);
        draw(&mut app, vec![]);
        let targets = &app.manager.targets;
        let points = ["Pause", "Steer", "Queue", "Queue · 0"].map(|s| targets[s]);
        assert!(points.windows(2).all(|p| p[0].x + 24. < p[1].x));
        assert!(points.iter().all(|p| screen.contains(*p)));
        assert!(targets["Send steering message"].x + 32. < targets["Stop"].x);
        draw(&mut app, click_at(points[2]));
        assert!(app.compose.delivery.queued);
        draw(&mut app, vec![]);
        assert!(app.manager.targets.contains_key("Queue follow-up"));
        draw(&mut app, click_at(points[3]));
        assert_eq!(app.pinned_panel, Some(turns::Control::Queue));
        assert_eq!(app.deck.current().unwrap().draft, "Keep the draft");
        assert!(app.deck.current().unwrap().controls.ready());
    }
}
