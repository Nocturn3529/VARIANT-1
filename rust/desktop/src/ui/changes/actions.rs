use super::*;
use crate::workbench::changes::actions::Operation;

pub(super) fn show(
    ui: &mut Ui,
    changes: &mut Changes,
    owner: &Owner,
    epoch: u64,
    locked: bool,
) -> bool {
    if !changes.active(owner, epoch) || changes.busy() || changes.error.is_some() {
        return false;
    }
    let Some(patch) = changes.patch.as_ref() else {
        return false;
    };
    let Some(intent) = &patch.intent else {
        ui.weak("Read-only comparison");
        return false;
    };
    if locked {
        if changes.reviewing_change() {
            changes.review_change(None);
        }
        ui.weak("File actions unavailable while busy, open for editing or in a trial.");
        return false;
    }
    if let Some(op) = intent.reviewing() {
        let (title, note) = match op {
            Operation::Stage => (
                "Stage file",
                "Stage the saved contents exactly as reviewed. Git filters and hooks stay off.",
            ),
            Operation::Unstage => (
                "Unstage file",
                "Reset only this index entry to HEAD. Keep the working file.",
            ),
            Operation::StageHunk(_) => (
                "Stage hunk",
                "Stage only the saved lines shown below. Leave other hunks and the working file untouched.",
            ),
            Operation::UnstageHunk(_) => (
                "Unstage hunk",
                "Reset only this hunk in the index to HEAD. Leave other hunks and the working file untouched.",
            ),
            Operation::Discard => (
                "Discard edits",
                "Replace this working file with the staged contents. This cannot be undone.",
            ),
        };
        let lines = match op {
            Operation::StageHunk(header) | Operation::UnstageHunk(header) => {
                let Some(range) = intent.hunk_lines(header).and_then(|r| patch.lines.get(r)) else {
                    changes.review_change(None);
                    return true;
                };
                range
            }
            _ => &patch.lines[..],
        };
        let file = &patch.file;
        ui.add_space(5.);
        ScrollArea::vertical()
            .id_salt("review scope details")
            .max_height((ui.available_height() * 0.38).max(42.))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(format!(
                        "{}  ·  {}",
                        owner.review_root().display(),
                        file.path
                    ))
                    .strong()
                    .small(),
                )
                .on_hover_text(&file.path);
                ui.label(
                    RichText::new(if file.status == "Deleted" && op == Operation::Stage {
                        "Stage the removal of this file from the index."
                    } else {
                        note
                    })
                    .small(),
                );
            });
        let mut cancel = false;
        let mut confirm = false;
        ui.horizontal_wrapped(|ui| {
            cancel = ui.button("Cancel").clicked();
            confirm = ui.button(title).clicked();
        });
        ui.add_space(5.);
        if !lines.is_empty() {
            let header = match op {
                Operation::StageHunk(i) | Operation::UnstageHunk(i) => Some(i),
                _ => None,
            };
            ScrollArea::both()
                .id_salt(("approved Git scope", &file.path, file.side, header))
                .auto_shrink([false, false])
                .show_rows(ui, 19., lines.len(), |ui, rows| {
                    for index in rows {
                        let text = &lines[index];
                        let tint = match text.as_bytes().first() {
                            Some(b'+') => PLUS,
                            Some(b'-') => MINUS,
                            Some(b'@') => MUTED,
                            _ => SECONDARY,
                        };
                        let value =
                            ui.painter()
                                .layout_no_wrap(text.clone(), FontId::monospace(12.), tint);
                        let area = ui.allocate_space(vec2(value.size().x, 19.)).1;
                        ui.painter().galley(area.min, value, tint);
                    }
                });
        }
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        if cancel {
            changes.review_change(None);
        } else if confirm {
            changes.confirm_change(owner, epoch);
        }
        return true;
    }
    let mut choice = None;
    ui.horizontal_wrapped(|ui| match patch.file.side {
        Side::Working => {
            if ui.small_button("Stage file…").clicked() {
                choice = Some(Operation::Stage);
            }
            if patch.file.status == "Modified" && ui.small_button("Discard…").clicked() {
                choice = Some(Operation::Discard);
            }
        }
        Side::Staged => {
            if ui.small_button("Unstage file…").clicked() {
                choice = Some(Operation::Unstage);
            }
        }
        Side::Committed => (),
    });
    if choice.is_some() {
        changes.review_change(choice);
        ui.ctx().request_repaint();
    }
    false
}
