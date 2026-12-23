use super::*;
use crate::review::tests::pending;
use std::collections::HashMap;

#[test]
fn wrapping_keeps_every_byte_and_diff_color_across_utf8_and_long_lines() {
    let text = format!(
        "--- /old\n+++ /new\n-{}\r\n+{}\n",
        "Ω\t東京".repeat(180),
        "b".repeat(135_000)
    );
    for width in [244., 870., 100_000.] {
        let rows = lines(&text, width, |_| 8.);
        let mut actual = String::new();
        let mut prefix = b' ';
        for row in rows {
            if row.continuation {
                assert_eq!(prefix, row.prefix);
            }
            prefix = row.prefix;
            actual.push_str(&text[row.start..row.end]);
        }
        assert_eq!(actual, text.replace('\n', ""));
    }
}

fn frame(
    ctx: &Context,
    view: &mut View,
    p: &mut Request,
    size: Vec2,
    events: Vec<Event>,
) -> (HashMap<String, Rect>, Option<bool>) {
    let screen = Rect::from_min_size(Pos2::ZERO, size);
    let input = RawInput {
        screen_rect: Some(screen),
        events,
        ..Default::default()
    };
    let mut decision = None;
    let mut output = ctx.run_ui(input, |ui| {
        ui.disable();
        if let Some(answer) = view.show(
            ui.ctx(),
            p,
            &"Long chat title ".repeat(12),
            &mut sidebar::Manager::default(),
        ) {
            assert!(decision.replace(answer).is_none());
        }
    });
    output.textures_delta.clear();
    let mut labels = HashMap::new();
    for s in output.shapes {
        if let Shape::Text(text) = s.shape {
            let rect = text.visual_bounding_rect();
            if screen.contains_rect(rect) && s.clip_rect.contains(rect.center()) {
                labels.insert(text.galley.text().into(), rect);
            }
        }
    }
    (labels, decision)
}

fn click(rect: Rect) -> Vec<Event> {
    let pos = rect.center();
    let mut events = vec![Event::PointerMoved(pos)];
    for pressed in [true, false] {
        events.push(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    events
}

#[test]
fn decisions_fit_the_window_and_require_the_end_of_every_file() {
    for size in [vec2(480., 400.), vec2(1250., 790.)] {
        let (_, mut reviews) = pending();
        let ctx = Context::default();
        desktop_style(&ctx);
        let mut view = View::default();
        let p = reviews.pending.as_mut().unwrap();
        p.preview.cwd.push_str(&"/project".repeat(26));
        p.preview.files[0].path.push_str(&"/project".repeat(26));
        let mut run = |p: &mut Request, events| frame(&ctx, &mut view, p, size, events);
        for _ in 0..3 {
            run(p, vec![]);
        }
        let (buttons, result) = run(p, vec![]);
        assert_eq!(result, None);
        for label in [
            "Review file changes",
            "Previous",
            "Next file",
            "Decline",
            "Apply once",
        ] {
            assert!(
                buttons.contains_key(label),
                "{label} at {size:?}: {buttons:?}"
            );
        }
        assert!(buttons["Next file"].right() < buttons["Decline"].left());
        assert!(!p.ready());
        assert!(run(p, click(buttons["Apply once"])).1.is_none());
        assert!(run(p, click(buttons["Next file"])).1.is_none());
        assert_eq!(p.index, 1);
        for _ in 0..3 {
            run(p, vec![]);
        }
        if size.y < 500. {
            assert!(!p.ready());
            let (buttons, _) = run(p, vec![]);
            assert_eq!(run(p, click(buttons["Decline"])).1, Some(false));
        } else {
            assert!(p.ready());
            let (buttons, _) = run(p, vec![]);
            assert_eq!(run(p, click(buttons["Apply once"])).1, Some(true));
        }
    }
}

#[test]
fn long_file_stays_pending_until_the_last_rows_are_exposed() {
    let (_, mut reviews) = pending();
    let ctx = Context::default();
    desktop_style(&ctx);
    let mut view = View::default();
    let p = reviews.pending.as_mut().unwrap();
    p.index = 1;
    p.mark_viewed();
    p.index = 0;
    p.preview.files[0]
        .diff
        .push_str(&"+a very long addition\n".repeat(70));
    let mut run = |p: &mut Request, events| frame(&ctx, &mut view, p, vec2(480., 400.), events);
    for _ in 0..3 {
        run(p, vec![]);
    }
    let (buttons, decision) = run(p, vec![]);
    assert_eq!(decision, None);
    assert!(!p.ready());
    assert_eq!(run(p, click(buttons["Apply once"])).1, None);
    let position = buttons["-before"].center();
    for _ in 0..32 {
        let (_, decision) = run(
            p,
            vec![
                Event::PointerMoved(position),
                Event::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    phase: TouchPhase::Move,
                    source: MouseWheelSource::Wheel,
                    delta: vec2(0., -100.),
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        assert_eq!(decision, None);
        if p.ready() {
            break;
        }
    }
    assert!(p.ready());
    assert_eq!(run(p, click(buttons["Apply once"])).1, Some(true));
}
