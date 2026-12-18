use super::*;
use crate::host::compare::Jobs;

fn group(label: &'static str, number: u64) -> Jobs {
    Jobs {
        label,
        queued: number,
        continuation: number + 1,
        retry: number + 2,
        held: number + 3,
    }
}

fn render(width: f32, original_jobs: Vec<Jobs>, trial_jobs: Vec<Jobs>) -> Vec<String> {
    let ctx = Context::default();
    crate::ui::desktop_style(&ctx);
    let mut app = populated();
    app.check.result = Some(Ok(Report {
        original_jobs,
        trial_jobs,
        ..example()
    }));
    let lines = screen(&ctx, &mut app, width, None, simulated);
    assert!(!app.check.running());
    lines.into_iter().map(|(line, _)| line).collect()
}

#[test]
fn each_profiles_job_groups_and_status_counts_stay_separate() {
    for width in [396., 680.] {
        let lines = render(
            width,
            vec![
                group("Python model launches", 1),
                group("Unmatched child tasks", 5),
            ],
            vec![group("Python model launches", 9)],
        );
        let order = [
            "Original profile jobs",
            "Python model launches",
            "First attempt  1",
            "Continuation  2",
            "Retry  3",
            "Held  4",
            "Unmatched child tasks",
            "First attempt  5",
            "Continuation  6",
            "Retry  7",
            "Held  8",
            "Trial copy jobs",
            "Python model launches",
            "First attempt  9",
            "Continuation  10",
            "Retry  11",
            "Held  12",
        ];
        let mut labels = lines.iter();
        for expected in order {
            assert!(labels.any(|s| s == expected), "{expected}");
        }
        assert_eq!(
            lines
                .iter()
                .filter(|s| s.as_str() == "Jobs to review")
                .count(),
            1
        );
        assert!(!lines.iter().any(|s| s.contains("No job counts")));
    }
}

#[test]
fn absent_job_counts_carry_no_empty_queue_claim() {
    let groups = vec![group(
        "Conflicting child assignments",
        9_000_000_000_000_000,
    )];
    for (source, trial) in [(groups.clone(), vec![]), (vec![], groups)] {
        let lines = render(396., source, trial);
        assert_eq!(
            lines
                .iter()
                .filter(|s| s.as_str() == "No job counts reported. Other work may still be queued.")
                .count(),
            1
        );
        assert!(lines.iter().any(|s| s == "First attempt  9000000000000000"));
    }
    let lines = render(680., Vec::new(), Vec::new());
    assert!(
        lines
            .iter()
            .any(|s| s
                == "Neither profile reported jobs for review. Other work may still be queued.")
    );
    assert!(!lines.iter().any(|s| s.starts_with("First attempt")));
}

#[test]
fn six_groups_per_profile_are_reachable_in_the_short_window() {
    let groups = |start: u64| {
        [
            "Python runtime installs",
            "Python model launches",
            "Python extension requests",
            "Unmatched child tasks",
            "Conflicting child assignments",
            "Python automation results",
        ]
        .into_iter()
        .zip(start..)
        .map(|(label, n)| group(label, n))
        .collect::<Vec<_>>()
    };
    let ctx = Context::default();
    crate::ui::desktop_style(&ctx);
    let mut app = populated();
    app.check.result = Some(Ok(Report {
        original_jobs: groups(1),
        trial_jobs: groups(7),
        ..example()
    }));
    let mut seen = std::collections::HashSet::new();
    let mut offset = 0.;
    for _ in 0..18 {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(440., 360.))),
            ..Default::default()
        };
        let mut bottom = 0.;
        let mut out = ctx.run_ui(raw, |ui| {
            let view = ScrollArea::vertical()
                .auto_shrink([false, false])
                .vertical_scroll_offset(offset)
                .show(ui, |ui| {
                    Frame::new().inner_margin(Margin::same(20)).show(ui, |ui| {
                        app.draw(ui, simulated);
                    });
                });
            bottom = (view.content_size.y - view.inner_rect.height()).max(0.);
        });
        out.textures_delta.clear();
        for item in out.shapes {
            if let egui::epaint::Shape::Text(text) = item.shape
                && item
                    .clip_rect
                    .contains(text.visual_bounding_rect().center())
            {
                seen.insert(text.galley.text().to_owned());
            }
        }
        if offset >= bottom {
            break;
        }
        offset = (offset + 190.).min(bottom);
    }
    for n in 1..=12 {
        assert!(seen.contains(&format!("First attempt  {n}")), "group {n}");
    }
    assert!(seen.contains("Python automation results"));
    assert!(seen.contains("Held  15"));
    assert!(!app.check.running());
}
