use super::*;
use std::{collections::HashSet, path::Path};

const HEIGHT: f32 = 22.;
const ADD_FILL: Color32 = Color32::from_rgba_unmultiplied_const(171, 211, 180, 20);
const REMOVE_FILL: Color32 = Color32::from_rgba_unmultiplied_const(239, 170, 162, 20);

#[derive(Clone, Default)]
pub(super) struct View {
    pub(super) closed: HashSet<usize>,
}

impl View {
    pub(super) fn rows(&self, lines: &[String]) -> Vec<usize> {
        let mut open = true;
        lines
            .iter()
            .enumerate()
            .filter_map(|(i, line)| {
                if line.starts_with("Commit ") {
                    open = true;
                }
                if line.starts_with("@@ ") {
                    open = !self.closed.contains(&i);
                    Some(i)
                } else {
                    open.then_some(i)
                }
            })
            .collect()
    }

    pub(super) fn show(&mut self, ui: &mut Ui, patch: &Patch) {
        if patch.lines.is_empty() {
            ui.add_space(8.);
            ui.weak("Empty file");
            return;
        }
        let visible = (!self.closed.is_empty()).then(|| self.rows(&patch.lines));
        let total = visible.as_ref().map_or(patch.lines.len(), Vec::len);
        let language = Path::new(&patch.file.path)
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or("");
        let width = ui.available_width();
        let digits = patch
            .numbers
            .iter()
            .flatten()
            .flatten()
            .copied()
            .max()
            .unwrap_or(1)
            .ilog10()
            + 1;
        let column = 14. + 7.5 * digits.max(2) as f32;
        let geometry = Gutter { width, column };
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        ScrollArea::both()
            .id_salt(("local patch", patch.file.side, &patch.file.path))
            .auto_shrink([false, false])
            .show_rows(ui, HEIGHT, total, |ui, rows| {
                for row in rows {
                    let index = visible.as_ref().map_or(row, |all| all[row]);
                    let line = &patch.lines[index];
                    if line.starts_with("@@ ") {
                        let open = !self.closed.contains(&index);
                        if hunk(ui, width, line, index, open) {
                            if open {
                                self.closed.insert(index);
                            } else {
                                self.closed.remove(&index);
                            }
                            ui.ctx().request_repaint();
                        }
                    } else {
                        geometry.code(ui, line, patch.numbers[index], language);
                    }
                }
            });
    }
}

fn hunk(ui: &mut Ui, width: f32, caption: &str, index: usize, open: bool) -> bool {
    let area = ui.allocate_space(vec2(width, HEIGHT)).1;
    let rect = Rect::from_x_y_ranges(ui.clip_rect().x_range(), area.y_range());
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
    hit.on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(caption)
        .clicked()
}

struct Gutter {
    width: f32,
    column: f32,
}

fn tabs(text: &str) -> String {
    let mut expanded = String::with_capacity(text.len());
    let mut column = 0;
    for c in text.chars() {
        if c == '\t' {
            let count = 2 - column % 2;
            expanded.push_str(if count == 1 { " " } else { "  " });
            column += count;
        } else {
            expanded.push(c);
            column += 1;
        }
    }
    expanded
}

impl Gutter {
    fn code(&self, ui: &mut Ui, line: &str, numbers: [Option<u32>; 2], language: &str) {
        let (sign, tint, fill, code) = match line.as_bytes().first() {
            Some(b'+') => ("+", PLUS, ADD_FILL, &line[1..]),
            Some(b'-') => ("−", MINUS, REMOVE_FILL, &line[1..]),
            Some(b' ') => ("", MUTED, Color32::TRANSPARENT, &line[1..]),
            _ => ("", MUTED, Color32::TRANSPARENT, line),
        };
        let compact = self.width <= 420.;
        let left = self.column * if compact { 1. } else { 2. } + 14.;
        let mut job = crate::ui::replies::highlight_code(&tabs(code), language);
        job.wrap.max_width = f32::INFINITY;
        for section in &mut job.sections {
            section.format.font_id.size = 12.;
            if section.format.color == PAPER {
                section.format.color = if numbers == [None, None] {
                    MUTED
                } else {
                    Color32::from_rgb(211, 213, 212)
                };
            }
        }
        let value = ui.painter().layout_job(job);
        let area = ui
            .allocate_space(vec2(self.width.max(left + value.size().x + 10.), HEIGHT))
            .1;
        let clip = ui.clip_rect();
        let fixed = clip.left();
        let y = area.center().y;
        let p = ui.painter();
        p.rect_filled(area, 0., fill);
        let old = numbers[0];
        let new = numbers[1];
        let draw = |num: Option<u32>, x, color| {
            if let Some(num) = num {
                p.text(
                    pos2(x - 6., y),
                    Align2::RIGHT_CENTER,
                    num,
                    FontId::monospace(11.),
                    color,
                );
            }
        };
        if compact {
            draw(new.or(old), fixed + self.column, tint);
        } else {
            draw(
                old,
                fixed + self.column,
                if new.is_none() { tint } else { MUTED },
            );
            draw(
                new,
                fixed + 2. * self.column,
                if old.is_none() { tint } else { MUTED },
            );
        }
        p.text(
            pos2(fixed + left - 8., y),
            Align2::CENTER_CENTER,
            sign,
            FontId::monospace(12.),
            tint,
        );
        let mut body = clip;
        body.min.x = fixed + left;
        p.with_clip_rect(body).galley(
            pos2(area.left() + left, y - value.size().y * 0.5),
            value,
            PAPER,
        );
    }
}
