use super::*;
use crate::ui::replies;

pub(super) struct Text {
    body: String,
    starts: Vec<usize>,
    language: String,
    markdown: bool,
    rendered: bool,
}

impl Text {
    pub(super) fn new(path: &Path, body: String) -> Self {
        let language = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let markdown = matches!(language.as_str(), "md" | "markdown");
        let starts = std::iter::once(0)
            .chain(
                body.match_indices('\n')
                    .map(|(i, _)| i + 1)
                    .filter(|&i| i < body.len()),
            )
            .collect();
        Self {
            body,
            starts,
            language,
            markdown,
            rendered: markdown,
        }
    }

    pub(super) fn show(&mut self, ui: &mut Ui) {
        if self.body.is_empty() {
            ui.weak("Empty file");
            return;
        }
        let count = self.starts.len();
        let label = if count == 1 {
            "1 line".into()
        } else {
            format!("{count} lines")
        };
        ui.horizontal_wrapped(|ui| {
            if self.markdown {
                ui.selectable_value(&mut self.rendered, true, "Rendered");
                ui.selectable_value(&mut self.rendered, false, "Source");
            }
            ui.label(RichText::new(label).size(10.5).monospace().color(MUTED));
        });
        if self.rendered {
            ScrollArea::vertical()
                .id_salt("read markdown")
                .min_scrolled_height(1.)
                .show(ui, |ui| {
                    replies::preview(ui, &self.body);
                });
        } else {
            // Lay out only the visible source lines. Large generated files can
            // have hundreds of thousands of lines inside the text byte limit.
            ui.spacing_mut().item_spacing.y = 0.;
            ScrollArea::both()
                .id_salt("read source")
                .min_scrolled_height(1.)
                .min_scrolled_width(1.)
                .auto_shrink([false, false])
                .show_rows(ui, 18., count, |ui, rows| {
                    let gutter = count.to_string().len() as f32 * 7. + 10.;
                    for index in rows {
                        let start = self.starts[index];
                        let end = self
                            .starts
                            .get(index + 1)
                            .map_or(self.body.len(), |&s| s - 1);
                        let line = &self.body[start..end];
                        let pos = ui.next_widget_position();
                        ui.painter().text(
                            pos + vec2(gutter - 7., 9.),
                            Align2::RIGHT_CENTER,
                            index + 1,
                            FontId::monospace(10.5),
                            MUTED,
                        );
                        let mut row = sub(
                            ui,
                            Rect::from_min_size(pos + vec2(gutter, 0.), vec2(f32::INFINITY, 18.)),
                            index,
                        );
                        let text = editor::source(line, &self.language, f32::INFINITY);
                        let width = row
                            .add(Label::new(text).extend().selectable(true))
                            .rect
                            .width();
                        ui.allocate_space(vec2(width + gutter, 18.));
                    }
                });
        }
    }
}
