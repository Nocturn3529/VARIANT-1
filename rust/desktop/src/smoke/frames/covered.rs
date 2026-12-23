use super::*;
use eframe::egui::{
    Event, Modifiers, PointerButton, RawInput, ViewportCommand, ViewportEvent, ViewportId,
};

fn window(minimized: Option<bool>, occluded: Option<bool>) -> RawInput {
    let mut input = RawInput::default();
    let view = input.viewports.get_mut(&ViewportId::ROOT).unwrap();
    view.minimized = minimized;
    view.occluded = occluded;
    view.focused = Some(false);
    input.focused = false;
    input
}

#[test]
fn covered_smoke_keeps_the_click_for_the_next_painted_frame() {
    let ctx = Context::default();
    let mut frames = Frames::default();
    let mut center = None;
    let mut initial = ctx.run_ui(RawInput::default(), |ui| {
        frames.ui(ui.ctx());
        center = Some(ui.button("Review reply").rect.center());
    });
    initial.textures_delta.clear();
    let pos = center.unwrap();
    let saved = frames.ui;
    let mut input = window(Some(false), Some(true));
    input.events.push(Event::PointerMoved(pos));
    for pressed in [true, false] {
        input.events.push(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    assert_eq!(input.viewport().visible(), Some(false));
    let hidden = ctx.run_logic(&input, |ctx| frames.logic(ctx));
    assert_eq!(frames.ui, saved);
    assert_eq!(frames.logic, 1);
    assert_eq!(
        hidden
            .viewport_commands
            .get(&ViewportId::ROOT)
            .map(Vec::as_slice),
        Some([ViewportCommand::RequestPaintWhileHidden].as_slice())
    );
    assert_eq!(hidden.viewport_commands.len(), 1);
    let mut accepted = 0;
    let mut output = ctx.run_ui(input.clone(), |ui| {
        frames.logic(ui.ctx());
        frames.ui(ui.ctx());
        if ui.button("Review reply").clicked() {
            accepted += 1;
        }
    });
    output.textures_delta.clear();
    assert!(frames.ui > saved);
    assert_eq!(accepted, 1);
    input.events.clear();
    let mut output = ctx.run_ui(input, |ui| assert!(!ui.button("Review reply").clicked()));
    output.textures_delta.clear();
}

#[test]
fn a_covered_root_can_request_each_frame_only_at_the_smoke_interval() {
    let ctx = Context::default();
    let input = window(Some(false), Some(true));
    let mut paint = Covered::default();
    let start = Instant::now();
    for (ms, expected) in [
        (0, true),
        (1, false),
        (44, false),
        (45, true),
        (46, false),
        (90, true),
    ] {
        let out = ctx.run_logic(&input, |ctx| {
            paint.poll_at(ctx, start + Duration::from_millis(ms))
        });
        assert_eq!(!out.viewport_commands.is_empty(), expected);
    }
    let mut other = input.clone();
    other.viewport_id = ViewportId::from_hash_of("detached");
    other
        .viewports
        .insert(other.viewport_id, input.viewport().clone());
    let id = other.viewport_id;
    let mut out = ctx.run_ui(other, |ui| {
        assert_eq!(ui.ctx().viewport_id(), id);
        paint.poll_at(ui.ctx(), start + Duration::from_millis(180));
    });
    out.textures_delta.clear();
    assert!(out.viewport_output.values().all(|v| {
        !v.commands
            .contains(&ViewportCommand::RequestPaintWhileHidden)
    }));
}

#[test]
fn no_commands_when_visible_minimized_closing_or_unknown() {
    for input in [
        window(Some(false), Some(false)),
        window(None, None),
        window(Some(true), Some(false)),
        window(Some(true), Some(true)),
        window(Some(false), None),
        {
            let mut input = window(Some(false), Some(true));
            input
                .viewports
                .get_mut(&ViewportId::ROOT)
                .unwrap()
                .events
                .push(ViewportEvent::Close);
            input
        },
    ] {
        let ctx = Context::default();
        let mut frames = Frames::default();
        let result = ctx.run_logic(&input, |ctx| frames.logic(ctx));
        assert!(result.viewport_commands.is_empty());
    }
}
