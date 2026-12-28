use super::*;
use crate::accounts::{fixture, parse};
use std::cell::Cell;

const SAMPLE: &str = "synthetic-go-only";
const GO: &str = "opencode-go";
const ENDPOINT: &str = "https://opencode.ai/inference/go";

fn opened() -> Accounts {
    let now = Instant::now();
    let (mut panel, read) = Accounts::open(now);
    let mut frame = fixture::config(read["request_id"].as_str().unwrap(), false, false);
    fixture::key(&mut frame, GO, ENDPOINT);
    assert!(panel.receive(parse(frame, now).unwrap(), now).is_none());
    panel.stage = Stage::ManageKeys(GO);
    panel.review_key(Operation::Set, None, now);
    panel
}

fn key(panel: &mut Accounts) -> &mut Review {
    let Stage::ReviewKey(r) = &mut panel.stage else {
        panic!("Expected a key review")
    };
    r
}

fn click(pos: Pos2) -> Vec<Event> {
    let button = |pressed| Event::PointerButton {
        pos,
        pressed,
        button: PointerButton::Primary,
        modifiers: Modifiers::NONE,
    };
    vec![Event::PointerMoved(pos), button(true), button(false)]
}

fn frame(
    panel: &mut Accounts,
    ctx: &Context,
    events: Vec<Event>,
    calls: &Cell<usize>,
    clipboard: Result<&str, &'static str>,
) -> Pos2 {
    let mut output = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(270., 180.))),
            events,
            ..Default::default()
        },
        |ui| {
            forms::settings_style(ui, false);
            edit(ui, &mut sidebar::Manager::default(), key(panel), || {
                calls.set(calls.get() + 1);
                clipboard.map(|t| Zeroizing::new(t.to_owned()))
            });
        },
    );
    output.textures_delta.clear();
    assert!(output.platform_output.commands.is_empty());
    let mut button = None;
    for shape in output.shapes {
        if let Shape::Text(text) = shape.shape {
            assert!(!text.galley.text().contains(SAMPLE));
            if text.galley.text() == "Paste" {
                let bounds = text.visual_bounding_rect();
                assert!(shape.clip_rect.contains(bounds.center()));
                button = Some(bounds.center());
            }
        }
    }
    button.unwrap()
}

#[test]
fn go_paste_button_and_keyboard_target_only_the_masked_review_before_save() {
    for clicked in [false, true] {
        let ctx = Context::default();
        let mut panel = opened();
        let calls = Cell::new(0);
        let text = format!("  {SAMPLE}\r\n");
        let at = frame(&mut panel, &ctx, vec![], &calls, Err(EMPTY));
        assert!(ctx.memory(|m| m.focused().is_some()));
        assert_eq!(calls.get(), 0);
        let events = if clicked {
            click(at)
        } else {
            vec![Event::Paste(text.clone())]
        };
        frame(&mut panel, &ctx, events, &calls, Ok(&text));
        frame(&mut panel, &ctx, vec![], &calls, Err(EMPTY));
        assert_eq!(calls.get(), usize::from(clicked));
        assert!(key(&mut panel).ready() && key(&mut panel).nickname.is_empty());
        let write = panel.confirm_key(Instant::now()).unwrap();
        assert_eq!(write["provider"], GO);
        assert_eq!(write["base_url"], ENDPOINT);
        assert_eq!(write["operation"], "set");
        assert!(write["key"] == SAMPLE);
        assert!(panel.confirm_key(Instant::now()).is_none());
    }
}

#[test]
fn denied_or_invalid_paste_cannot_save_a_previous_value_or_splice_two_keys() {
    let long = "x".repeat(KEY_LIMIT + 1);
    for bad in [
        Err(EMPTY),
        Ok("   "),
        Ok("one\ntwo"),
        Ok("one,two"),
        Ok(long.as_str()),
    ] {
        let mut panel = opened();
        let ctx = Context::default();
        let calls = Cell::new(0);
        key(&mut panel).key.push_str(SAMPLE);
        let pos = frame(&mut panel, &ctx, vec![], &calls, Err(EMPTY));
        frame(&mut panel, &ctx, click(pos), &calls, bad);
        assert_eq!(calls.get(), 1);
        assert!(panel.confirm_key(Instant::now()).is_none());
        frame(&mut panel, &ctx, click(pos), &calls, Ok(SAMPLE));
        assert!(key(&mut panel).ready());
        assert!(panel.cancel(Instant::now()).is_none());
        assert!(panel.confirm_key(Instant::now()).is_none());
    }
}
