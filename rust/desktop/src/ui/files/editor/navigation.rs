use super::*;
use crate::workbench::FileFind;
use std::ops::Range;

pub(super) struct Match {
    bytes: Range<usize>,
    pub reveal: bool,
}

impl Match {
    pub fn cursor(&self, body: &str) -> text::CCursorRange {
        let start = body[..self.bytes.start].chars().count();
        let end = start + body[self.bytes.clone()].chars().count();
        text::CCursorRange::two(text::CCursor::new(start), text::CCursor::new(end))
    }

    // Split only the color spans the match intersects. Editing may change the
    // text during layout, so keep old byte offsets out of a changed buffer.
    pub fn mark(&self, job: &mut text::LayoutJob, query: &str) {
        if job.text.get(self.bytes.clone()) != Some(query) {
            return;
        }
        for mut section in std::mem::take(&mut job.sections) {
            let start = section.byte_range.start.max(self.bytes.start.into());
            let end = section.byte_range.end.min(self.bytes.end.into());
            if start < end {
                if section.byte_range.start < start {
                    let mut before = section.clone();
                    before.byte_range.end = start;
                    job.sections.push(before);
                }
                let mut matched = section.clone();
                matched.byte_range = start..end;
                matched.format.background = Color32::from_rgb(91, 72, 21);
                job.sections.push(matched);
                section.byte_range.start = end;
            }
            if !section.byte_range.is_empty() {
                job.sections.push(section);
            }
        }
    }
}

fn matches(body: &str, find: &mut FileFind, step: i32) -> (usize, Option<Range<usize>>) {
    if find.query.is_empty() {
        return (0, None);
    }
    let count = body.matches(&find.query).count();
    if count == 0 {
        find.index = 0;
        return (0, None);
    }
    find.index =
        (find.index.min(count - 1) as i64 + i64::from(step)).rem_euclid(count as i64) as usize;
    let bytes = body
        .match_indices(&find.query)
        .nth(find.index)
        .map(|(pos, s)| pos..pos + s.len());
    (count, bytes)
}

pub(super) fn search(
    ui: &mut Ui,
    id: Id,
    body: &str,
    find: &mut FileFind,
    focus: bool,
) -> Option<Match> {
    let width = ui.available_width();
    let narrow = width < 205.;
    let bar = ui
        .allocate_space(vec2(width, if narrow { 49. } else { 26. }))
        .1;
    let right = |x| Rect::from_min_size(bar.right_bottom() - vec2(x, 23.), vec2(23., 22.));
    let field = Rect::from_min_size(
        bar.min,
        vec2(if narrow { width } else { width - 128. }, 24.),
    );
    let field_id = id.with("search");
    let mut step = 0;
    if ui.is_enabled() && ui.memory(|m| m.has_focus(field_id)) {
        step = ui.input_mut(|i| {
            if take_key(i, Modifiers::SHIFT, Key::Enter) {
                -1
            } else if take_key(i, Modifiers::NONE, Key::Enter) {
                1
            } else {
                0
            }
        });
    }
    let input = ui.place(
        field,
        TextEdit::singleline(&mut find.query)
            .id(field_id)
            .hint_text("Find text")
            .char_limit(160)
            .desired_width(field.width()),
    );
    if input.changed() {
        find.index = 0;
    }
    if command(ui, right(48.), "↑", true, SECONDARY)
        .on_hover_text("Previous match · Shift+Enter")
        .clicked()
    {
        step = -1;
    }
    if command(ui, right(23.), "↓", true, SECONDARY)
        .on_hover_text("Next match · Enter")
        .clicked()
    {
        step = 1;
    }
    if focus || step != 0 {
        input.request_focus();
    }
    let (count, hit) = matches(body, find, step);
    let status = if count == 0 {
        "0".into()
    } else {
        format!("{}/{}", find.index + 1, count)
    };
    let bounds = Rect::from_min_max(
        pos2(
            if narrow {
                bar.left()
            } else {
                field.right() + 4.
            },
            right(48.).top(),
        ),
        right(48.).left_bottom(),
    );
    fit_font(ui.painter(), bounds, &status, FontId::monospace(10.), MUTED);
    hit.map(|bytes| Match {
        bytes,
        reveal: focus || input.changed() || step != 0,
    })
}

pub(super) fn gutter(ui: &Ui, output: &text_edit::TextEditOutput, left: f32) {
    let clip = ui.clip_rect();
    let mut number = 1;
    let mut new_line = true;
    for row in &output.galley.rows {
        let rect = row.rect().translate(output.galley_pos.to_vec2());
        if rect.top() > clip.bottom() {
            break;
        }
        if new_line && rect.bottom() >= clip.top() {
            ui.painter().text(
                pos2(left - 6., rect.center().y),
                Align2::RIGHT_CENTER,
                number,
                FontId::monospace(10.5),
                MUTED,
            );
        }
        new_line = row.ends_with_newline;
        if new_line {
            number += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn literal_search_tracks_unicode_ranges_and_wraps_both_ways() {
        let body = "let 名前 = \"東京\";\nlet b=\"東京\";";
        let mut find = FileFind {
            query: "東京".into(),
            index: 0,
        };
        for (dir, index) in [(0, 0), (-1, 1), (1, 0), (1, 1)] {
            let (n, result) = matches(body, &mut find, dir);
            assert_eq!((n, find.index), (2, index));
            let matched = Match {
                bytes: result.unwrap(),
                reveal: true,
            };
            let range = matched.cursor(body).as_sorted_char_range();
            assert_eq!(
                body.chars()
                    .skip(range.start.0)
                    .take(range.end.0 - range.start.0)
                    .collect::<String>(),
                "東京"
            );
            let mut job = source(body, "rs", 280.);
            matched.mark(&mut job, &find.query);
            assert_eq!(
                job.sections
                    .iter()
                    .map(|s| &body[s.byte_range.start.0..s.byte_range.end.0])
                    .collect::<String>(),
                body
            );
            assert_eq!(
                job.sections
                    .iter()
                    .filter(|s| s.format.background != Color32::TRANSPARENT)
                    .count(),
                1
            );
            matched.mark(&mut source("a", "rs", 280.), &find.query);
        }
        assert_eq!(matches("missing", &mut find, 0), (0, None));
    }
}
