mod cells;
mod plan;
#[cfg(test)]
mod tests;
use super::*;
use plan::{Plan, Row};
use std::{collections::HashSet, path::Path, sync::Arc};

const HEIGHT: f32 = 22.;
const ADD_FILL: Color32 = Color32::from_rgba_unmultiplied_const(171, 211, 180, 20);
const REMOVE_FILL: Color32 = Color32::from_rgba_unmultiplied_const(239, 170, 162, 20);

#[derive(Clone, Default)]
pub(super) struct View {
    pub(super) closed: HashSet<usize>,
    pub(super) jump: Option<usize>,
    inline: bool,
    current: usize,
    last_offset: f32,
    source: Option<u64>,
    plan: Option<Arc<Plan>>,
}

impl View {
    #[cfg(test)]
    pub(super) fn rows(&self, lines: &[String]) -> Vec<usize> {
        Plan::new(lines, &vec![[None, None]; lines.len()], &self.closed, false)
            .rows
            .into_iter()
            .map(|row| match row {
                Row::Inline(i, _) | Row::Header(i) => i,
                Row::Split(_, _) => unreachable!(),
            })
            .collect()
    }

    pub(super) fn reset(&mut self) {
        *self = Self {
            inline: self.inline,
            ..Default::default()
        };
    }

    fn layout(&mut self, patch: &Patch, split: bool) -> Arc<Plan> {
        if self.plan.as_ref().is_some_and(|p| p.split != split) {
            self.plan = None;
        }
        self.plan
            .get_or_insert_with(|| {
                Arc::new(Plan::new(&patch.lines, &patch.numbers, &self.closed, split))
            })
            .clone()
    }

    fn controls(&mut self, ui: &mut Ui, plan: &Plan, wide: bool) -> bool {
        let count = plan.hunks.len();
        if count == 0 || (count == 1 && !wide) {
            return false;
        }
        let mut scroll = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            if count > 1
                && let Some(next) = navigation::stepper(ui, "hunk", self.current, count)
            {
                self.current = next;
                if self.closed.remove(&plan.hunks[next].0) {
                    self.plan = None;
                }
                scroll = true;
            }
            if count > 1 {
                let collapse = self.closed.is_empty();
                if ui
                    .small_button(if collapse { "Fold all" } else { "Unfold all" })
                    .on_hover_text("Collapse or expand all hunks in this diff")
                    .clicked()
                {
                    if collapse {
                        self.closed.extend(plan.hunks.iter().map(|(line, _)| *line));
                    } else {
                        self.closed.clear();
                    }
                    self.plan = None;
                    scroll = true;
                }
            }
            if wide {
                for (inline, label) in [(true, "Inline"), (false, "Split")] {
                    if ui
                        .selectable_value(&mut self.inline, inline, label)
                        .changed()
                    {
                        scroll = true;
                    }
                }
                if !self.inline {
                    ui.label(RichText::new("Before  /  After").size(11.).color(MUTED));
                }
            }
        });
        scroll
    }

    pub(super) fn show(&mut self, ui: &mut Ui, patch: &Patch) {
        self.render(ui, patch, false);
    }

    pub(super) fn render(&mut self, ui: &mut Ui, patch: &Patch, _editable: bool) -> Option<usize> {
        self.jump = None;
        let mut picked = None;
        if patch.lines.is_empty() {
            ui.add_space(8.);
            ui.weak("Empty file");
            return None;
        }
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        (&patch.file.path, patch.file.side, &patch.lines).hash(&mut hash);
        let source = hash.finish();
        if self.source != Some(source) {
            self.reset();
            self.source = Some(source);
        }
        let width = ui.available_width();
        let wide = width >= 540. && patch.file.status != "New";
        let layout = self.layout(patch, wide && !self.inline);
        let scroll = self.controls(ui, &layout, wide);
        let layout = if scroll {
            self.layout(patch, wide && !self.inline)
        } else {
            layout
        };
        let language = Path::new(&patch.file.path)
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or("");
        let gutter = cells::Gutter {
            width,
            column: layout.column,
            language,
        };
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let mut list = ScrollArea::both()
            .id_salt(("local patch", patch.file.side, &patch.file.path))
            .auto_shrink([false, false]);
        if scroll {
            list = list.scroll_offset(vec2(0., layout.hunks[self.current].1 as f32 * HEIGHT));
        }
        let shown = list.show_rows(ui, HEIGHT, layout.rows.len(), |ui, rows| {
            for row in rows {
                match layout.rows[row] {
                    Row::Header(index) => {
                        let open = !self.closed.contains(&index);
                        #[cfg(target_os = "macos")]
                        let action = patch
                            .intent
                            .as_ref()
                            .filter(|_| _editable)
                            .and_then(|intent| intent.hunk(index))
                            .map(|_| {
                                if patch.file.side == Side::Working {
                                    "Stage hunk…"
                                } else {
                                    "Unstage hunk…"
                                }
                            });
                        #[cfg(not(target_os = "macos"))]
                        let action = None;
                        let (fold, choose) =
                            hunk(ui, width, &patch.lines[index], index, open, action);
                        if choose {
                            picked = Some(index);
                        } else if fold {
                            if open {
                                self.closed.insert(index);
                            } else {
                                self.closed.remove(&index);
                            }
                            self.plan = None;
                            ui.ctx().request_repaint();
                        }
                    }
                    line => {
                        if let Some(index) = gutter.code(ui, patch, line) {
                            self.jump = Some(index);
                        }
                    }
                }
            }
        });
        let y = shown.state.clamped_offset().y;
        if !scroll && (self.last_offset - y).abs() > 0.5 {
            self.current = layout
                .hunks
                .partition_point(|(_, row)| *row as f32 * HEIGHT <= y + 1.)
                .saturating_sub(1);
        }
        self.last_offset = y;
        picked
    }
}

fn hunk(
    ui: &mut Ui,
    width: f32,
    caption: &str,
    index: usize,
    open: bool,
    action: Option<&str>,
) -> (bool, bool) {
    let area = ui.allocate_space(vec2(width, HEIGHT)).1;
    let mut rect = Rect::from_x_y_ranges(ui.clip_rect().x_range(), area.y_range());
    let mut pick = false;
    if let Some(label) = action {
        let mut button = rect;
        button.min.x = (button.max.x - 98.).max(button.left());
        rect.max.x = button.left();
        let hit = ui.interact(
            button,
            ui.scope_id().with(("review hunk", index)),
            Sense::click(),
        );
        let hover = hit.hovered() || hit.has_focus();
        ui.painter()
            .rect_filled(button, 0., if hover { RAISED } else { PANEL });
        ui.painter().text(
            button.center(),
            Align2::CENTER_CENTER,
            label,
            semibold(11.),
            if hover { PAPER } else { SECONDARY },
        );
        hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), label));
        pick = hit
            .on_hover_text("Review only this hunk before confirming")
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked();
    }
    let hit = ui.interact(rect, ui.scope_id().with(("hunk", index)), Sense::click());
    hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), caption));
    let p = ui.painter();
    p.rect_filled(
        rect,
        0.,
        if hit.hovered() || hit.has_focus() {
            RAISED
        } else {
            PANEL
        },
    );
    symbol(p, rect.left_center() + vec2(12., 0.), chevron(open), MUTED);
    fit(
        p,
        Rect::from_min_max(rect.min + vec2(24., 0.), rect.max - vec2(6., 0.)),
        caption,
        11.5,
        MUTED,
    );
    let fold = hit
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(caption)
        .clicked();
    (fold, pick)
}
