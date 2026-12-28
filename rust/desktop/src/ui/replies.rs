mod blocks;
mod code;
pub(super) mod evidence;
mod inline;
mod links;
pub(super) mod run;
#[cfg(test)]
mod tests;
pub(super) mod transcript;

use crate::art::{EDGE, GREEN, MUTED, PANEL, PAPER};
use blocks::Block;
use eframe::egui::*;
use inline::{layout, prose};
use std::time::Duration;

pub(super) fn prompt(ui: &mut Ui, text: &str, width: f32) {
    if text.is_empty() {
        return;
    }
    let roomy = !crate::ui::settings::compact(ui.ctx());
    ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
        let frame = Frame::NONE
            .fill(Color32::from_gray(29))
            .inner_margin(if roomy {
                Margin::symmetric(15, 11)
            } else {
                Margin::symmetric(12, 8)
            });
        let body = frame.show(ui, |ui| {
            ui.set_max_width((width * 0.83 - 30.).max(1.));
            ui.add(
                Label::new(
                    RichText::new(text)
                        .size(14.)
                        .line_height(Some(20.))
                        .color(PAPER),
                )
                .wrap()
                .selectable(true)
                .halign(Align::Min),
            );
        });
        let r = body.response.rect;
        ui.painter()
            .vline(r.right() - 1., r.y_range(), (2., Color32::from_gray(88)));
    });
    ui.add_space(if roomy { 20. } else { 14. });
}

pub(super) fn highlight_code(line: &str, language: &str) -> text::LayoutJob {
    code::highlight(line, language)
}

pub(super) fn preview(ui: &mut Ui, text: &str) {
    if let Some(items) = blocks::parse(text) {
        for (i, item) in items.into_iter().enumerate() {
            ui.push_id(i, |ui| match item {
                Block::Code { language, body, .. } => {
                    ui.add(
                        Label::new(highlight_code(body, language))
                            .selectable(true)
                            .wrap(),
                    );
                }
                other => block(ui, other, false),
            });
        }
    } else {
        plain(ui, text, false);
    }
}

fn copy(ui: &mut Ui, label: &'static str, text: &str) {
    let id = ui.make_persistent_id(label);
    let now = ui.input(|i| i.time);
    let until = ui.data(|d| d.get_temp::<f64>(id)).unwrap_or_default();
    let copied = until > now;
    let caption = if copied {
        ui.ctx()
            .request_repaint_after(Duration::from_secs_f64((until - now).min(2.)));
        RichText::new("Copied").monospace().size(11.5).color(GREEN)
    } else {
        RichText::new(label).monospace().size(11.5).color(MUTED)
    };
    let response = ui.add(Button::new(caption).frame_when_inactive(false).wrap());
    if response.clicked() {
        ui.ctx().copy_text(text.to_owned());
        ui.data_mut(|d| d.insert_temp(id, now + 1.5));
    }
}

fn table(ui: &mut Ui, columns: &[Align], rows: &[Vec<&str>]) {
    let gap = 14.;
    let inner = (ui.available_width() - 20.).max(1.);
    let width = ((inner + gap) / columns.len() as f32 - gap).max(96.);
    ScrollArea::horizontal()
        .id_salt("columns")
        .min_scrolled_width(1.)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.scope_builder(UiBuilder::new().accessibility_role(Role::Table), |ui| {
                ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
                    node.set_row_count(rows.len());
                    node.set_column_count(columns.len());
                });
                ui.spacing_mut().item_spacing = vec2(gap, 1.);
                for (i, row) in rows.iter().enumerate() {
                    let fill = match i {
                        0 => Color32::from_gray(36),
                        i if i.is_multiple_of(2) => PANEL,
                        _ => Color32::from_gray(16),
                    };
                    Frame::NONE
                        .fill(fill)
                        .inner_margin(Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            let row_ui = UiBuilder::new()
                                .layout(Layout::left_to_right(Align::Min))
                                .accessibility_role(Role::Row);
                            ui.scope_builder(row_ui, |ui| {
                                for (j, (&cell, &align)) in row.iter().zip(columns).enumerate() {
                                    let role = if i == 0 {
                                        Role::ColumnHeader
                                    } else {
                                        Role::Cell
                                    };
                                    let cell_ui = UiBuilder::new()
                                        .layout(Layout::top_down(align))
                                        .accessibility_role(role);
                                    ui.scope_builder(cell_ui, |ui| {
                                        ui.set_width(width);
                                        ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
                                            node.set_row_index(i);
                                            node.set_column_index(j);
                                        });
                                        let value = cell.replace("\\|", "|");
                                        let job = layout(
                                            &value,
                                            prose(if i == 0 { 13. } else { 12. }, i == 0),
                                        );
                                        ui.add(
                                            Label::new(job).halign(align).wrap().selectable(true),
                                        );
                                    });
                                }
                            });
                        });
                }
            });
        });
}

fn block(ui: &mut Ui, block: Block<'_>, live: bool) {
    let paragraph = |text| {
        Label::new(layout(text, prose(14., false)))
            .wrap()
            .selectable(true)
    };
    match block {
        Block::Text(text) => {
            ui.add(paragraph(text));
        }
        Block::Heading(level, text) => {
            let size = [21., 18., 16., 15., 14., 14.][level - 1];
            let mut format = prose(size, true);
            format.font_id = crate::widgets::forms::strong(ui, size);
            let label = ui.add(Label::new(layout(text, format)).wrap().selectable(true));
            ui.ctx().accesskit_node_builder(label.id, |node| {
                node.set_role(Role::Heading);
                node.set_level(level - 1);
            });
        }
        Block::Quote(text) => {
            let quote = Frame::NONE
                .inner_margin(Margin {
                    left: 12,
                    ..Margin::ZERO
                })
                .show(ui, |ui| ui.add(paragraph(text)));
            let rect = quote.response.rect;
            ui.painter()
                .vline(rect.left() + 2., rect.y_range(), Stroke::new(2., MUTED));
            ui.ctx()
                .accesskit_node_builder(quote.response.id, |node| node.set_role(Role::Blockquote));
        }
        Block::Item {
            indent,
            marker,
            text,
        } => {
            let offset = (indent as f32 * 7.).min(ui.available_width() * 0.25);
            let row = UiBuilder::new()
                .layout(Layout::left_to_right(Align::Min))
                .accessibility_role(Role::ListItem);
            ui.scope_builder(row, |ui| {
                ui.add_space(offset);
                ui.add(Label::new(RichText::new(marker).size(13.5).color(MUTED)).selectable(true));
                ui.add(paragraph(text));
            });
        }
        Block::Code {
            language,
            body,
            closed,
        } => code::show(ui, language, body, closed, live),
        Block::Table { columns, rows } => table(ui, &columns, &rows),
    }
}

const PAGE: usize = 8192;

fn page_boundary(text: &str, page: usize) -> usize {
    let i = text.floor_char_boundary((page * PAGE).min(text.len()));
    if text[..i].ends_with('\r') && text[i..].starts_with('\n') {
        i - 1
    } else {
        i
    }
}

fn plain(ui: &mut Ui, text: &str, live: bool) {
    let pages = text.len().div_ceil(PAGE);
    let mut page = 0;
    if pages > 1 {
        let id = ui.make_persistent_id("page");
        page = ui
            .data(|d| d.get_temp::<usize>(id))
            .unwrap_or(if live { pages - 1 } else { 0 })
            .min(pages - 1);
        ui.horizontal_wrapped(|ui| {
            ui.weak(format!("Plain text · page {} of {pages}", page + 1));
            if ui
                .add_enabled(page > 0, Button::new("Previous").small())
                .clicked()
            {
                ui.data_mut(|d| d.insert_temp(id, page - 1));
            }
            if ui
                .add_enabled(page + 1 < pages, Button::new("Next").small())
                .clicked()
            {
                ui.data_mut(|d| d.insert_temp(id, page + 1));
            }
        });
    }
    let shown = &text[page_boundary(text, page)..page_boundary(text, page + 1)];
    ui.add(
        Label::new(
            RichText::new(shown)
                .size(14.)
                .line_height(Some(20.))
                .color(PAPER),
        )
        .wrap()
        .selectable(true),
    );
}

pub(super) fn show(ui: &mut Ui, key: impl AsIdSalt, text: &str, live: bool) {
    if text.is_empty() {
        return;
    }
    let group = UiBuilder::new()
        .id_salt(("assistant", live, key))
        .accessibility_label(if live {
            "Assistant reply in progress"
        } else {
            "Assistant reply"
        });
    ui.scope_builder(group, |ui| {
        let id = ui.make_persistent_id("source");
        let raw = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or_default();
        let blocks = blocks::parse(text);
        let formatted = blocks.is_some();
        if let Some(blocks) = blocks
            && !raw
        {
            for (index, item) in blocks.into_iter().enumerate() {
                ui.push_id(index, |ui| block(ui, item, live));
            }
        } else {
            plain(ui, text, live);
        }
        ui.add_space(2.);
        ui.horizontal_wrapped(|ui| {
            copy(ui, if live { "Copy so far" } else { "Copy response" }, text);
            if formatted {
                let title = if raw { "Show formatted" } else { "Show source" };
                if ui
                    .add(
                        Button::new(RichText::new(title).monospace().color(MUTED).size(11.5))
                            .frame_when_inactive(false)
                            .wrap(),
                    )
                    .clicked()
                {
                    ui.data_mut(|d| d.insert_temp(id, !raw));
                }
            }
            links::controls(ui, text, live || !formatted || raw);
        });
    });
    ui.add_space(11.);
}
