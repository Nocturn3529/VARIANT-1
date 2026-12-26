use super::transfer::Page;
use crate::{
    art::{EDGE, GREEN, MUTED, PANEL, PAPER, RAISED, SECONDARY},
    widgets::{Icon, fit, sub, symbol},
};
use eframe::egui::*;
use std::collections::VecDeque;

const LIMIT: usize = 8;
const ROW: f32 = 24.;
const PAGE_HEIGHT: f32 = 64.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Saved(u64),
    Failed,
    Cancelled,
    Interrupted,
    Unavailable,
    Limit,
    PickerUnavailable,
    Destination,
}

impl Outcome {
    pub(super) fn notice(self) -> Option<&'static str> {
        Some(match self {
            Self::Saved(_) => "Saved locally.",
            Self::Failed => "Could not save. Choose a new file and try again.",
            Self::Unavailable => "Download unavailable. Use an HTTP or HTTPS file up to 256 MiB.",
            Self::Limit => "Download stopped. The time or size limit was reached.",
            Self::PickerUnavailable => "Could not open the save dialog.",
            Self::Destination => "Choose a new file in an existing local folder.",
            Self::Cancelled | Self::Interrupted => return None,
        })
    }

    fn label(self) -> String {
        match self {
            Self::Saved(n) if n < 1024 => format!("Saved · {n} B"),
            Self::Saved(n) if n < 1024 * 1024 => format!("Saved · {} KiB", n.div_ceil(1024)),
            Self::Saved(n) => format!("Saved · {:.1} MiB", n as f64 / 1048576.),
            Self::Failed => "Save failed".into(),
            Self::Cancelled => "Cancelled".into(),
            Self::Interrupted => "Interrupted".into(),
            Self::Unavailable => "Unavailable".into(),
            Self::Limit => "Limit reached".into(),
            Self::PickerUnavailable => "Dialog unavailable".into(),
            Self::Destination => "Invalid destination".into(),
        }
    }

    fn tint(self) -> Color32 {
        match self {
            Self::Saved(_) => GREEN,
            Self::Cancelled | Self::Interrupted => MUTED,
            _ => Color32::from_rgb(247, 174, 119),
        }
    }
}

#[derive(Default)]
pub(super) struct History {
    owner: String,
    tab: String,
    rows: VecDeque<(String, Outcome)>,
    expanded: bool,
}

impl History {
    pub(super) fn bind(&mut self, page: Option<&Page>) {
        self.expanded = false;
        if let Some(page) = page
            && (self.owner != page.owner || self.tab != page.tab)
        {
            self.clear();
            self.owner.clone_from(&page.owner);
            self.tab.clone_from(&page.tab);
        }
    }

    fn clear(&mut self) {
        self.rows.clear();
        self.expanded = false;
    }

    pub(super) fn record(&mut self, name: &str, outcome: Outcome) {
        if self.owner.is_empty() || self.tab.is_empty() {
            return;
        }
        let name = if name.contains(['?', '#']) {
            "download"
        } else {
            name
        };
        self.rows.truncate(LIMIT - 1);
        self.rows.push_front((name.into(), outcome));
    }

    pub(super) fn show(&mut self, ui: &mut Ui, area: Rect, owner: &str, id: &str) -> f32 {
        let Some((_, latest)) = self.rows.front() else {
            return 0.;
        };
        let space = area.height() - PAGE_HEIGHT - ROW;
        if owner != self.owner || id != self.tab || space < 0. || !ui.is_enabled() {
            return 0.;
        }
        let mut ui = sub(ui, area, ("local-downloads", owner, id));
        let bar = Rect::from_min_size(area.min, vec2(area.width(), ROW));
        ui.painter().rect_filled(bar, 0., PANEL);
        let clear = bar.with_min_x(bar.right() - 52.);
        let toggle = bar.with_max_x(clear.left());
        let count = self.rows.len();
        let label = format!(
            "{count} download{} · {}",
            if count == 1 { "" } else { "s" },
            latest.label()
        );
        let can_expand = space >= ROW;
        let hit = ui.interact(
            toggle,
            ui.make_persistent_id("toggle"),
            if can_expand {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        hit.widget_info(|| WidgetInfo::labeled(Role::Button, can_expand, &label));
        if can_expand && (hit.hovered() || hit.has_focus()) {
            ui.painter().rect_filled(toggle, 0., RAISED);
        }
        if can_expand && hit.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            self.expanded = !self.expanded;
            ui.ctx().request_repaint();
        }
        let expanded = can_expand && self.expanded;
        symbol(
            ui.painter(),
            toggle.left_center() + vec2(13., 0.),
            if expanded {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            },
            if can_expand { SECONDARY } else { MUTED },
        );
        fit(
            ui.painter(),
            toggle.with_min_x(toggle.left() + 26.),
            &label,
            11.,
            PAPER,
        );
        if ui
            .put(
                clear,
                Button::new(RichText::new("Clear").size(11.).color(SECONDARY)).frame(false),
            )
            .on_hover_text("Clear this tab’s download history. Saved files stay on your Mac.")
            .clicked()
        {
            self.clear();
            ui.ctx().request_repaint();
            return 0.;
        }
        if !expanded {
            return ROW;
        }
        let height = space.min(ROW * count.min(4) as f32);
        let list = Rect::from_min_size(bar.left_bottom(), vec2(area.width(), height));
        let mut rows = sub(&mut ui, list, "recent");
        rows.spacing_mut().item_spacing.y = 0.;
        ScrollArea::vertical()
            .min_scrolled_height(ROW)
            .max_height(height)
            .auto_shrink([false, false])
            .show(&mut rows, |ui| {
                for (name, outcome) in &self.rows {
                    let (row, hit) =
                        ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
                    let label = outcome.label();
                    hit.widget_info(|| {
                        WidgetInfo::labeled(Role::Label, true, format!("{name} · {label}"))
                    });
                    let info = outcome.notice().unwrap_or(label.as_str());
                    hit.on_hover_text(format!("Suggested filename\n{name}\n{info}"));
                    let p = ui.painter();
                    p.hline(row.x_range(), row.bottom() - 0.5, Stroke::new(1., EDGE));
                    let slot = row.shrink2(vec2(9., 0.));
                    let status = p.text(
                        slot.right_center(),
                        Align2::RIGHT_CENTER,
                        label,
                        FontId::proportional(11.),
                        outcome.tint(),
                    );
                    fit(p, slot.with_max_x(status.left() - 8.), name, 11., SECONDARY);
                }
            });
        ROW + height
    }

    #[cfg(test)]
    pub(super) fn entries(&self) -> Vec<(String, Outcome)> {
        self.rows.iter().cloned().collect()
    }
}
