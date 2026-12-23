use super::*;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Size {
    #[default]
    Auto,
    Desktop,
    Tablet,
    Mobile,
}

impl Size {
    const ALL: [Self; 4] = [Self::Auto, Self::Desktop, Self::Tablet, Self::Mobile];

    fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic",
            Self::Desktop => "Desktop",
            Self::Tablet => "Tablet",
            Self::Mobile => "Mobile",
        }
    }

    fn target(self) -> Option<Vec2> {
        match self {
            Self::Auto => None,
            Self::Desktop => Some(vec2(1280., 720.)),
            Self::Tablet => Some(vec2(1024., 768.)),
            Self::Mobile => Some(vec2(390., 844.)),
        }
    }

    fn layout(self, area: Rect, zoom: f32) -> (wry::Rect, f64) {
        let Some(size) = self.target() else {
            return (guest_bounds(area, zoom), 1.);
        };
        let ratio = (area.width() / size.x)
            .min(area.height() / size.y)
            .min(1. / zoom);
        let target = Rect::from_center_size(area.center(), size * ratio).intersect(area);
        let bounds = guest_bounds(target, zoom);
        let logical = bounds.size.to_logical::<f64>(1.);
        let scale = (logical.width / f64::from(size.x)).min(logical.height / f64::from(size.y));
        (bounds, scale)
    }
}

#[derive(Default)]
pub(super) struct Viewport {
    selected: Size,
    choosing: bool,
    applied: Option<f64>,
}

impl Viewport {
    pub(super) fn dismiss(&mut self) -> bool {
        std::mem::take(&mut self.choosing)
    }

    fn choices(&mut self, ui: &mut Ui, rect: Rect) {
        let width = (rect.width() - 8.) / 4.;
        let escape = ui.input(|i| i.key_pressed(Key::Escape));
        let outside = ui.input(|i| {
            i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p))
        });
        for (i, option) in Size::ALL.into_iter().enumerate() {
            let label = if option == Size::Auto {
                "Fit"
            } else {
                option.label()
            };
            let slot = Rect::from_min_size(
                rect.min + vec2(4. + i as f32 * width, 3.),
                vec2(width - 2., 26.),
            );
            let hit = ui.interact(slot, ui.make_persistent_id(label), Sense::click());
            let active = option == self.selected;
            hit.widget_info(|| WidgetInfo::selected(Role::Button, true, active, option.label()));
            if active || hit.hovered() || hit.has_focus() {
                ui.painter().rect_filled(slot, 0., RAISED);
            }
            ui.painter().text(
                slot.center(),
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(11.),
                if active { PAPER } else { SECONDARY },
            );
            let help = option.target().map_or_else(
                || "Use the available space".into(),
                |size| format!("Fit {} × {} inside this pane", size.x, size.y),
            );
            if hit
                .on_hover_text(help)
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked()
            {
                self.selected = option;
                self.choosing = false;
            }
        }
        if escape || outside {
            self.choosing = false;
        }
        if !self.choosing {
            ui.ctx().request_repaint();
        }
    }

    fn label(&mut self, ui: &mut Ui, rect: Rect, area: Rect, enabled: bool) {
        let slot = Rect::from_min_size(rect.min + vec2(5., 3.), vec2(102., 26.));
        let hit = ui.interact(
            slot,
            ui.make_persistent_id("viewport"),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        hit.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, "Browser viewport"));
        if enabled && (hit.hovered() || hit.has_focus()) {
            ui.painter().rect_filled(slot, 0., PANEL);
        }
        let p = ui.painter();
        p.text(
            slot.left_center() + vec2(4., 0.),
            Align2::LEFT_CENTER,
            self.selected.label(),
            FontId::monospace(11.),
            SECONDARY,
        );
        symbol(
            p,
            slot.right_center() - vec2(12., 0.),
            Icon::ChevronDown,
            MUTED,
        );
        let (bounds, scale) = self.selected.layout(area, ui.ctx().zoom_factor());
        let size = bounds.size.to_logical::<u32>(1.);
        let info = self.selected.target().map_or_else(
            || format!("{} × {}", size.width, size.height),
            |size| format!("{} × {}  {:.0}%", size.x, size.y, scale * 100.),
        );
        p.text(
            rect.right_center() - vec2(9., 0.),
            Align2::RIGHT_CENTER,
            info,
            FontId::monospace(11.),
            MUTED,
        );
        if enabled
            && hit
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text("Choose a viewport to fit inside this pane")
                .clicked()
        {
            self.choosing = true;
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        area: Rect,
        id: &str,
        enabled: bool,
        view: Option<&WebView>,
    ) -> wry::Rect {
        let mut page = area;
        if area.height() >= chrome::OPTIONS + 64. {
            let rect = Rect::from_min_size(area.min, vec2(area.width(), chrome::OPTIONS));
            page.min.y = rect.bottom();
            let mut row = sub(ui, rect, ("browser-viewport", id));
            if self.choosing && enabled {
                self.choices(&mut row, rect);
            } else {
                self.choosing = false;
                self.label(&mut row, rect, page, enabled);
            }
        }
        let zoom = ui.ctx().zoom_factor();
        let (bounds, scale) = self.selected.layout(page, zoom);
        if let Some(view) = view
            && scale != self.applied.unwrap_or(1.)
        {
            if scale <= 0. || view.zoom(scale).is_err() {
                self.selected = Size::Auto;
                return guest_bounds(page, zoom);
            }
            self.applied = Some(scale);
        }
        bounds
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_presets_fit_fractional_edges_and_native_pixels_stay_logical() {
        for (width, height) in [(269., 124.), (390., 760.), (1340., 980.)] {
            let area = Rect::from_min_size(pos2(39.375, 104.125), vec2(width, height));
            for zoom in [0.8, 1., 1.125, 1.5] {
                for size in Size::ALL {
                    let (bounds, scale) = size.layout(area, zoom);
                    let pos = bounds.position.to_logical::<f32>(2.);
                    let dims = bounds.size.to_logical::<f32>(2.);
                    assert!(pos.x >= area.left() * zoom && pos.y >= area.top() * zoom);
                    assert!(dims.width > 0. && dims.height > 0.);
                    assert!(pos.x + dims.width <= area.right() * zoom);
                    assert!(pos.y + dims.height <= area.bottom() * zoom);
                    assert!(scale > 0. && scale <= 1.);
                    if let Some(goal) = size.target() {
                        let fit = goal * scale as f32;
                        assert!(
                            (fit.x - dims.width).abs() < 4. && (fit.y - dims.height).abs() < 5.
                        );
                    } else {
                        assert_eq!(bounds, guest_bounds(area, zoom));
                        assert_eq!(scale, 1.);
                    }
                }
            }
        }
    }

    #[test]
    fn a_closed_picker_keeps_the_view_choice_private_to_its_tab() {
        let mut active = Viewport {
            selected: Size::Mobile,
            choosing: true,
            applied: Some(0.5),
        };
        active.dismiss();
        assert!(!active.choosing && active.selected == Size::Mobile);
        assert!(Viewport::default().selected == Size::Auto);
    }
}
