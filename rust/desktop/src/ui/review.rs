use super::*;
use crate::review::Request;
use std::time::Instant;

const ROW: f32 = 20.;

struct Line {
    start: usize,
    end: usize,
    prefix: u8,
    continuation: bool,
}

fn lines(diff: &str, width: f32, mut advance: impl FnMut(char) -> f32) -> Vec<Line> {
    let mut offset = 0;
    let mut rows = Vec::new();
    for (index, raw) in diff.split_inclusive('\n').enumerate() {
        let text = raw.trim_end_matches('\n');
        let prefix = if index < 2 {
            b'@'
        } else {
            text.as_bytes().first().copied().unwrap_or(b' ')
        };
        let mut start = 0;
        let mut used = 0.;
        for (i, ch) in text.char_indices() {
            let char_width = match ch {
                '\r' => 46.,
                '\t' => advance(' ') * 4.,
                _ => advance(ch),
            };
            if i > start && (used + char_width > width || i - start >= 1024) {
                rows.push(Line {
                    start: offset + start,
                    end: offset + i,
                    prefix,
                    continuation: start != 0,
                });
                start = i;
                used = 0.;
            }
            used += char_width;
        }
        rows.push(Line {
            start: offset + start,
            end: offset + text.len(),
            prefix,
            continuation: start != 0,
        });
        offset += raw.len();
    }
    rows
}

#[derive(Default)]
pub(super) struct View {
    page: Option<(String, usize)>,
    rows: Vec<Line>,
    width: f32,
    max_rows: usize,
    extent: f32,
}

impl View {
    fn diff(&mut self, ui: &mut Ui, p: &mut Request, height: f32) {
        let file = &p.preview.files[p.index];
        let width = ui.available_width();
        if self.width != width
            || !self
                .page
                .as_ref()
                .is_some_and(|(id, i)| id == p.id() && *i == p.index)
        {
            let resized =
                self.width != width || !self.page.as_ref().is_some_and(|(id, _)| id == p.id());
            ui.fonts_mut(|fonts| {
                let font = FontId::monospace(13.);
                let mut wrap =
                    |diff: &str| lines(diff, width - 44., |c| fonts.glyph_width(&font, c));
                self.rows = wrap(&file.diff);
                if resized {
                    self.max_rows = p
                        .preview
                        .files
                        .iter()
                        .enumerate()
                        .map(|(n, f)| {
                            if n == p.index {
                                self.rows.len()
                            } else {
                                wrap(&f.diff).len()
                            }
                        })
                        .max()
                        .unwrap_or_default();
                }
            });
            self.page = Some((p.id().into(), p.index));
            self.extent = 0.;
            self.width = width;
        }
        let height = height.min((self.max_rows as f32 * ROW + 12.).max(168.));
        let r = ui
            .allocate_exact_size(vec2(width, height), Sense::hover())
            .0;
        let mut body = sub(ui, r, ("changes", p.id(), p.index));
        body.spacing_mut().item_spacing = Vec2::ZERO;
        body.painter().rect_filled(r, 4., INK);
        let output = ScrollArea::both()
            .id_salt(("diff", p.id(), p.index))
            .auto_shrink([false, false])
            .show_rows(&mut body, ROW, self.rows.len(), |ui, range| {
                for i in range {
                    let line = &self.rows[i];
                    let text = &file.diff[line.start..line.end];
                    let (shade, tint) = match line.prefix {
                        b'+' => (
                            Color32::from_rgb(19, 43, 31),
                            Color32::from_rgb(174, 236, 191),
                        ),
                        b'-' => (
                            Color32::from_rgb(53, 28, 31),
                            Color32::from_rgb(255, 180, 173),
                        ),
                        b'@' => (
                            Color32::from_rgb(25, 34, 45),
                            Color32::from_rgb(167, 205, 247),
                        ),
                        _ => (INK, MUTED),
                    };
                    let value = ui.painter().layout_no_wrap(
                        text.trim_end_matches('\r').to_owned(),
                        FontId::monospace(13.),
                        tint,
                    );
                    let extra = if text.ends_with('\r') { 48. } else { 0. };
                    self.extent = self.extent.max(value.size().x + extra + 36.);
                    let row = ui
                        .allocate_exact_size(
                            vec2(self.extent.max(width - 12.), ROW),
                            Sense::hover(),
                        )
                        .0;
                    let paint = ui.painter();
                    paint.rect_filled(row, 0., shade);
                    if line.continuation {
                        label(paint, row.left_center() + vec2(3., 0.), "↳", 11., MUTED);
                    }
                    let left = row.left_center() + vec2(19., 0.);
                    if extra > 0. {
                        label(
                            paint,
                            left + vec2(value.size().x + 9., 0.),
                            "CRLF",
                            10.,
                            MUTED,
                        );
                    }
                    paint.galley(left - vec2(0., value.size().y / 2.), value, tint);
                }
            });
        if output.state.clamped_offset().y + output.inner_rect.height() + 1.
            >= output.content_size.y
            && !ui.ctx().will_discard()
        {
            p.mark_viewed();
        }
    }

    fn show(
        &mut self,
        ctx: &Context,
        p: &mut Request,
        title: &str,
        manager: &mut sidebar::Manager,
    ) -> Option<bool> {
        let left = p
            .expires
            .saturating_duration_since(Instant::now())
            .as_millis()
            .div_ceil(1000);
        let mut result = None;
        let modal = Modal::new(Id::unique(("patch-review", p.id())))
            .frame(
                Frame::new()
                    .fill(PANEL)
                    .inner_margin(16)
                    .corner_radius(10.)
                    .stroke((1., EDGE)),
            )
            .show(ctx, |ui| {
                let size = ctx.content_rect().size();
                let width = (size.x - 72.).clamp(320., 920.);
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.heading("Review file changes");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.weak(format!("{}:{:02} left", left / 60, left % 60));
                    });
                });
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.weak(format!(
                            "Kernel {}  ·  Project revision {}",
                            p.preview.generation, p.preview.revision
                        ));
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(Label::new(RichText::new(title).strong()).truncate());
                        });
                    });
                });
                ui.separator();
                let file = &p.preview.files[p.index];
                let count = p.preview.files.len();
                ui.horizontal(|ui| {
                    let badge = match file.action.as_str() {
                        "create" => "Create",
                        "delete" => "Delete",
                        "replace" => "Replace",
                        _ => "Write",
                    };
                    let color = match file.action.as_str() {
                        "delete" => Color32::LIGHT_RED,
                        "create" => GREEN,
                        _ => PAPER,
                    };
                    ui.colored_label(color, RichText::new(badge).strong());
                    ui.label(format!("File {} of {count}", p.index + 1));
                    ui.weak(format!(
                        "{} → {} bytes",
                        token_count(file.before),
                        token_count(file.after)
                    ));
                });
                ScrollArea::vertical()
                    .id_salt(("paths", p.id(), p.index))
                    .max_height(75.)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.add(
                            Label::new(RichText::new(&file.path).monospace())
                                .wrap()
                                .selectable(true),
                        );
                        ui.add(
                            Label::new(
                                RichText::new(format!("Project folder   {}", p.preview.cwd))
                                    .weak()
                                    .small(),
                            )
                            .wrap()
                            .selectable(true),
                        );
                        if file.operations.len() > 1 {
                            ui.small(format!("Operations   {}", file.operations.join(" → ")));
                        }
                    });
                let height = (size.y - 277.).clamp(85., 480.);
                self.diff(ui, p, height);
                ui.add_space(5.);
                ui.horizontal(|ui| {
                    ui.spacing_mut().button_padding = vec2(9., 5.);
                    let prev = ui.add_enabled(p.index > 0, Button::new("Previous"));
                    manager.watch("Previous file", &prev);
                    if prev.clicked() {
                        p.index -= 1;
                    }
                    let next = ui.add_enabled(p.index + 1 < count, Button::new("Next file"));
                    manager.watch("Next file", &next);
                    if next.clicked() {
                        p.index += 1;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let approve = ui.add_enabled(
                            p.ready(),
                            Button::new(RichText::new("Apply once").strong().color(INK))
                                .fill(if p.ready() { GREEN } else { MUTED }),
                        );
                        manager.watch("Apply once", &approve);
                        if approve.clicked() {
                            result = Some(true);
                        }
                        let decline = ui.button("Decline");
                        manager.watch("Decline patch", &decline);
                        if decline.clicked() {
                            result = Some(false);
                        }
                    });
                });
                let note = if p.ready() {
            "Applies all listed changes once. The host checks that the files are still current."
        } else {
            "Review each file to the end before applying all changes."
        };
        ui.weak(note);
            });
        if modal.should_close() {
            Some(false)
        } else {
            result
        }
    }
}

impl Desktop {
    pub(super) fn review_patch(&mut self, ctx: &Context) {
        let Some(p) = self.reviews.pending.as_mut() else {
            self.review_view = View::default();
            return;
        };
        let answer = self
            .review_view
            .show(ctx, p, self.deck.title(), &mut self.manager);
        if let Some(approved) = answer {
            let cmd = self.reviews.decide(&self.deck, approved, Instant::now());
            self.post(cmd);
        }
    }
}

#[cfg(test)]
#[path = "review_tests.rs"]
mod tests;
