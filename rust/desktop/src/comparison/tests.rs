use super::*;
mod artifacts;
mod jobs;
use crate::host::compare::{Failure, Request, Row};
use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, ViewportEvent};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

#[cfg(windows)]
const ROOT: &str = r"C:\Profile fixtures";
#[cfg(not(windows))]
const ROOT: &str = "/Profile fixtures";

fn path(name: &str) -> String {
    PathBuf::from(ROOT).join(name).to_str().unwrap().to_owned()
}

fn populated() -> Comparison {
    Comparison {
        selection: Selection {
            source: Some(Source::Electron),
            original: path("Original"),
            trial: path("Trial 東京"),
            verify_artifacts: false,
        },
        ..Default::default()
    }
}

fn example() -> Report {
    Report {
        extended_branches: 2,
        artifacts: None,
        original_jobs: Vec::new(),
        trial_jobs: Vec::new(),
        rows: vec![
            Row {
                label: "Live branches",
                retained: Some(11),
                added: 3,
            },
            Row {
                label: "Tool admissions",
                retained: None,
                added: 1,
            },
        ],
        original: vec!["Review the original settings."],
        trial: vec!["Review pending deliveries in the trial."],
    }
}

fn simulated(request: Request, _: Arc<AtomicBool>) -> state::ResultData {
    assert!(!request.verify_artifacts);
    assert_eq!(request.source, Source::Electron);
    assert_eq!(request.original, PathBuf::from(path("Original")));
    assert_eq!(request.trial, PathBuf::from(path("Trial 東京")));
    Ok(example())
}

fn screen(
    ctx: &Context,
    app: &mut Comparison,
    width: f32,
    click: Option<Pos2>,
    operation: Operation,
) -> Vec<(String, Pos2)> {
    let mut raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 3800.))),
        ..Default::default()
    };
    if let Some(pos) = click {
        raw.events.push(Event::PointerMoved(pos));
        for pressed in [true, false] {
            raw.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
    }
    let mut out = ctx.run_ui(raw, |ui| {
        let right = ui.max_rect().right();
        app.draw(ui, operation);
        assert!(ui.min_rect().right() <= right + 1.);
    });
    out.textures_delta.clear();
    out.shapes
        .into_iter()
        .filter_map(|shape| {
            let egui::epaint::Shape::Text(text) = shape.shape else {
                return None;
            };
            let center = text.visual_bounding_rect().center();
            shape
                .clip_rect
                .contains(center)
                .then(|| (text.galley.text().to_owned(), center))
        })
        .collect()
}

fn complete(app: &mut Comparison) {
    let until = Instant::now() + Duration::from_secs(4);
    while app.check.running() {
        assert!(Instant::now() < until);
        app.check.poll();
        std::thread::yield_now();
    }
}

#[test]
fn folder_choice_stays_with_exact_profile_source_and_inputs() {
    for scenario in ["original", "trial", "stale", "source", "quit"] {
        let mut app = populated();
        app.check.result = Some(Ok(example()));
        app.selection.verify_artifacts = true;
        let field = if scenario == "original" {
            Field::Original
        } else {
            Field::Trial
        };
        app.browse(field);
        let chosen = path("New folder");
        app.directory.as_mut().unwrap().2 = Browser::verified(&chosen);
        match scenario {
            "stale" => app.selection.original = path("Elsewhere"),
            "source" => app.selection.change_source(Source::Standalone),
            "quit" => app.closing = true,
            _ => {}
        }
        let before = app.selection.clone();
        assert!(app.choosing());
        let mut output =
            Context::default().run_ui(RawInput::default(), |ui| app.directory_dialog(ui.ctx()));
        output.textures_delta.clear();
        assert!(!app.choosing() && !app.check.running());
        assert_eq!(
            &app.selection.original,
            if scenario == "original" {
                &chosen
            } else {
                &before.original
            }
        );
        assert_eq!(
            &app.selection.trial,
            if scenario == "trial" {
                &chosen
            } else {
                &before.trial
            }
        );
        assert_eq!(
            app.check.result.is_none(),
            matches!(scenario, "original" | "trial")
        );
        assert_eq!(
            app.selection.verify_artifacts,
            matches!(scenario, "stale" | "quit")
        );
    }
}

#[test]
fn dispatch_only_accepts_an_isolated_switch() {
    let parse = |args: &[&str]| requested(args.iter().map(OsString::from));
    assert!(!parse(&[]).unwrap());
    assert!(!parse(&["--trial-profile", ROOT]).unwrap());
    assert!(parse(&["--compare-profiles"]).unwrap());
    for args in [
        vec!["--trial-profile", ROOT, "--compare-profiles"],
        vec!["--compare-profiles", ROOT],
        vec!["--compare-profiles", "--compare-profiles"],
        vec!["--compare-profiles=/folder"],
    ] {
        assert!(parse(&args).is_err());
    }
}

#[test]
fn checks_need_an_explicit_source_and_separate_full_paths() {
    let mut s = populated().selection;
    s.source = None;
    assert!(s.request().is_err());
    s.change_source(Source::Standalone);
    assert!(s.original.is_empty() && s.request().is_err());
    s.original = path("Original");
    assert_eq!(s.request().unwrap().source, Source::Standalone);
    for invalid in [
        "relative".into(),
        path("Original"),
        path("Original/sub"),
        ROOT.into(),
        path("../sibling"),
        path("unreadable\nname"),
        path("\u{202e}hidden"),
        "//network/share".into(),
    ] {
        s.trial = invalid;
        assert!(s.request().is_err());
    }
    s.trial = path("Trial");
    s.change_source(Source::Development);
    if cfg!(feature = "bundled") {
        assert!(s.request().is_err());
    } else {
        assert_eq!(s.request().unwrap().original, PathBuf::new());
    }
}

#[test]
fn only_explicit_compare_runs_a_check_and_changing_inputs_retires_it() {
    for width in [396., 680.] {
        let ctx = Context::default();
        crate::ui::desktop_style(&ctx);
        let mut app = populated();
        let mut target = None;
        for click in [false, true] {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 500.))),
                ..Default::default()
            };
            if click {
                let pos = target.unwrap();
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
            let mut output = ctx.run_ui(input, |ui| {
                let response = app.form(ui, simulated);
                target = Some(response.rect.center());
                assert!(ui.clip_rect().contains(response.rect.center()));
            });
            output.textures_delta.clear();
            assert_eq!(app.check.running(), click);
        }
        app.check
            .begin(&app.selection, |_, _| panic!("second check"));
        complete(&mut app);
        assert_eq!(app.check.result, Some(Ok(example())));
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 1100.))),
                ..Default::default()
            },
            |ui| {
                let edge = ui.max_rect().right();
                app.draw(ui, simulated);
                assert!(ui.min_rect().right() <= edge + 1.);
            },
        );
        output.textures_delta.clear();
        assert!(!app.check.running());
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique(Field::Trial)));
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 1100.))),
                events: vec![Event::Text(" revised".into())],
                ..Default::default()
            },
            |ui| app.draw(ui, simulated),
        );
        output.textures_delta.clear();
        assert_ne!(app.selection.trial, path("Trial 東京"));
        assert!(app.check.result.is_none() && !app.check.running());
    }
}

#[test]
fn cancelled_comparison_cannot_publish_late_success() {
    let mut app = populated();
    app.check.begin(&app.selection, simulated);
    app.check.cancel();
    assert!(app.check.stopping());
    complete(&mut app);
    assert!(app.check.result.as_ref().unwrap().is_err());
}

#[test]
fn close_signals_the_worker_and_waits_for_it_to_retire() {
    let mut app = populated();
    app.check.begin(&app.selection, |_, cancelled| {
        let until = Instant::now() + Duration::from_secs(4);
        while !cancelled.load(Ordering::Acquire) && Instant::now() < until {
            std::thread::yield_now();
        }
        Err(Failure { message: "stopped" })
    });
    let ctx = Context::default();
    let mut input = RawInput::default();
    input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .push(ViewportEvent::Close);
    let output = ctx.run_logic(&input, |ctx| app.observe(ctx));
    assert!(
        output
            .viewport_commands
            .values()
            .flatten()
            .any(|cmd| *cmd == ViewportCommand::CancelClose)
    );
    complete(&mut app);
    let output = ctx.run_logic(&RawInput::default(), |ctx| app.observe(ctx));
    assert!(
        output
            .viewport_commands
            .values()
            .flatten()
            .any(|cmd| *cmd == ViewportCommand::Close)
    );
    assert!(
        app.check
            .result
            .take()
            .unwrap()
            .unwrap_err()
            .message
            .contains("cancelled")
    );
}
