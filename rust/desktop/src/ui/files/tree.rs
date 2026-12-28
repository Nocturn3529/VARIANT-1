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
    Toggle,
    Search,
    Submit,
    #[cfg(target_os = "macos")]
    Rename(Option<usize>, usize),
    #[cfg(target_os = "macos")]
    Reveal(Option<usize>, usize),
    #[cfg(target_os = "macos")]
    Trash(Option<usize>, usize),
    Preview(Option<usize>, usize),
    Attach(Option<usize>, usize),
}

pub(super) fn media(path: &Path) -> bool {
    path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
        ["png", "jpg", "jpeg", "bmp", "ico", "pdf"]
            .iter()
            .any(|ext| s.eq_ignore_ascii_case(ext))
    })
}

pub(super) enum Access<'a> {
    Project {
        manager: &'a mut Manager,
        changes: Option<&'a List>,
        attach: bool,
    },
    #[cfg(target_os = "macos")]
    ReadOnly,
}

pub(super) fn navigation(action: &Action, state: &Workspace) -> bool {
    match *action {
        Action::Collapse | Action::Refresh | Action::Up => true,
        Action::Open(i) | Action::Tree(None, i) => state
            .listing
            .as_ref()
            .and_then(|l| l.entries.get(i))
            .is_some_and(|e| e.folder),
        Action::Tree(Some(branch), i) => state
            .tree
            .child(branch)
            .and_then(|l| l.entries.get(i))
            .is_some_and(|e| e.folder),
        _ => false,
    }
}

pub(super) fn show(
    ui: &mut Ui,
    state: &mut Workspace,
    project: &Path,
    access: Access<'_>,
    reader: Option<&mut reader::Reader>,
) -> Option<Intent> {
    let (mut manager, changes, attach) = match access {
        Access::Project {
            manager,
            changes,
            attach,
        } => (Some(manager), changes, attach),
        #[cfg(target_os = "macos")]
        Access::ReadOnly => (None, None, false),
    };
    let editable = manager.is_some();
    let showing = reader.is_some();
    let mut viewed = None;
    let mut area = ui.available_rect_before_wrap();
    if let Some(reader) = reader {
        let (tree, preview) = reader.split(ui);
        let mut pane = sub(ui, preview, "preview pane");
        if let Some(intent) = reader.show(&mut pane, state, manager.as_deref_mut()) {
            return Some(intent);
        }
        viewed = reader.selected();
        area = tree?;
    }
    let mut tree = sub(ui, area, "project tree");
    let ui = &mut tree;
    if let Some(manager) = manager.as_deref_mut()
        && let Some(search) = &mut state.search
    {
        return search::show(ui, manager, search);
    }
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
    let toggle = tool(ui, "Toggle preview", button(0.), Icon::Dock, showing)
        .on_hover_text("Space on a file to preview it");
    if let Some(manager) = manager.as_deref_mut() {
        manager.watch("Toggle preview", &toggle);
    }
    if toggle.clicked() {
        return Some(Intent::Toggle);
    }
    if tool(ui, "Collapse folders", button(1.), Icon::Collapse, false).clicked()
        && state.tree.expanded()
    {
        intent = Some(Intent::Browse(Action::Collapse));
    }
    if tool(ui, "Refresh files", button(2.), Icon::Refresh, false).clicked() {
        intent = Some(Intent::Browse(Action::Refresh));
    }
    let mut focus = false;
    let filter = tool(
        ui,
        "Filter loaded files",
        button(3.),
        Icon::Search,
        state.tree.filter.is_some(),
    )
    .on_hover_text(if editable {
        "Filter loaded files or search the entire project"
    } else {
        "Filter loaded files"
    });
    if let Some(m) = manager.as_deref_mut() {
        m.watch("Filter loaded files", &filter);
    }
    if filter.clicked() {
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
        pos2((button(3.).left() - 3.).max(start), bar.bottom()),
    );
    let folder = ui.interact(
        project_rect,
        ui.make_persistent_id("project name"),
        if editable {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if editable && (folder.hovered() || folder.has_focus()) {
        p.rect_filled(project_rect, 0., RAISED);
    }
    if project_rect.width() >= 20. {
        symbol(&p, pos2(start + 10., bar.center().y), Icon::Folder, MUTED);
    }
    fit(
        &p,
        Rect::from_min_max(project_rect.min + vec2(23., 0.), project_rect.max),
        title,
        11.5,
        SECONDARY,
    );
    if editable {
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
    } else {
        folder.on_hover_text(directory.display().to_string());
    }
    let rows_id = ui.make_persistent_id("file rows");
    if ui.is_enabled()
        && state
            .selected
            .as_ref()
            .is_some_and(|p| ui.memory(|m| m.has_focus(rows_id.with(p))))
        && ui.input_mut(|input| take_key(input, Modifiers::COMMAND, Key::F))
    {
        state.tree.filter.get_or_insert_default();
        focus = true;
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
        if let Some(manager) = manager.as_deref_mut() {
            let search = ui.add_enabled(root.is_some(), Button::new("Search project…"));
            manager.watch("Search project", &search);
            if search.clicked() {
                return Some(Intent::Search);
            }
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
                let dir = listing(r.parent);
                let entry = &dir.entries[r.index];
                dir.path
                    .join(&entry.name)
                    .to_string_lossy()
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
    let at = |i: usize| {
        if query.is_empty() {
            &state.tree.rows[i]
        } else {
            filtered[i]
        }
    };
    let path_at = |i| {
        let r = at(i);
        let parent = listing(r.parent);
        parent.path.join(&parent.entries[r.index].name)
    };
    let row_height = if query.is_empty() { 25. } else { 38. };
    let page = ((ui.available_height() / row_height).floor() as usize).max(1);
    ui.spacing_mut().item_spacing.y = 0.;
    ScrollArea::vertical()
        .id_salt(("file tree", base, &query))
        // Home and End must render the newly focused row by the next frame.
        .animated(false)
        .min_scrolled_height(1.)
        .show_rows(ui, row_height, count, |ui, range| {
            for i in range {
                let row = at(i);
                let parent = listing(row.parent);
                let entry = &parent.entries[row.index];
                let path = parent.path.join(&entry.name);
                let (rect, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), row_height), Sense::hover());
                let id = rows_id.with(&path);
                let hit = ui.interact(rect, id, Sense::click());
                if row.parent.is_none()
                    && let Some(manager) = manager.as_deref_mut()
                {
                    manager.watch(&format!("File row {}", row.index), &hit);
                }
                if hit.clicked() || hit.gained_focus() || hit.secondary_clicked() {
                    state.selected = Some(path.clone());
                }
                let p = ui.painter_at(rect);
                let tab = state.tabs.iter().find(|tab| tab.path == path);
                let active = viewed == Some(path.as_path());
                let selected = state.selected.as_ref() == Some(&path);
                if hit.hovered() || hit.has_focus() || selected {
                    p.rect_filled(rect, 0., if selected { RAISED } else { PANEL });
                }
                if active {
                    p.rect_filled(
                        rect.with_max_x(rect.left() + 2.).shrink2(vec2(0., 4.)),
                        0.,
                        GREEN,
                    );
                }
                let depth = if query.is_empty() {
                    (row.depth as f32 * 14.).min((rect.width() - 132.).max(0.))
                } else {
                    0.
                };
                let left = rect.left_top() + vec2(depth, 12.5);
                if !query.is_empty() {
                    let dir = if parent.path.as_os_str().is_empty() {
                        ".".into()
                    } else {
                        parent.path.to_string_lossy()
                    };
                    fit(
                        &p,
                        Rect::from_min_max(rect.min + vec2(37., 20.), rect.max - vec2(4., 1.)),
                        &dir,
                        10.5,
                        MUTED,
                    );
                }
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
                    Rect::from_min_max(pos2(left.x + 37., rect.top()), pos2(end, rect.top() + 25.)),
                    &entry.name,
                    12.,
                    if tab.is_some() { PAPER } else { SECONDARY },
                );
                hit.widget_info(|| {
                    WidgetInfo::selected(Role::Button, hit.enabled(), selected, &entry.name)
                });
                let view_image = !entry.folder && (!editable || media(&path));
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
                if editable
                    && hit.has_focus()
                    && ui.input_mut(|i| take_key(i, Modifiers::NONE, Key::F2))
                {
                    intent = Some(Intent::Rename(row.parent, row.index));
                }
                hit.context_menu(|ui| {
                    if ui.button(open_label).clicked() {
                        intent = Some(open());
                        ui.close();
                    }
                    if !entry.folder && !view_image && ui.button("Open preview").clicked() {
                        intent = Some(Intent::Preview(row.parent, row.index));
                        ui.close();
                    }
                    if editable
                        && ui
                            .add_enabled(
                                attach,
                                Button::new(if entry.folder {
                                    "Add folder path to draft"
                                } else {
                                    "Attach to chat"
                                }),
                            )
                            .on_hover_text(if entry.folder {
                                "Add only the project-relative path. No files are attached."
                            } else {
                                "Attach the saved file from disk"
                            })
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
                    if editable {
                        if ui.button("Move to Trash…").clicked() {
                            intent = Some(Intent::Trash(row.parent, row.index));
                            ui.close();
                        }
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
                let tip = if entry.folder && attach {
                    format!(
                        "{}\nShift-click to add only the folder path to the draft",
                        path.display()
                    )
                } else if attach {
                    format!("{}\nShift-click to attach the saved file", path.display())
                } else {
                    path.display().to_string()
                };
                let hit = hit
                    .on_hover_text(tip)
                    .on_hover_cursor(CursorIcon::PointingHand);
                let key = if hit.has_focus() && ui.is_enabled() && !Popup::is_any_open(ui.ctx()) {
                    ui.memory_mut(|m| {
                        m.set_focus_lock_filter(
                            id,
                            EventFilter {
                                horizontal_arrows: true,
                                vertical_arrows: true,
                                ..Default::default()
                            },
                        )
                    });
                    ui.input_mut(|input| {
                        [
                            Key::ArrowUp,
                            Key::ArrowDown,
                            Key::ArrowLeft,
                            Key::ArrowRight,
                            Key::Home,
                            Key::End,
                            Key::PageUp,
                            Key::PageDown,
                            Key::Space,
                            Key::Enter,
                        ]
                        .into_iter()
                        .find(|&k| take_key(input, Modifiers::NONE, k))
                    })
                } else {
                    None
                };
                if let Some(key) = key {
                    let target = match key {
                        Key::ArrowUp => i.checked_sub(1),
                        Key::ArrowDown => Some(i + 1),
                        Key::Home => Some(0),
                        Key::End => Some(count - 1),
                        Key::PageUp => Some(i.saturating_sub(page)),
                        Key::PageDown => Some((i + page).min(count - 1)),
                        Key::ArrowLeft if row.children.is_none() => {
                            (0..i).rev().find(|&j| path_at(j) == parent.path)
                        }
                        Key::ArrowRight if row.children.is_some() => {
                            (i + 1 < count && at(i + 1).parent == row.children).then_some(i + 1)
                        }
                        Key::ArrowLeft | Key::ArrowRight | Key::Space if entry.folder => {
                            intent = Some(open());
                            None
                        }
                        Key::Space => {
                            intent = Some(if active {
                                Intent::Toggle
                            } else {
                                Intent::Preview(row.parent, row.index)
                            });
                            None
                        }
                        Key::Enter => {
                            intent = Some(open());
                            None
                        }
                        _ => None,
                    };
                    if let Some(next) = target.filter(|&j| j < count && j != i) {
                        let path = path_at(next);
                        ui.memory_mut(|m| m.request_focus(rows_id.with(&path)));
                        state.selected = Some(path);
                        ui.scroll_to_rect(
                            rect.translate(vec2(0., (next as f32 - i as f32) * row_height)),
                            None,
                        );
                        let dest = at(next);
                        if showing && !listing(dest.parent).entries[dest.index].folder {
                            intent = Some(Intent::Preview(dest.parent, dest.index));
                        }
                    }
                } else if hit.clicked() {
                    hit.request_focus();
                    if ui.input(|i| i.modifiers.shift) {
                        if attach {
                            intent = Some(attachment());
                        }
                    } else if showing && !entry.folder && !hit.double_clicked() {
                        intent = Some(Intent::Preview(row.parent, row.index));
                    } else {
                        intent = Some(open());
                    }
                }
            }
        });
    intent
}
