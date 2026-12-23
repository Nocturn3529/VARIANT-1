use super::*;
use crate::workbench::changes::List;

fn status(changes: Option<&List>, path: &Path) -> Option<(&'static str, Color32)> {
    let label = changes?
        .rows
        .iter()
        .find(|c| Path::new(&c.path) == path)?
        .status;
    Some(match label {
        "Added" | "New" => ("A", Color32::from_rgb(171, 211, 180)),
        "Conflict" => ("!", Color32::from_rgb(239, 170, 162)),
        "Modified" => ("M", Color32::from_rgb(228, 199, 141)),
        _ => ("•", MUTED),
    })
}

pub(super) enum Intent {
    Browse(Action),
    ChangeProject,
    #[cfg(target_os = "macos")]
    Rename(Option<usize>, usize),
    #[cfg(target_os = "macos")]
    Reveal(Option<usize>, usize),
    Preview(Option<usize>, usize),
    Attach(Option<usize>, usize),
}

fn image_path(path: &Path) -> bool {
    path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
        ["png", "jpg", "jpeg"]
            .iter()
            .any(|ext| s.eq_ignore_ascii_case(ext))
    })
}

pub(super) fn show(
    ui: &mut Ui,
    manager: &mut Manager,
    state: &mut Workspace,
    project: &Path,
    changes: Option<&List>,
    attach: bool,
) -> Option<Intent> {
    let mut intent = None;
    let root = state.listing.as_ref();
    let base = root
        .map(|r| r.path.as_path())
        .unwrap_or_else(|| Path::new(""));
    let directory = project.join(base);
    let title = directory
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Project");
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.), Sense::hover());
    let p = ui.painter().clone();
    let button = |i: f32| {
        Rect::from_center_size(
            bar.right_center() - vec2(12. + 25. * i, 0.),
            Vec2::splat(24.),
        )
    };
    if tool(ui, "Collapse folders", button(0.), Icon::Collapse, false).clicked()
        && state.tree.expanded()
    {
        intent = Some(Intent::Browse(Action::Collapse));
    }
    if tool(ui, "Refresh files", button(1.), Icon::Refresh, false).clicked() {
        intent = Some(Intent::Browse(Action::Refresh));
    }
    let mut focus = false;
    if tool(
        ui,
        "Filter loaded files",
        button(2.),
        Icon::Search,
        state.tree.filter.is_some(),
    )
    .clicked()
    {
        if state.tree.filter.is_some() {
            state.tree.filter = None;
        } else {
            state.tree.filter = Some(String::new());
            focus = true;
        }
    }
    let mut start = bar.left();
    if base.parent().is_some() {
        if tool(
            ui,
            "Parent folder",
            Rect::from_center_size(bar.left_center() + vec2(11., 0.), Vec2::splat(22.)),
            Icon::ChevronDown,
            false,
        )
        .clicked()
        {
            intent = Some(Intent::Browse(Action::Up));
        }
        start += 25.;
    }
    let project_rect = Rect::from_min_max(
        pos2(start, bar.top()),
        pos2(button(2.).left() - 3., bar.bottom()),
    );
    let folder = ui.interact(
        project_rect,
        ui.make_persistent_id("project name"),
        Sense::click(),
    );
    if folder.hovered() || folder.has_focus() {
        p.rect_filled(project_rect, 0., RAISED);
    }
    symbol(&p, pos2(start + 10., bar.center().y), Icon::Folder, MUTED);
    fit(
        &p,
        Rect::from_min_max(project_rect.min + vec2(23., 0.), project_rect.max),
        title,
        11.5,
        SECONDARY,
    );
    folder.widget_info(|| {
        WidgetInfo::labeled(Role::Button, folder.enabled(), "Choose project folder")
    });
    if folder
        .on_hover_text(format!("{}\nChoose project folder", directory.display()))
        .on_hover_cursor(CursorIcon::PointingHand)
        .clicked()
    {
        intent = Some(Intent::ChangeProject);
    }
    if let Some(query) = &mut state.tree.filter {
        let input = ui.add(
            TextEdit::singleline(query)
                .hint_text("Filter loaded files")
                .desired_width(f32::INFINITY)
                .char_limit(160),
        );
        if focus {
            input.request_focus();
        }
    }
    let Some(root) = root else {
        return intent;
    };
    if root.omitted {
        ui.weak("Some entries are hidden or exceed the listing limit.");
    }
    let query = state
        .tree
        .filter
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let listing = |branch: Option<usize>| branch.and_then(|b| state.tree.child(b)).unwrap_or(root);
    let filtered: Vec<_> = if query.is_empty() {
        Vec::new()
    } else {
        state
            .tree
            .rows
            .iter()
            .filter(|r| {
                listing(r.parent).entries[r.index]
                    .name
                    .to_lowercase()
                    .contains(&query)
            })
            .collect()
    };
    let count = if query.is_empty() {
        state.tree.rows.len()
    } else {
        filtered.len()
    };
    if count == 0 {
        ui.weak(if query.is_empty() {
            "No files to show."
        } else {
            "No matches in loaded folders."
        });
        return intent;
    }
    ui.spacing_mut().item_spacing.y = 0.;
    ScrollArea::vertical()
        .id_salt(("file tree", base, &query))
        .show_rows(ui, 25., count, |ui, range| {
            for i in range {
                let row = if query.is_empty() {
                    &state.tree.rows[i]
                } else {
                    filtered[i]
                };
                let parent = listing(row.parent);
                let entry = &parent.entries[row.index];
                let path = parent.path.join(&entry.name);
                let (rect, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 25.), Sense::hover());
                let hit = ui.interact(rect, ui.make_persistent_id(("file", &path)), Sense::click());
                if row.parent.is_none() {
                    manager.watch(&format!("File row {}", row.index), &hit);
                }
                let p = ui.painter_at(rect);
                let tab = state.tabs.iter().find(|tab| tab.path == path);
                if hit.hovered() || hit.has_focus() {
                    p.rect_filled(rect, 0., RAISED);
                }
                let depth = (row.depth as f32 * 14.).min((rect.width() - 132.).max(0.));
                let left = rect.left_center() + vec2(depth, 0.);
                if entry.folder {
                    symbol(
                        &p,
                        left + vec2(6., 0.),
                        if row.children.is_some() {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        },
                        MUTED,
                    );
                }
                symbol(
                    &p,
                    left + vec2(24., 0.),
                    if entry.folder {
                        Icon::Folder
                    } else {
                        Icon::File
                    },
                    if tab.is_some() { PAPER } else { MUTED },
                );
                let mut end = rect.right() - 4.;
                let marker = if let Some(child) = row.children.and_then(|idx| state.tree.child(idx))
                {
                    if child.omitted {
                        Some(("Limited", MUTED))
                    } else if child.entries.is_empty() {
                        Some(("Empty", MUTED))
                    } else {
                        None
                    }
                } else if tab.is_some_and(|t| t.dirty()) {
                    Some(("•", PAPER))
                } else {
                    status(changes, &path)
                };
                if let Some((s, color)) = marker {
                    end = p
                        .text(
                            pos2(end, left.y),
                            Align2::RIGHT_CENTER,
                            s,
                            semibold(10.5),
                            color,
                        )
                        .left()
                        - 6.;
                }
                fit(
                    &p,
                    Rect::from_min_max(pos2(left.x + 37., rect.top()), pos2(end, rect.bottom())),
                    &entry.name,
                    12.,
                    if tab.is_some() { PAPER } else { SECONDARY },
                );
                hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), &entry.name));
                let view_image = !entry.folder && image_path(&path);
                let open = || {
                    if view_image {
                        Intent::Preview(row.parent, row.index)
                    } else {
                        Intent::Browse(Action::Tree(row.parent, row.index))
                    }
                };
                let attachment = || Intent::Attach(row.parent, row.index);
                let open_label = if entry.folder {
                    if row.children.is_some() {
                        "Collapse folder"
                    } else {
                        "Expand folder"
                    }
                } else if view_image {
                    "Open preview"
                } else {
                    "Open file"
                };
                #[cfg(target_os = "macos")]
                if hit.has_focus() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F2)) {
                    intent = Some(Intent::Rename(row.parent, row.index));
                }
                hit.context_menu(|ui| {
                    if ui.button(open_label).clicked() {
                        intent = Some(open());
                        ui.close();
                    }
                    if !entry.folder
                        && ui
                            .add_enabled(attach, Button::new("Attach to chat"))
                            .on_hover_text("Attach the saved file from disk")
                            .clicked()
                    {
                        intent = Some(attachment());
                        ui.close();
                    }
                    if row.parent.is_none() && entry.folder && ui.button("Open as folder").clicked()
                    {
                        intent = Some(Intent::Browse(Action::Open(row.index)));
                        ui.close();
                    }
                    ui.separator();
                    for (name, target) in [
                        ("Copy relative path", path.clone()),
                        ("Copy absolute path", project.join(&path)),
                    ] {
                        if ui.button(name).clicked() {
                            ui.ctx().copy_text(target.display().to_string());
                            ui.close();
                        }
                    }
                    #[cfg(target_os = "macos")]
                    {
                        if ui.button("Reveal in Finder").clicked() {
                            intent = Some(Intent::Reveal(row.parent, row.index));
                            ui.close();
                        }
                        ui.separator();
                        if ui.add(Button::new("Rename…").shortcut_text("F2")).clicked() {
                            intent = Some(Intent::Rename(row.parent, row.index));
                            ui.close();
                        }
                    }
                });
                let tip = if !entry.folder && attach {
                    format!("{}\nShift-click to attach the saved file", path.display())
                } else {
                    path.display().to_string()
                };
                if hit
                    .on_hover_text(tip)
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    if !entry.folder && ui.input(|i| i.modifiers.shift) {
                        if attach {
                            intent = Some(attachment());
                        }
                    } else {
                        intent = Some(open());
                    }
                }
            }
        });
    intent
}
