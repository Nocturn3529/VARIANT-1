use super::*;
use crate::{
    comparison::Comparison,
    host::compare::{Artifacts, Failure, Jobs, Request, Row},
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
    assert!(matches_fixture(&expected()));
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
        assert!(!matches_fixture(&report));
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
        assert!(!matches_fixture(&report));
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
        driver: Some(Driver::new(home.path().to_owned())),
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
