use super::*;
use eframe::egui::{
    Context, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, ViewportCommand,
    ViewportId, vec2,
};
use std::sync::atomic::{AtomicUsize, Ordering};

const PRIVATE: &str = "Missing or invalid application directory /private/USER_SECRET/resources";

#[test]
fn returning_a_graphics_error_or_unwinding_does_not_replace_the_launch_error() {
    let calls = AtomicUsize::new(0);
    for panic in [false, true] {
        let original: Result<(), String> = Err(PRIVATE.to_owned());
        let result = report(
            original.clone(),
            Phase::Configuration,
            || true,
            |_| {
                calls.fetch_add(1, Ordering::Relaxed);
                if panic {
                    panic!("synthetic display initialization failure");
                }
                Err::<(), _>("no display")
            },
        );
        assert_eq!(result, original);
    }
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[test]
fn primary_and_forwarded_success_skip_both_detection_and_drawing() {
    let calls = AtomicUsize::new(0);
    for value in [None, Some(1)] {
        let result = report(
            Ok(value),
            Phase::Window,
            || {
                calls.fetch_add(1, Ordering::Relaxed);
                true
            },
            |_| calls.fetch_add(1, Ordering::Relaxed),
        );
        assert_eq!(result, Ok(value));
    }
    let failed: Result<(), String> = Err(PRIVATE.into());
    let result = report(
        failed.clone(),
        Phase::Window,
        || false,
        |_| calls.fetch_add(1, Ordering::Relaxed),
    );
    assert_eq!(result, failed);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

fn cases() -> [(Phase, &'static str, &'static str); 8] {
    [
        (Phase::Configuration, PRIVATE, "application files"),
        (
            Phase::Configuration,
            "Set VARIANT1_NATIVE_DATA_DIR to a private absolute directory",
            "profile location",
        ),
        (
            Phase::Configuration,
            "Use an absolute directory for the native profile",
            "profile location",
        ),
        (
            Phase::Configuration,
            "Choose a native profile outside the application directory",
            "profile location",
        ),
        (
            Phase::Window,
            "Could not create the native profile.",
            "create the profile",
        ),
        (
            Phase::Window,
            "This profile is open in another mode",
            "already open",
        ),
        (
            Phase::Window,
            "The existing window did not respond. Check the desktop before reopening this profile.",
            "didn’t respond",
        ),
        (Phase::Window, PRIVATE, "verify the window"),
    ]
}

#[test]
fn fixed_copy_is_specific_to_the_phase_and_the_entire_diagnostic() {
    for (phase, diagnostic, heading) in cases() {
        let guidance = phase.guidance(diagnostic);
        assert!(guidance.title.contains(heading));
        assert!(!guidance.title.contains("USER_SECRET"));
        assert!(!guidance.detail.contains("USER_SECRET"));
        assert!(!guidance.detail.contains('/'));
    }
    let mode = "This profile is open in another mode";
    assert_eq!(
        Phase::Window.guidance(&format!("{mode} {PRIVATE}")),
        Phase::Window.guidance(PRIVATE)
    );
    assert_eq!(
        Phase::Configuration.guidance(mode),
        Phase::Configuration.guidance(PRIVATE)
    );
}

#[test]
fn guidance_fits_the_smallest_window_and_both_controls_only_request_close() {
    for (phase, diagnostic, _) in cases() {
        let guidance = phase.guidance(diagnostic);
        for width in [320., 460.] {
            let ctx = Context::default();
            crate::ui::desktop_style(&ctx);
            let draw = |events| {
                let raw = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 235.))),
                    events,
                    ..Default::default()
                };
                let mut output = ctx.run_ui(raw, |ui| guidance.contents(ui));
                output.textures_delta.clear();
                output
            };
            let initial = draw(Vec::new());
            assert!(
                initial.viewport_output[&ViewportId::ROOT]
                    .commands
                    .iter()
                    .all(|cmd| matches!(cmd, ViewportCommand::SetTheme(_)))
            );
            let mut labels = Vec::new();
            let mut close = None;
            for shape in initial.shapes {
                if let Shape::Text(text) = shape.shape {
                    let rect = text.visual_bounding_rect();
                    assert!(
                        shape.clip_rect.expand(2.).contains_rect(rect),
                        "{:?} at {width}",
                        text.galley.text()
                    );
                    if text.galley.text() == "Close" {
                        close = Some(rect.center());
                    }
                    labels.push(text.galley.text().to_owned());
                }
            }
            assert_eq!(
                labels,
                ["VARIANT-1", guidance.title, guidance.detail, "Close"]
            );
            let events = if width == 320. {
                vec![Event::Key {
                    key: Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }]
            } else {
                let pos = close.unwrap();
                let mut click = vec![Event::PointerMoved(pos)];
                click.extend([true, false].map(|pressed| Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }));
                click
            };
            let output = draw(events);
            let commands = &output.viewport_output[&ViewportId::ROOT].commands;
            assert!(
                matches!(commands.as_slice(), [ViewportCommand::Close]),
                "{commands:?}"
            );
        }
    }
}
