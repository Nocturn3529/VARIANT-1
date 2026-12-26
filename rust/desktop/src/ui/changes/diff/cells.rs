use super::*;
use std::ops::Range;

pub(super) struct Gutter<'a> {
    pub width: f32,
    pub column: f32,
    pub language: &'a str,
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

// Compute byte offsets at scalar boundaries for egui's text sections. Only the
// visible rows pay this cost, including on very large or unrelated changes.
pub(super) fn edited(text: &str, peer: &str) -> Range<usize> {
    let start: usize = text
        .chars()
        .zip(peer.chars())
        .take_while(|&(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let end: usize = text[start..]
        .chars()
        .rev()
        .zip(peer[start..].chars().rev())
        .take_while(|&(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    start..text.len() - end
}

fn mark(job: &mut text::LayoutJob, range: Range<usize>, fill: Color32) {
    if range.is_empty() {
        return;
    }
    let range = text::ByteIndex(range.start)..text::ByteIndex(range.end);
    for mut section in std::mem::take(&mut job.sections) {
        let old = section.byte_range.clone();
        if old.end <= range.start || range.end <= old.start {
            job.sections.push(section);
            continue;
        }
        if old.start < range.start {
            let mut left = section.clone();
            left.byte_range.end = range.start;
            job.sections.push(left);
        }
        let mut changed = section.clone();
        changed.byte_range =
            std::cmp::max(old.start, range.start)..std::cmp::min(old.end, range.end);
        changed.format.background = fill;
        job.sections.push(changed);
        if range.end < old.end {
            section.byte_range.start = range.end;
            job.sections.push(section);
        }
    }
}

struct Cell {
    index: usize,
    value: Arc<Galley>,
    sign: &'static str,
    tint: Color32,
    fill: Color32,
}

impl Gutter<'_> {
    fn cell(&self, p: &Painter, patch: &Patch, i: usize, peer: Option<usize>) -> Cell {
        let line = &patch.lines[i];
        let (sign, tint, fill, code) = match line.as_bytes().first() {
            Some(b'+') => ("+", PLUS, ADD_FILL, &line[1..]),
            Some(b'-') => ("−", MINUS, REMOVE_FILL, &line[1..]),
            Some(b' ') => ("", MUTED, Color32::TRANSPARENT, &line[1..]),
            _ => ("", MUTED, Color32::TRANSPARENT, line.as_str()),
        };
        let body = tabs(code);
        let mut job = crate::ui::replies::highlight_code(&body, self.language);
        job.wrap.max_width = f32::INFINITY;
        for section in &mut job.sections {
            section.format.font_id.size = 12.;
            if section.format.color == PAPER {
                section.format.color = if patch.numbers[i] == [None, None] {
                    MUTED
                } else {
                    Color32::from_rgb(211, 213, 212)
                };
            }
        }
        if let Some(j) = peer.filter(|j| *j != i) {
            let other = tabs(&patch.lines[j][1..]);
            let range = edited(&body, &other);
            mark(&mut job, range, tint.gamma_multiply(0.18));
        }
        Cell {
            index: i,
            value: p.layout_job(job),
            sign,
            tint,
            fill,
        }
    }

    pub(super) fn code(&self, ui: &mut Ui, patch: &Patch, row: Row) -> Option<usize> {
        let cell = |i, other| self.cell(ui.painter(), patch, i, other);
        let (left, right, split) = match row {
            Row::Header(_) => return None,
            Row::Inline(i, j) => (Some(cell(i, j)), None, false),
            Row::Split(a, b) => (a.map(|i| cell(i, b)), b.map(|i| cell(i, a)), true),
        };
        let two_numbers = !split && self.width > 420.;
        let margin = self.column * if two_numbers { 2. } else { 1. } + 14.;
        let text = |c: &Option<Cell>| c.as_ref().map_or(0., |line| line.value.size().x);
        let longest = text(&left).max(text(&right));
        let pane_width = if split { self.width * 0.5 } else { self.width };
        let overflow = (margin + longest + 10. - pane_width).max(0.);
        let area = ui.allocate_space(vec2(self.width + overflow, HEIGHT)).1;
        let clip = ui.clip_rect();
        let y = area.center().y;
        let mut jump = None;
        if split {
            ui.painter()
                .vline(clip.center().x, area.y_range(), (1., EDGE));
        }
        for (slot, entry) in [left, right].into_iter().enumerate() {
            let Some(cell) = entry else {
                continue;
            };
            let mut bounds = Rect::from_x_y_ranges(clip.x_range(), area.y_range());
            if split {
                if slot == 0 {
                    bounds.max.x = clip.center().x - 0.5;
                } else {
                    bounds.min.x = clip.center().x + 0.5;
                }
            }
            let p = ui.painter().with_clip_rect(bounds);
            let [old, new] = patch.numbers[cell.index];
            let fixed = bounds.left();
            p.rect_filled(bounds, 0., cell.fill);
            if patch.file.side == Side::Working
                && (!split || slot == 1)
                && let Some(target) = new
            {
                let title = format!("Open working file at line {target}");
                let hit = ui
                    .interact(
                        bounds,
                        ui.make_persistent_id(("working-line", cell.index)),
                        Sense::click(),
                    )
                    .on_hover_text(&title)
                    .on_hover_cursor(CursorIcon::PointingHand);
                hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), &title));
                if hit.hovered() || hit.has_focus() {
                    p.rect_filled(bounds, 0., Color32::from_white_alpha(12));
                }
                if hit.clicked() {
                    jump = Some(cell.index);
                }
            }
            let draw = |num: Option<u32>, col: f32, color| {
                if let Some(num) = num {
                    p.text(
                        pos2(fixed + col * self.column - 6., y),
                        Align2::RIGHT_CENTER,
                        num,
                        FontId::monospace(11.),
                        color,
                    );
                }
            };
            if split {
                draw(patch.numbers[cell.index][slot], 1., cell.tint);
            } else if two_numbers {
                draw(old, 1., if new.is_none() { cell.tint } else { MUTED });
                draw(new, 2., if old.is_none() { cell.tint } else { MUTED });
            } else {
                draw(new.or(old), 1., cell.tint);
            }
            p.text(
                pos2(fixed + margin - 8., y),
                Align2::CENTER_CENTER,
                cell.sign,
                FontId::monospace(12.),
                cell.tint,
            );
            let mut body = bounds;
            body.min.x += margin;
            p.with_clip_rect(body).galley(
                pos2(
                    area.left() + fixed - clip.left() + margin,
                    y - cell.value.size().y * 0.5,
                ),
                cell.value,
                PAPER,
            );
        }
        jump
    }
}
