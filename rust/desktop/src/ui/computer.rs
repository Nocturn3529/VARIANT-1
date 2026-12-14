use super::*;
use crate::review::{Operation, Request};
use std::time::Instant;

fn show(
    ctx: &Context,
    request: &mut Request<Operation>,
    title: &str,
    manager: &mut sidebar::Manager,
) -> Option<bool> {
    let left = request
        .expires
        .saturating_duration_since(Instant::now())
        .as_secs();
    let mut answer = None;
    let modal = Modal::new(Id::unique(("desktop-review", request.id())))
        .frame(
            Frame::new()
                .fill(PANEL)
                .stroke((1., EDGE))
                .corner_radius(12.)
                .inner_margin(18),
        )
        .show(ctx, |ui| {
            let size = ctx.content_rect().size();
            ui.set_width((size.x - 72.).clamp(276., 536.));
            ui.horizontal_wrapped(|ui| {
                ui.heading("Review desktop action");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.weak(format!("{}:{:02} left", left / 60, left % 60));
                });
            });
            ui.add(Label::new(RichText::new(title).strong()).truncate());
            ui.separator();
            let op = &request.preview;
            let body = ScrollArea::vertical()
                .id_salt(("desktop-operation", request.id()))
                .max_height((size.y - 236.).clamp(70., 460.))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.strong(op.label);
                    ui.label(op.share);
                    for (label, value) in &op.rows {
                        ui.add_space(4.);
                        ui.weak(*label);
                        ui.add(Label::new(RichText::new(value).monospace()).wrap());
                    }
                    ui.add_space(5.);
                    ui.weak(format!(
                        "Kernel {}  ·  Project revision {}",
                        op.generation, op.revision
                    ));
                });
            let at_end = body.state.clamped_offset().y + body.inner_rect.height() + 1.
                >= body.content_size.y;
            let ready = request.ready();
            if at_end && !ctx.will_discard() {
                request.mark_viewed();
                if !ready {
                    ctx.request_repaint();
                }
            }
            ui.separator();
            ui.weak(if ready {
                "Approval applies to this action once."
            } else {
                "Scroll to the end to review the full action."
            });
            ui.add_space(5.);
            ui.horizontal_wrapped(|ui| {
                let decline = ui.button("Decline");
                manager.watch("Decline desktop action", &decline);
                if decline.clicked() {
                    answer = Some(false);
                }
                let approve = ui.add_enabled(
                    ready && ctx.input(|i| i.focused),
                    Button::new(RichText::new("Allow once").color(INK).strong()).fill(PAPER),
                );
                manager.watch("Allow desktop action", &approve);
                if approve.clicked() {
                    answer = Some(true);
                }
            });
        });
    if modal.should_close() {
        Some(false)
    } else {
        answer
    }
}

impl Desktop {
    pub(super) fn review_computer(&mut self, ctx: &Context) {
        let Some(request) = self.computer.pending.as_mut() else {
            return;
        };
        if let Some(approve) = show(ctx, request, self.deck.title(), &mut self.manager) {
            let cmd = self.computer.decide(&self.deck, approve, Instant::now());
            self.post(cmd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::computer_fixture;
    use serde_json::json;
    use std::collections::HashMap;

    fn frame(
        ctx: &Context,
        p: &mut Request<Operation>,
        size: Vec2,
        events: Vec<Event>,
        focused: bool,
    ) -> (HashMap<String, Rect>, Option<bool>) {
        let screen = Rect::from_min_size(Pos2::ZERO, size);
        let mut result = None;
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(screen),
                events,
                focused,
                ..Default::default()
            },
            |ui| {
                ui.disable();
                if let Some(choice) = show(
                    ui.ctx(),
                    p,
                    &"Review fixture ".repeat(30),
                    &mut sidebar::Manager::default(),
                ) {
                    assert!(result.replace(choice).is_none());
                }
            },
        );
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
        (labels, result)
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
    fn decisions_are_explicit_and_stay_on_screen_even_in_a_compact_window() {
        for (size, label, expected) in [
            (vec2(480., 400.), "Decline", false),
            (vec2(1280., 760.), "Allow once", true),
        ] {
            let (_, mut queue) = computer_fixture("list_windows", json!({"query":"Fixture 東京"}));
            let ctx = Context::default();
            desktop_style(&ctx);
            let p = queue.pending.as_mut().unwrap();
            for _ in 0..4 {
                assert_eq!(frame(&ctx, p, size, vec![], true).1, None);
            }
            let (buttons, result) = frame(&ctx, p, size, vec![], true);
            assert_eq!(result, None);
            for text in [
                "Review desktop action",
                "List open windows",
                r#""Fixture 東京""#,
                "Decline",
                "Allow once",
            ] {
                assert!(
                    buttons.contains_key(text),
                    "missing {text} at {size:?} {buttons:?}"
                );
            }
            assert!(p.ready());
            assert_eq!(
                frame(&ctx, p, size, click(buttons[label]), true).1,
                Some(expected)
            );
        }
    }

    #[test]
    fn long_input_needs_a_full_review_and_focus_before_approval() {
        let (_, mut queue) = computer_fixture("type_text", json!({"text":"x".repeat(3900)}));
        let p = queue.pending.as_mut().unwrap();
        let size = vec2(480., 400.);
        let ctx = Context::default();
        desktop_style(&ctx);
        for _ in 0..4 {
            frame(&ctx, p, size, vec![], true);
        }
        let (buttons, _) = frame(&ctx, p, size, vec![], true);
        assert!(!p.ready());
        assert_eq!(
            frame(&ctx, p, size, click(buttons["Allow once"]), true).1,
            None
        );
        let point = buttons["Application"].center();
        for _ in 0..90 {
            let events = vec![
                Event::PointerMoved(point),
                Event::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    phase: TouchPhase::Move,
                    source: MouseWheelSource::Wheel,
                    delta: vec2(0., -180.),
                    modifiers: Modifiers::NONE,
                },
            ];
            assert_eq!(frame(&ctx, p, size, events, true).1, None);
            if p.ready() {
                break;
            }
        }
        assert!(p.ready());
        let (buttons, _) = frame(&ctx, p, size, vec![], false);
        assert_eq!(
            frame(&ctx, p, size, click(buttons["Allow once"]), false).1,
            None
        );
        assert_eq!(
            frame(&ctx, p, size, click(buttons["Decline"]), true).1,
            Some(false)
        );
    }
}
