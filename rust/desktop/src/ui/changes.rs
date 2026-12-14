use super::{sidebar::Manager, *};
use crate::workbench::{
    Owner,
    changes::{Changes, Patch, Side},
};

const PLUS: Color32 = Color32::from_rgb(161, 224, 182);
const MINUS: Color32 = Color32::from_rgb(255, 171, 163);
const BLUE: Color32 = Color32::from_rgb(166, 201, 243);

fn side(side: Side) -> &'static str {
    match side {
        Side::Staged => "Staged",
        Side::Working => "Unstaged",
    }
}

pub(super) fn show(
    ui: &mut Ui,
    manager: &mut Manager,
    changes: &mut Changes,
    owner: &Owner,
    epoch: u64,
) {
    if changes.busy() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.weak("Reading changes…");
        });
        return;
    }
    let active = changes.active(owner, epoch);
    let mut refresh = false;
    let mut back = false;
    ui.horizontal(|ui| {
        let width = ui.available_width();
        if active && changes.patch.is_some() {
            let list = ui.button("‹ All changes");
            manager.watch("All changes", &list);
            back = list.clicked();
        } else if let Some(list) = changes.list.as_ref().filter(|_| active) {
            let label = if list.initial() {
                format!("{} · No commits", list.branch())
            } else {
                list.branch().into()
            };
            ui.allocate_ui_with_layout(
                vec2((width - 84.).max(56.), 22.),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.weak("Git");
                    ui.add(Label::new(RichText::new(label).strong()).truncate())
                        .on_hover_text(list.branch());
                },
            );
        } else {
            ui.weak("Local Git changes");
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let reload = ui.button(if active { "Refresh" } else { "View" });
            manager.watch("Refresh changes", &reload);
            refresh = reload.clicked();
        });
    });
    if refresh {
        changes.request(owner, epoch, None);
        ui.ctx().request_repaint();
        return;
    }
    if !active {
        ui.weak("Select View to check this chat’s project.");
        return;
    }
    if back {
        changes.patch = None;
    }
    if let Some(message) = changes.error {
        ui.colored_label(MINUS, message);
    }
    if let Some(patch) = &changes.patch {
        patch_ui(ui, patch);
        return;
    }
    let Some(list) = &changes.list else {
        return;
    };
    if list.rows.is_empty() {
        ui.add_space(12.);
        ui.strong("No local file changes");
    }
    ui.add(
        Label::new(
            RichText::new("Saved files · No custom filters or submodules")
                .small()
                .weak(),
        )
        .wrap(),
    );
    let mut choice = None;
    ScrollArea::vertical()
        .id_salt("changed paths")
        .show(ui, |ui| {
            let mut first = 0;
            for kind in [Side::Working, Side::Staged] {
                let count = list.rows.iter().filter(|entry| entry.side == kind).count();
                if count == 0 {
                    continue;
                }
                ui.add_space(8.);
                ui.label(RichText::new(format!("{}  {count}", side(kind))).strong());
                ui.separator();
                let row = 27.;
                let width = ui.available_width();
                let (area, _) =
                    ui.allocate_exact_size(vec2(width, row * count as f32), Sense::hover());
                let visible = ui.clip_rect().intersect(area);
                let begin = ((visible.top() - area.top()) / row).floor().max(0.) as usize;
                let end = ((visible.bottom() - area.top()) / row).ceil().max(0.) as usize;
                for i in begin..end.min(count) {
                    let index = first + i;
                    let file = &list.rows[index];
                    let r = Rect::from_min_size(
                        area.left_top() + vec2(0., i as f32 * row),
                        vec2(width, row),
                    );
                    let hit = ui.interact(
                        r,
                        ui.make_persistent_id((file.side, &file.path)),
                        Sense::click(),
                    );
                    if hit.hovered() || hit.has_focus() {
                        ui.painter().rect_filled(r, 4., EDGE);
                    }
                    let tint = match file.status {
                        "New" | "Added" => PLUS,
                        "Deleted" | "Conflict" => MINUS,
                        _ => BLUE,
                    };
                    let file_rect = Rect::from_min_max(r.min + vec2(4., 0.), r.max - vec2(71., 0.));
                    fit(ui.painter(), file_rect, &file.path, 13., PAPER);
                    ui.painter().text(
                        r.right_center() - vec2(4., 0.),
                        Align2::RIGHT_CENTER,
                        file.status,
                        FontId::proportional(11.5),
                        tint,
                    );
                    hit.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::Button,
                            hit.enabled(),
                            format!("{} {}", file.status, file.path),
                        )
                    });
                    #[cfg(feature = "smoke")]
                    manager.watch(&format!("Changed path {index}"), &hit);
                    if hit
                        .on_hover_text(&file.path)
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        choice = Some(index);
                    }
                }
                first += count;
            }
        });
    if let Some(index) = choice {
        changes.request(owner, epoch, Some(index));
        ui.ctx().request_repaint();
    }
}

fn patch_ui(ui: &mut Ui, patch: &Patch) {
    ui.add(Label::new(RichText::new(&patch.file.path).strong()).wrap());
    ui.horizontal_wrapped(|ui| {
        ui.weak(format!("{} · {}", side(patch.file.side), patch.file.status));
        if patch.added > 0 {
            ui.colored_label(PLUS, format!("+{}", patch.added));
        }
        if patch.removed > 0 {
            ui.colored_label(MINUS, format!("−{}", patch.removed));
        }
    });
    ui.separator();
    if patch.lines.is_empty() {
        ui.weak("Empty file");
        return;
    }
    let width = ui.available_width();
    let row = 20.;
    let digits = patch
        .numbers
        .iter()
        .flatten()
        .flatten()
        .max()
        .copied()
        .unwrap_or(1)
        .to_string()
        .len();
    let column = 12. + 7. * digits as f32;
    let gutter = 2. * column + 6.;
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    ScrollArea::both()
        .id_salt(("local patch", patch.file.side, &patch.file.path))
        .auto_shrink([false, false])
        .show_rows(ui, row, patch.lines.len(), |ui, rows| {
            for i in rows {
                let line = &patch.lines[i];
                let (background, tint) = match line.as_bytes().first() {
                    Some(b'+') => (Color32::from_rgb(19, 43, 31), PLUS),
                    Some(b'-') => (Color32::from_rgb(53, 28, 31), MINUS),
                    Some(b'@') => (Color32::from_rgb(25, 34, 45), BLUE),
                    _ => (INK, PAPER),
                };
                let value = ui.painter().layout_no_wrap(
                    line.replace('\t', "    "),
                    FontId::monospace(13.),
                    tint,
                );
                let size = vec2(width.max(value.size().x + 16. + gutter), row);
                let r = ui.allocate_space(size).1;
                ui.painter().rect_filled(r, 0., background);
                if !line.starts_with("@@ ") {
                    for (side, n) in patch.numbers[i].iter().enumerate() {
                        if let Some(number) = n {
                            ui.painter().text(
                                r.left_center() + vec2((1. + side as f32) * column, 0.),
                                Align2::RIGHT_CENTER,
                                number,
                                FontId::monospace(11.),
                                MUTED,
                            );
                        }
                    }
                }
                let left = if line.starts_with("@@ ") {
                    8.
                } else {
                    8. + gutter
                };
                ui.painter().galley(
                    r.left_center() + vec2(left, -value.size().y / 2.),
                    value,
                    tint,
                );
            }
        });
}
