use super::*;
use eframe::egui::{Context, Pos2, RawInput, Rect, Shape, vec2};

fn text(budget: &Budget, width: f32) -> String {
    let raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 760.))),
        ..Default::default()
    };
    let mut output = Context::default().run_ui(raw, |ui| section(ui, budget));
    output.textures_delta.clear();
    output
        .shapes
        .into_iter()
        .filter_map(|s| {
            let Shape::Text(t) = s.shape else { return None };
            let rect = t.visual_bounding_rect();
            assert!(s.clip_rect.expand(2.).contains_rect(rect), "{rect:?}");
            Some(t.galley.text().to_owned())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn small_and_wide_inspectors_keep_limits_and_partial_measurements_visible() {
    let counters = vec![
        Counter {
            label: "Tokens",
            used: Some(2.),
            limit: Some(12.5),
        },
        Counter {
            label: "Provider calls",
            used: Some(4.),
            limit: None,
        },
        Counter {
            label: "Cost (USD)",
            used: Some(1e-8),
            limit: Some(0.03),
        },
        Counter {
            label: "Wall time (seconds)",
            used: None,
            limit: Some(300.),
        },
    ];
    let budget = Budget::Recorded(Status::Clear, counters);
    for width in [200., 440.] {
        let view = text(&budget, width);
        for part in [
            "Session budget",
            "Tokens · 2 of 12.5",
            "Provider calls · 4",
            "Cost (USD) · 1e-8 of 0.03",
            "Limit 300",
            "Usage unavailable",
            "No budget hold reported",
        ] {
            assert!(view.contains(part), "{part} missing in {view}");
        }
    }
}

#[test]
fn incomplete_or_held_readings_never_claim_clearance() {
    for (budget, expected) in [
        (
            Budget::Recorded(Status::Reached, vec![]),
            "limit has been reached",
        ),
        (Budget::Recorded(Status::Held, vec![]), "on hold"),
        (Budget::Recorded(Status::Child, vec![]), "waiting for usage"),
        (Budget::Stale, "Refresh details"),
        (Budget::Unavailable, "unavailable"),
        (Budget::Invalid, "invalid"),
    ] {
        let view = text(&budget, 210.);
        assert!(view.contains(expected));
        assert!(!view.contains("No budget hold"));
    }
}
