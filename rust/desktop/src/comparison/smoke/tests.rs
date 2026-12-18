use super::*;
use crate::{
    comparison::Comparison,
    host::compare::{Artifacts, Failure, Files, Jobs, Request, Row},
};
use eframe::egui::{Pos2, RawInput, Rect, vec2};
use std::sync::{Arc, atomic::AtomicBool};

fn expected() -> Report {
    let warning = "Some ownership locks are missing. Make sure all writers are closed.";
    Report {
        extended_branches: 1,
        artifacts: None,
        original_jobs: Vec::new(),
        trial_jobs: Vec::new(),
        rows: [
            ("Live branches", 1, 0),
            ("Chat nodes", 2, 2),
            ("Chat links", 2, 2),
            ("Turns", 1, 1),
        ]
        .map(|(label, count, added)| Row {
            label,
            retained: Some(count),
            added,
        })
        .to_vec(),
        original: vec![warning],
        trial: vec![warning],
    }
}

#[test]
fn comparison_requires_each_scope_count_and_both_notices() {
    assert_eq!(receipt(&expected(), false).as_deref(), Some("compared"));
    for original in [true, false] {
        let mut report = expected();
        let groups = if original {
            &mut report.original_jobs
        } else {
            &mut report.trial_jobs
        };
        groups.push(Jobs {
            label: "Python model launches",
            queued: 1,
            continuation: 0,
            retry: 0,
            held: 0,
        });
        assert!(receipt(&report, false).is_none());
    }
    for modify in [
        (|r: &mut Report| r.original.clear()) as fn(&mut Report),
        |r| r.trial.clear(),
        |r| r.rows[0].retained = None,
        |r| r.rows[1].added = 3,
        |r| r.extended_branches = 0,
        |r| {
            r.artifacts = Some(Artifacts {
                original: None,
                trial: None,
                rows: Vec::new(),
            });
        },
        |r| r.rows.swap(1, 2),
    ] {
        let mut report = expected();
        modify(&mut report);
        assert!(receipt(&report, false).is_none());
    }
}

fn fixture(req: Request, _: Arc<AtomicBool>) -> Result<Report, Failure> {
    assert!(!req.verify_artifacts);
    assert_eq!(req.source, Source::Standalone);
    assert!(req.original.ends_with("Original"));
    assert!(req.trial.ends_with("Trial 東京"));
    Ok(expected())
}

#[test]
fn form_requires_the_injected_compare_click_before_rendering_a_receipt() {
    let home = tempfile::tempdir().unwrap();
    let out = home.path().join("comparison");
    fs::create_dir(&out).unwrap();
    let ctx = Context::default();
    crate::ui::desktop_style(&ctx);
    let mut app = Comparison {
        driver: Some(Driver::new(home.path().to_owned(), false)),
        ..Default::default()
    };
    let mut clicks = 0;
    for _ in 0..25 {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(660., 660.))),
            events: std::mem::take(&mut app.driver.as_mut().unwrap().events),
            ..Default::default()
        };
        app.check.poll();
        let mut output = ctx.run_ui(raw, |ui| {
            if app.form(ui, fixture).clicked() {
                clicks += 1;
            }
        });
        output.textures_delta.clear();
        let driver = app.driver.as_ref().unwrap();
        match driver.step {
            Step::Compare => {
                assert_eq!(clicks, 0);
                assert!(!app.check.running());
                fs::write(out.join("comparison-form.png"), []).unwrap();
            }
            Step::Result if driver.events.is_empty() => assert_eq!(clicks, 1),
            Step::Finish => {
                assert_eq!(app.check.result, Some(Ok(expected())));
                fs::write(out.join("comparison-report.png"), []).unwrap();
            }
            Step::Done => {
                assert_eq!(clicks, 1);
                assert_eq!(fs::read(out.join("checked")).unwrap(), b"compared");
                return;
            }
            _ => (),
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!(
        "comparison form stalled at {:?}",
        app.driver.as_ref().unwrap().step
    );
}

fn transfer_report() -> Report {
    let mut report = expected();
    report.artifacts = Some(Artifacts {
        original: Some(Files {
            objects: 1,
            bytes: 13,
        }),
        trial: Some(Files {
            objects: 2,
            bytes: 13,
        }),
        rows: [
            ("Indexed objects", 1),
            ("Access grants", 1),
            ("Typed access grants", 1),
            ("Retired scopes", 0),
        ]
        .map(|(label, n)| Row {
            label,
            retained: Some(n),
            added: n,
        })
        .to_vec(),
    });
    report.trial_jobs.push(Jobs {
        label: "Python automation results",
        queued: 0,
        continuation: 1,
        retry: 0,
        held: 0,
    });
    report.trial.extend([
        "Review scheduled and queued automations before launch.",
        "Review pending or failed task notifications.",
        "Some jobs need the Python host or have unclear ownership. Check both profiles before starting a service or retrying work.",
        "Some work remains unfinished.",
    ]);
    report
}

#[test]
fn checked_and_unchecked_reports_are_distinct_and_bound_to_the_correct_side() {
    assert!(receipt(&expected(), true).is_none());
    assert!(receipt(&transfer_report(), false).is_none());
    assert!(receipt(&transfer_report(), true).is_some());
    for change in [
        (|r: &mut Report| r.artifacts = None) as fn(&mut Report),
        |r| r.artifacts.as_mut().unwrap().original = None,
        |r| {
            r.artifacts
                .as_mut()
                .unwrap()
                .trial
                .as_mut()
                .unwrap()
                .objects = 1
        },
        |r| {
            r.artifacts
                .as_mut()
                .unwrap()
                .original
                .as_mut()
                .unwrap()
                .bytes = 12
        },
        |r| r.artifacts.as_mut().unwrap().rows[1].retained = Some(0),
        |r| r.artifacts.as_mut().unwrap().rows[2].added = 0,
        |r| r.artifacts.as_mut().unwrap().rows[3].added = 1,
        |r| r.trial_jobs[0].continuation = 0,
        |r| r.trial_jobs[0].retry = 1,
        |r| r.trial_jobs[0].label = "Python model launches",
        |r| std::mem::swap(&mut r.trial_jobs, &mut r.original_jobs),
        |r| std::mem::swap(&mut r.trial, &mut r.original),
        |r| r.rows[3].added = 2,
    ] {
        let mut report = transfer_report();
        change(&mut report);
        assert!(receipt(&report, true).is_none());
    }
}

#[test]
fn opted_in_driver_clicks_verification_then_compare_and_shows_both_sections() {
    fn verified(req: Request, _: Arc<AtomicBool>) -> Result<Report, Failure> {
        assert!(req.verify_artifacts);
        assert_eq!(req.source, Source::Standalone);
        assert!(req.original.ends_with("Original") && req.trial.ends_with("Trial 東京"));
        Ok(transfer_report())
    }
    let home = tempfile::tempdir().unwrap();
    let out = home.path().join("comparison");
    fs::create_dir(&out).unwrap();
    let ctx = Context::default();
    crate::ui::desktop_style(&ctx);
    let mut app = Comparison {
        driver: Some(Driver::new(home.path().to_owned(), true)),
        ..Default::default()
    };
    assert!(!app.selection.verify_artifacts);
    let mut checks = 0;
    let mut clicks = 0;
    for _ in 0..60 {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(720., 680.))),
            events: std::mem::take(&mut app.driver.as_mut().unwrap().events),
            ..Default::default()
        };
        app.check.poll();
        let running = app.check.running();
        let selected = app.selection.verify_artifacts;
        let mut output = ctx.run_ui(raw, |ui| app.contents(ui, verified));
        output.textures_delta.clear();
        if !selected && app.selection.verify_artifacts {
            clicks += 1;
            assert!(!app.check.running() && app.check.result.is_none());
        }
        if !running && app.check.running() {
            checks += 1;
            assert_eq!(clicks, 1);
            assert!(out.join("comparison-form.png").is_file());
        }
        let visible = |label: &str| {
            output.shapes.iter().any(|item| {
                let eframe::egui::epaint::Shape::Text(text) = &item.shape else {
                    return false;
                };
                text.galley.text() == label
                    && item
                        .clip_rect
                        .contains(text.visual_bounding_rect().center())
            })
        };
        match app.driver.as_ref().unwrap().step {
            Step::Compare => {
                assert_eq!((clicks, checks), (1, 0));
                fs::write(out.join("comparison-form.png"), []).unwrap();
            }
            Step::Report => fs::write(out.join("comparison-report.png"), []).unwrap(),
            Step::ScrollJobs => {
                assert!(visible("Saved file contents") && visible("Typed access grants"));
                fs::write(out.join("comparison-files.png"), []).unwrap();
            }
            Step::Finish => {
                assert!(visible("Python automation results") && visible("Continuation  1"));
                fs::write(out.join("comparison-jobs.png"), []).unwrap();
            }
            Step::Done => {
                assert_eq!((clicks, checks), (1, 1));
                let saved: serde_json::Value =
                    serde_json::from_slice(&fs::read(out.join("checked")).unwrap()).unwrap();
                assert_eq!(
                    saved,
                    serde_json::json!({
                        "verifyArtifacts": true, "originalFiles": 1, "trialFiles": 2,
                        "originalBytes": 13, "trialBytes": 13, "retainedGrants": 1, "extraGrants": 1,
                        "resumedAutomations": 1
                    })
                );
                return;
            }
            _ => (),
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!(
        "checked comparison stalled at {:?}",
        app.driver.as_ref().unwrap().step
    );
}
