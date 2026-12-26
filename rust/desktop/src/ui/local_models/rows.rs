//! Shared layout for the model settings pages. The name and its actions
//! remain in one row when they fit and stack on smaller settings sheets.
use super::*;

pub(in crate::ui) fn split<T>(
    ui: &mut Ui,
    action_width: f32,
    body: impl FnOnce(&mut Ui),
    buttons: impl FnOnce(&mut Ui) -> T,
) -> T {
    let text_width = ui.available_width() - action_width - ui.spacing().item_spacing.x;
    if text_width < 208. {
        body(ui);
        return ui.horizontal_wrapped(buttons).inner;
    }
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.set_width(text_width);
            ui.spacing_mut().item_spacing.y = 4.;
            body(ui);
        });
        ui.with_layout(
            Layout::right_to_left(Align::Center).with_main_wrap(true),
            buttons,
        )
        .inner
    })
    .inner
}

/// Read-only values, especially the exact identifiers in a review, should
/// never be truncated or clipped to make room for controls.
pub(in crate::ui) fn inset<T>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> T) -> T {
    Frame::new()
        .fill(INK)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.;
            content(ui)
        })
        .inner
}

pub(in crate::ui) fn value(ui: &mut Ui, label: &str, text: &str) {
    let width = ui.available_width();
    let draw = |ui: &mut Ui| {
        ui.add(
            Label::new(RichText::new(text).monospace().size(12.).color(PAPER))
                .wrap()
                .selectable(true),
        );
    };
    if width >= 394. {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(134.);
                ui.add(Label::new(RichText::new(label).size(12.).color(SECONDARY)).wrap());
            });
            ui.vertical(draw);
        });
    } else {
        ui.label(RichText::new(label).size(12.).color(SECONDARY));
        draw(ui);
    }
}

pub(in crate::ui) fn meta(ui: &mut Ui, text: impl Into<String>) -> Response {
    ui.add(Label::new(RichText::new(text).monospace().size(11.5).color(SECONDARY)).wrap())
}

pub(in crate::ui) fn status(ui: &mut Ui, label: &str, active: bool) {
    ui.horizontal_wrapped(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(12., 12.), Sense::hover());
        ui.painter().rect_filled(
            Rect::from_center_size(r.center(), vec2(12., 3.)),
            0.,
            if active { GREEN } else { MUTED },
        );
        ui.label(RichText::new(label).size(13.).color(PAPER));
    });
}

/// Both the label and the switch are targets. Only changes local drafts.
pub(in crate::ui) fn toggle(ui: &mut Ui, title: &str, enabled: &mut bool) -> Response {
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 44. - ui.spacing().item_spacing.x).max(48.);
        let text = ui
            .allocate_ui(vec2(width, 24.), |ui| {
                ui.set_width(width);
                ui.add(Label::new(title).wrap().sense(Sense::click()))
            })
            .inner
            .on_hover_cursor(CursorIcon::PointingHand);
        if text.clicked() {
            *enabled = !*enabled;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            forms::switch(ui, title, enabled)
        })
        .inner
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_reviews_keep_long_destinations_and_actions_visible_across_densities() {
        let path = format!("https://lab.example/{}/v1", "long-provider-name".repeat(6));
        for compact in [true, false] {
            for width in [270., 320., 420., 490., 720.] {
                let ctx = Context::default();
                desktop_style(&ctx);
                let mut f = ctx.run_ui(
                    RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 960.))),
                        ..Default::default()
                    },
                    |ui| {
                        forms::settings_style(ui, compact);
                        inset(ui, |ui| {
                            value(ui, "Endpoint", &path);
                            value(ui, "Deployment or model ID", "lab/model-name");
                        });
                        split(
                            ui,
                            248.,
                            |ui| {
                                ui.strong("Cloud provider");
                                meta(ui, "api.provider.example");
                            },
                            |ui| {
                                let _ = ui.button("Sign in again…");
                                let _ = ui.button("Disconnect…");
                            },
                        );
                        assert!(
                            ui.min_rect().right() <= width + 1.,
                            "{width}: {:?}",
                            ui.min_rect()
                        );
                    },
                );
                f.textures_delta.clear();
                let mut labels = std::collections::HashMap::new();
                for clipped in f.shapes {
                    if let Shape::Text(t) = clipped.shape {
                        let bounds = t.visual_bounding_rect();
                        assert!(
                            clipped.clip_rect.contains(bounds.center()),
                            "{width}: {:?}",
                            t.galley.text()
                        );
                        labels.insert(t.galley.text().to_owned(), bounds);
                    }
                }
                assert!(labels[&path].bottom() < labels["lab/model-name"].top());
                assert!(!labels["Sign in again…"].intersects(labels["Disconnect…"]));
                if width == 270. {
                    assert!(
                        labels["api.provider.example"].bottom() < labels["Sign in again…"].top()
                    );
                }
            }
        }
    }
}
