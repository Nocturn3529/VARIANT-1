use super::*;
#[cfg(feature = "smoke")]
use wry::WebViewExtMacOS;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Size {
    #[default]
    Auto,
    Compact,
    Desktop,
    Tablet,
    Mobile,
    Custom(u16, u16),
}

impl Size {
    const ALL: [Self; 5] = [
        Self::Auto,
        Self::Compact,
        Self::Desktop,
        Self::Tablet,
        Self::Mobile,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic",
            Self::Compact => "Compact",
            Self::Desktop => "Desktop",
            Self::Tablet => "Tablet",
            Self::Mobile => "Mobile",
            Self::Custom(..) => "Custom",
        }
    }

    fn target(self) -> Option<Vec2> {
        match self {
            Self::Auto => None,
            Self::Compact => Some(vec2(800., 480.)),
            Self::Desktop => Some(vec2(1280., 720.)),
            Self::Tablet => Some(vec2(1024., 768.)),
            Self::Mobile => Some(vec2(390., 844.)),
            Self::Custom(width, height) => Some(vec2(f32::from(width), f32::from(height))),
        }
    }

    fn layout(self, area: Rect, zoom: f32) -> (wry::Rect, f64) {
        let Some(size) = self.target() else {
            return (guest_bounds(area, zoom), 1.);
        };
        let available = guest_bounds(area, zoom);
        let origin = available.position.to_logical::<f64>(1.);
        let extent = available.size.to_logical::<f64>(1.);
        let scale = (extent.width / f64::from(size.x))
            .min(extent.height / f64::from(size.y))
            .min(1.);
        let width = (f64::from(size.x) * scale).ceil().min(extent.width);
        let height = (f64::from(size.y) * scale).ceil().min(extent.height);
        let bounds = wry::Rect {
            position: LogicalPosition::new(
                origin.x + ((extent.width - width) * 0.5).floor(),
                origin.y + ((extent.height - height) * 0.5).floor(),
            )
            .into(),
            size: LogicalSize::new(width, height).into(),
        };
        (bounds, scale)
    }
}

#[derive(Default)]
pub(super) struct Viewport {
    selected: Size,
    choosing: bool,
    custom: Option<[u16; 2]>,
    applied: Option<f64>,
    #[cfg(feature = "smoke")]
    toolbar: Option<Rect>,
}

impl Viewport {
    pub(super) fn dismiss(&mut self) -> bool {
        let choosing = std::mem::take(&mut self.choosing);
        self.custom.take().is_some() || choosing
    }

    fn editor(&mut self, ui: &mut Ui, rect: Rect) {
        let Some([mut width, mut height]) = self.custom else {
            return;
        };
        let slot = |x: f32, w: f32| {
            Rect::from_min_size(pos2(rect.center().x + x, rect.top() + 4.), vec2(w, 24.))
        };
        let input = |ui: &mut Ui, x: f32, value: &mut u16, name: &str| {
            ui.place(
                slot(x, 55.),
                DragValue::new(value).speed(1).range(240..=2560),
            )
            .on_hover_text(name)
        };
        let w = input(ui, -123., &mut width, "Viewport width · 240–2560 px");
        ui.painter().text(
            slot(-68., 13.).center(),
            Align2::CENTER_CENTER,
            "×",
            FontId::proportional(12.),
            SECONDARY,
        );
        let h = input(ui, -55., &mut height, "Viewport height · 240–2560 px");
        let swap = ui
            .place(slot(4., 49.), Button::new("Swap").small())
            .on_hover_text("Swap the width and height");
        let apply = ui
            .place(slot(55., 42.), Button::new("Set").small())
            .on_hover_text("Use this viewport for the selected tab");
        let cancel = chrome::button(
            ui,
            slot(99., 24.),
            "Keep previous viewport",
            Icon::Close,
            true,
            false,
        );
        let outside = ui.input(|i| {
            i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p))
        });
        let enter = (w.lost_focus() || h.lost_focus()) && ui.input(|i| i.key_pressed(Key::Enter));
        if cancel || outside || ui.input(|i| i.key_pressed(Key::Escape)) {
            self.custom = None;
        } else if apply.clicked() || enter {
            self.selected = Size::Custom(width.clamp(240, 2560), height.clamp(240, 2560));
            self.custom = None;
        } else {
            if swap.clicked() {
                std::mem::swap(&mut width, &mut height);
            }
            self.custom = Some([width, height]);
        }
        if self.custom.is_none() || swap.clicked() {
            ui.ctx().request_repaint();
        }
    }

    fn choices(&mut self, ui: &mut Ui, rect: Rect) {
        let width = rect.width() - 8.;
        let edges = [0., 0.15, 0.40, 0.62, 0.81, 1.];
        let escape = ui.input(|i| i.key_pressed(Key::Escape));
        let outside = ui.input(|i| {
            i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p))
        });
        for (i, option) in Size::ALL.into_iter().enumerate() {
            let label = match option {
                Size::Auto => "Auto",
                Size::Compact => "800 × 480",
                _ => option.label(),
            };
            let slot = Rect::from_min_size(
                rect.min + vec2(4. + edges[i] * width, 3.),
                vec2((edges[i + 1] - edges[i]) * width - 2., 26.),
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
        let info = if self.selected != Size::Auto && rect.width() < 238. {
            let target = self.selected.target().unwrap();
            format!("{} × {}", target.x, target.y)
        } else {
            info
        };
        let dims = rect.with_min_x(slot.right()).shrink2(vec2(2., 3.));
        let edit = ui.interact(
            dims,
            ui.make_persistent_id("custom size"),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        edit.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, "Edit viewport dimensions"));
        if enabled && (edit.hovered() || edit.has_focus()) {
            p.rect_filled(dims, 0., PANEL);
        }
        p.with_clip_rect(dims).text(
            rect.right_center() - vec2(7., 0.),
            Align2::RIGHT_CENTER,
            info,
            FontId::monospace(11.),
            if enabled { SECONDARY } else { MUTED },
        );
        if enabled
            && edit
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text("Edit or swap viewport dimensions")
                .clicked()
        {
            let size = self
                .selected
                .target()
                .unwrap_or(vec2(size.width as f32, size.height as f32));
            self.custom = Some([
                size.x.clamp(240., 2560.) as u16,
                size.y.clamp(240., 2560.) as u16,
            ]);
            ui.ctx().request_repaint();
        }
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
        expanded: bool,
    ) -> (wry::Rect, bool) {
        #[cfg(feature = "smoke")]
        {
            self.toolbar = None;
        }
        let mut toggle = false;
        let mut page = area;
        if !enabled || area.height() < chrome::OPTIONS + 64. || area.width() < 248. {
            self.dismiss();
        }
        if area.height() >= chrome::OPTIONS + 64. {
            let rect = Rect::from_min_size(area.min, vec2(area.width(), chrome::OPTIONS));
            page.min.y = rect.bottom();
            #[cfg(feature = "smoke")]
            {
                self.toolbar = enabled.then_some(rect);
            }
            let mut row = sub(ui, rect, ("browser-viewport", id));
            if self.custom.is_some() && enabled {
                self.editor(&mut row, rect);
            } else if self.choosing && enabled {
                self.choices(&mut row, rect);
            } else {
                self.choosing = false;
                let width = if rect.width() < 295. { 32. } else { 78. };
                let button = Rect::from_min_max(
                    rect.right_top() + vec2(-width - 6., 3.),
                    rect.right_bottom() - vec2(6., 3.),
                );
                let name = if expanded { "Restore" } else { "Expand" };
                let hit = row.interact(button, row.make_persistent_id("expand"), Sense::click());
                hit.widget_info(|| WidgetInfo::selected(Role::Button, true, expanded, name));
                let painter = row.painter();
                painter.rect(
                    button,
                    2.,
                    if hit.hovered() || hit.has_focus() {
                        RAISED
                    } else {
                        PANEL
                    },
                    (1., EDGE),
                    StrokeKind::Inside,
                );
                let icon = if expanded {
                    Icon::Windows
                } else {
                    Icon::Resize
                };
                symbol(painter, button.left_center() + vec2(15., 0.), icon, PAPER);
                if width > 50. {
                    painter.text(
                        button.left_center() + vec2(29., 0.),
                        Align2::LEFT_CENTER,
                        name,
                        FontId::proportional(11.),
                        PAPER,
                    );
                }
                toggle = hit
                    .on_hover_text(if expanded {
                        "Restore browser pane"
                    } else {
                        "Expand browser"
                    })
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked();
                self.label(&mut row, rect.with_max_x(button.left()), page, enabled);
            }
        }
        let zoom = ui.ctx().zoom_factor();
        let (bounds, scale) = self.selected.layout(page, zoom);
        if let Some(view) = view
            && scale != self.applied.unwrap_or(1.)
        {
            if scale <= 0. || view.zoom(scale).is_err() {
                self.selected = Size::Auto;
                return (guest_bounds(page, zoom), toggle);
            }
            self.applied = Some(scale);
        }
        (bounds, toggle)
    }
}

#[cfg(feature = "smoke")]
impl Browser {
    pub(crate) fn viewport_click_for_smoke(&self, owner: &str, step: u8) -> Option<Pos2> {
        let group = self.groups.get(owner)?;
        let tab = &group.tabs[group.current];
        let viewport = &tab.viewport;
        let rect = viewport.toolbar?;
        let x = match step {
            0 if !viewport.choosing => rect.left() + 40.,
            1 if viewport.choosing => rect.left() + rect.width() * 0.9,
            2 if viewport.selected == Size::Mobile => rect.left() + 151.,
            3 if viewport.custom == Some([390, 844]) => rect.center().x + 27.,
            4 if viewport.custom == Some([844, 390]) => rect.center().x + 76.,
            5 if viewport.selected == Size::Custom(844, 390) && viewport.custom.is_none() => {
                let view = tab.view.as_ref()?.webview();
                let scale = unsafe { view.pageZoom() };
                let size = view.bounds().size;
                assert!((scale - viewport.applied.unwrap_or(1.)).abs() < 0.001);
                assert!(
                    (size.width - 844. * scale).abs() < 2.
                        && (size.height - 390. * scale).abs() < 2.
                );
                rect.left() + 40.
            }
            6 if viewport.choosing => rect.left() + rect.width() * 0.075,
            _ => return None,
        };
        Some(pos2(x, rect.center().y))
    }

    pub(crate) fn automatic_for_smoke(&self, owner: &str) -> bool {
        let Some(group) = self.groups.get(owner) else {
            return false;
        };
        let tab = &group.tabs[group.current];
        tab.viewport.selected == Size::Auto
            && tab
                .view
                .as_ref()
                .is_some_and(|view| unsafe { view.webview().pageZoom() == 1. })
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
                for size in Size::ALL
                    .into_iter()
                    .chain([Size::Custom(844, 390), Size::Custom(240, 2560)])
                {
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
            custom: None,
            applied: Some(0.5),
            #[cfg(feature = "smoke")]
            toolbar: None,
        };
        active.dismiss();
        assert!(!active.choosing && active.selected == Size::Mobile);
        assert!(Viewport::default().selected == Size::Auto);
    }
}
