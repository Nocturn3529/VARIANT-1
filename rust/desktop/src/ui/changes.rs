#[cfg(target_os = "macos")]
mod actions;
mod diff;
mod history;
mod navigation;
#[cfg(test)]
mod tests;

use super::{sidebar::Manager, *};
use crate::deck::evidence::ReviewTarget;
use crate::workbench::{
    Owner,
    changes::{Change, Changes, List, Patch, Side},
};

const PLUS: Color32 = Color32::from_rgb(171, 211, 180);
const MINUS: Color32 = Color32::from_rgb(239, 170, 162);
const MODIFIED: Color32 = Color32::from_rgb(228, 199, 141);
const ROW: f32 = 36.;

fn side(side: Side) -> &'static str {
    match side {
        Side::Staged => "Staged",
        Side::Working => "Unstaged",
        Side::Committed => "Committed",
    }
}

#[derive(Clone, Default)]
struct Review {
    scope: Option<Side>,
    search: Option<String>,
    exact: Option<ReviewTarget>,
    collapsed: [bool; 2],
    order: navigation::Order,
    folders: std::collections::HashSet<Id>,
    diff: diff::View,
    held: diff::View,
}

impl Review {
    fn expire_target(&mut self) {
        if self
            .exact
            .as_ref()
            .is_some_and(|t| t.lifetime.upgrade().is_none())
        {
            self.exact = None;
        }
    }

    fn paths(&self, files: &[Change], side: Side) -> Vec<usize> {
        if self.scope.is_some_and(|scope| scope != side) {
            return Vec::new();
        }
        let query = self.search.as_deref().unwrap_or("").trim().to_lowercase();
        let mut rows = files
            .iter()
            .enumerate()
            .filter(|(_, file)| {
                file.side == side
                    && match &self.exact {
                        Some(target) => file.path == target.path,
                        None => query.is_empty() || file.path.to_lowercase().contains(&query),
                    }
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        self.order.sort(&mut rows, files);
        rows
    }

    fn sequence(&self, rows: &[Change], held: Option<&Change>) -> Vec<usize> {
        [Side::Working, Side::Staged]
            .into_iter()
            .enumerate()
            .filter(|(slot, _)| !self.collapsed[*slot])
            .flat_map(|(_, kind)| self.paths(rows, kind))
            .filter(|&i| {
                let file = &rows[i];
                Some(file) != held
                    && (self.order != navigation::Order::Folder
                        || !self
                            .folders
                            .contains(&Id::unique((file.side, navigation::directory(&file.path)))))
            })
            .collect()
    }
}

fn review_key() -> Id {
    Id::unique("project Git review state")
}

pub(super) fn focus_list(ctx: &Context, owner: &Owner, epoch: u64, exact: Option<ReviewTarget>) {
    let binding = Id::unique((owner, epoch)).value();
    let review = Review {
        exact,
        ..Default::default()
    };
    ctx.data_mut(|d| d.insert_temp(review_key(), (binding, review)));
}

pub(super) fn show(
    ui: &mut Ui,
    manager: &mut Manager,
    changes: &mut Changes,
    owner: &Owner,
    epoch: u64,
    #[cfg(target_os = "macos")] locked: bool,
) {
    if changes.busy() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.weak("Reading changes…");
        });
        return;
    }
    // Only one project owns Review. Keep its filter and navigation when
    // detaching or docking, without retaining old projects' row maps.
    let key = review_key();
    let binding = Id::unique((owner, epoch)).value();
    let mut review = ui
        .data_mut(|d| d.remove_temp::<(u64, Review)>(key))
        .filter(|(id, _)| *id == binding)
        .map(|(_, state)| state)
        .unwrap_or_default();
    review.expire_target();
    body(
        ui,
        manager,
        changes,
        owner,
        epoch,
        &mut review,
        #[cfg(target_os = "macos")]
        locked,
    );
    if changes.active(owner, epoch) {
        ui.data_mut(|d| d.insert_temp(key, (binding, review)));
    }
}

fn body(
    ui: &mut Ui,
    manager: &mut Manager,
    changes: &mut Changes,
    owner: &Owner,
    epoch: u64,
    review: &mut Review,
    #[cfg(target_os = "macos")] locked: bool,
) {
    let active = changes.active(owner, epoch);
    if active && let Some(state) = changes.history.as_deref_mut() {
        let nav = ui
            .push_id(("review history", owner, epoch), |ui| {
                history::show(ui, state, &mut review.diff)
            })
            .inner;
        match nav {
            Some(history::Nav::Live) => changes.request(owner, epoch, None),
            Some(history::Nav::Load(action)) => changes.browse(owner, epoch, action),
            None => (),
        }
        return;
    }
    let Some(list) = changes.list.as_ref().filter(|_| active) else {
        if let Some(message) = changes.error.filter(|_| active) {
            ui.colored_label(MINUS, message);
        } else {
            ui.weak("Select View to check this chat’s project.");
        }
        let view = ui.button(if active { "Retry" } else { "View" });
        manager.watch("Refresh changes", &view);
        if view.clicked() {
            changes.request(owner, epoch, None);
            ui.ctx().request_repaint();
        }
        if active && ui.button("Branches & commits").clicked() {
            changes.browse(owner, epoch, history::Action::Open);
        }
        return;
    };

    ui.spacing_mut().item_spacing.y = 0.;
    #[cfg(not(target_os = "macos"))]
    ui.weak("Read-only Git review");
    #[cfg(target_os = "macos")]
    if changes.reviewing_change() {
        actions::show(ui, changes, owner, epoch, locked);
        return;
    }
    let mut back = false;
    let mut choice = None;
    let scope = review.scope;
    let (refresh, list_requested, browse) =
        toolbar(ui, manager, list, review, changes.patch.is_some());
    if browse {
        review.diff.reset();
        changes.browse(owner, epoch, history::Action::Open);
        return;
    }
    if refresh {
        changes.refresh(owner, epoch, changes.live.context());
        ui.ctx().request_repaint();
        return;
    }
    if let Some(message) = changes.error {
        ui.colored_label(MINUS, message);
    }
    if let Some(patch) = &changes.patch {
        back = list_requested
            || scope != review.scope
            || file_header(ui, &patch.file, Some(patch)).clicked();
        if !back {
            #[cfg(target_os = "macos")]
            if actions::show(ui, changes, owner, epoch, locked) {
                return;
            }
            paired(
                ui,
                manager,
                changes,
                review,
                owner,
                epoch,
                #[cfg(target_os = "macos")]
                locked,
            );
        }
    } else {
        if list_requested {
            review.exact = None;
            review.search = if review.search.is_some() {
                None
            } else {
                Some(String::new())
            };
        }
        if let Some(patch) = &changes.live.held {
            let mut clear = false;
            ui.horizontal(|ui| {
                clear = ui.small_button("Unpin").clicked();
                ui.add(Label::new(format!("Compare with {}", patch.file.path)).truncate());
            });
            if clear {
                changes.live.hold(None);
            }
        }
        choice = paths(ui, manager, list, review, list_requested);
    }
    if back || choice.is_some() {
        review.diff.reset();
        if back {
            changes.live.cancel(false);
            changes.patch = None;
        } else {
            changes.request(owner, epoch, choice);
        }
        ui.ctx().request_repaint();
    }
}

fn paired(
    ui: &mut Ui,
    manager: &mut Manager,
    changes: &mut Changes,
    review: &mut Review,
    owner: &Owner,
    epoch: u64,
    #[cfg(target_os = "macos")] locked: bool,
) {
    let Some(list) = &changes.list else {
        return;
    };
    let Some(current) = &changes.patch else {
        return;
    };
    let mut context = changes.live.context();
    let mut pin = false;
    let pinned = changes.live.held.is_some();
    let mut next = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.;
        if let Some(index) = list.rows.iter().position(|f| f == &current.file) {
            let order = review.sequence(&list.rows, changes.live.held.as_ref().map(|p| &p.file));
            next = navigation::files(ui, &order, index);
        }
        let hold = ui
            .small_button(if pinned { "Unpin" } else { "Pin diff" })
            .on_hover_text(if pinned {
                "Keep only the current diff"
            } else {
                "Keep this diff open while choosing a second file"
            });
        manager.watch(if pinned { "Unpin diff" } else { "Pin diff" }, &hold);
        pin = hold.clicked();
        ComboBox::from_id_salt("working context")
            .width(76.)
            .selected_text(format!("{context} lines"))
            .show_ui(ui, |ui| {
                for n in [3, 15, 60, 250, 1000] {
                    ui.selectable_value(&mut context, n, format!("{n} context lines"));
                }
            });
    });
    if let Some(index) = next {
        review.diff.reset();
        changes.request(owner, epoch, Some(index));
        ui.ctx().request_repaint();
        return;
    }
    if pin {
        if pinned {
            changes.live.hold(None);
        } else {
            changes.live.hold(changes.patch.take());
            review.held = std::mem::take(&mut review.diff);
        }
        ui.ctx().request_repaint();
        return;
    }
    if context != changes.live.context() {
        changes.refresh(owner, epoch, context);
        review.diff.reset();
        review.held.reset();
        ui.ctx().request_repaint();
        return;
    }
    let mut area = ui.available_rect_before_wrap();
    if let Some(held) = &changes.live.held {
        let top = Rect::from_min_max(area.min, area.right_center());
        area.min.y = top.bottom();
        let mut panel = sub(ui, top, ("held diff", &held.file.path, held.file.side));
        panel.add(
            Label::new(format!(
                "Pinned · {} · {}",
                side(held.file.side),
                held.file.path
            ))
            .truncate(),
        );
        review.held.show(&mut panel, held);
        if let Some(index) = review.held.jump {
            changes.live.jump = list.jump(held, index);
        }
    }
    let mut panel = sub(
        ui,
        area,
        ("current diff", &current.file.path, current.file.side),
    );
    #[cfg(target_os = "macos")]
    if let Some(header) =
        review
            .diff
            .render(&mut panel, current, !locked && changes.error.is_none())
        && let Some(op) = current.intent.as_ref().and_then(|i| i.hunk(header))
    {
        changes.review_change(Some(op));
        ui.ctx().request_repaint();
        return;
    }
    #[cfg(not(target_os = "macos"))]
    review.diff.show(&mut panel, current);
    if let Some(index) = review.diff.jump {
        changes.live.jump = list.jump(current, index);
    }
}

fn toolbar(
    ui: &mut Ui,
    manager: &mut Manager,
    list: &List,
    review: &mut Review,
    patch: bool,
) -> (bool, bool, bool) {
    let bar = ui.allocate_space(vec2(ui.available_width(), 34.)).1;
    let p = ui.painter().clone();
    let button =
        |x: f32| Rect::from_center_size(bar.right_center() - vec2(x, 0.), Vec2::splat(26.));
    let refresh = tool(ui, "Refresh changes", button(13.), Icon::Refresh, false);
    manager.watch("Refresh changes", &refresh);
    let label = if patch {
        "All changes"
    } else {
        "Filter changed files"
    };
    let list_button = tool(
        ui,
        label,
        button(41.),
        if patch { Icon::List } else { Icon::Search },
        !patch && review.search.is_some(),
    );
    if patch {
        manager.watch("All changes", &list_button);
    }
    let mut r = bar.shrink2(vec2(0., 3.));
    let caption = review.scope.map_or("Uncommitted", side);
    let wide = bar.width() >= 310.;
    let left = if wide { 25. } else { 6. };
    let name = p.layout_no_wrap(caption.into(), semibold(12.), PAPER);
    r.max.x = (r.left() + name.size().x + left + 21.).min(bar.right() - 57.);
    let pick = ui
        .interact(r, ui.make_persistent_id("review scope"), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    pick.widget_info(|| {
        WidgetInfo::labeled(
            Role::Button,
            pick.enabled(),
            format!("Choose review scope · {caption}"),
        )
    });
    if pick.hovered() || pick.has_focus() {
        p.rect_filled(r, 0., RAISED);
    }
    if wide {
        symbol(
            &p,
            r.left_center() + vec2(11., 0.),
            Icon::Changes,
            SECONDARY,
        );
    }
    p.with_clip_rect(r).galley(
        r.left_center() + vec2(left, -name.size().y * 0.5),
        name,
        PAPER,
    );
    symbol(
        &p,
        r.right_center() - vec2(10., 0.),
        Icon::ChevronDown,
        SECONDARY,
    );
    let mut browse = false;
    Popup::menu(&pick).show(|ui| {
        ui.spacing_mut().item_spacing.y = 3.;
        ui.set_width(188.);
        for scope in [None, Some(Side::Working), Some(Side::Staged)] {
            let count = list
                .rows
                .iter()
                .filter(|row| scope.is_none_or(|s| s == row.side))
                .count();
            let text = format!("{}   {count}", scope.map_or("Uncommitted", side));
            if ui
                .selectable_value(&mut review.scope, scope, text)
                .clicked()
            {
                review.collapsed = [false; 2];
                ui.close();
            }
        }
        ui.separator();
        if ui.button("Branches & commits…").clicked() {
            browse = true;
            ui.close();
        }
        if !patch {
            ui.separator();
            review.order.options(ui);
        }
        ui.weak("Saved files only\nNo custom filters or submodules");
    });
    let branch = Rect::from_min_max(
        pos2(r.right() + 6., r.top()),
        pos2(bar.right() - 58., r.bottom()),
    );
    if branch.width() >= 19. {
        let select = ui.interact(branch, ui.scope_id().with("review branch"), Sense::click());
        if select.hovered() || select.has_focus() {
            p.rect_filled(branch, 0., RAISED);
        }
        symbol(&p, branch.left_center() + vec2(7., 0.), Icon::Branch, MUTED);
        let full = if list.initial() {
            format!("{} · No commits", list.branch())
        } else {
            list.branch().into()
        };
        if branch.width() >= 42. {
            fit(
                &p,
                Rect::from_min_max(branch.min + vec2(19., 0.), branch.max),
                &full,
                12.,
                MUTED,
            );
        }
        select.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                select.enabled(),
                format!("Browse branches and commits · {full}"),
            )
        });
        browse |= select
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(format!("Branches & commits · {full}"))
            .clicked();
    }
    (refresh.clicked(), list_button.clicked(), browse)
}

fn paths(
    ui: &mut Ui,
    _manager: &mut Manager,
    list: &List,
    review: &mut Review,
    focus: bool,
) -> Option<usize> {
    if let Some(target) = &review.exact {
        let clear = ui
            .horizontal_wrapped(|ui| {
                ui.add(Label::new(RichText::new("Current Git changes · Exact path").weak()).wrap());
                ui.small_button("Clear filter").clicked()
            })
            .inner;
        ui.add(Label::new(RichText::new(&target.path).monospace()).truncate())
            .on_hover_text(&target.path);
        ui.add_space(6.);
        if clear {
            review.exact = None;
        }
    }
    if let Some(query) = &mut review.search {
        let field = ui.add(
            TextEdit::singleline(query)
                .hint_text("Filter changed files")
                .desired_width(f32::INFINITY)
                .char_limit(256),
        );
        if focus {
            field.request_focus();
        }
        ui.add_space(6.);
    }
    let mut choice = None;
    ScrollArea::vertical()
        .id_salt((
            "changed paths",
            review.scope,
            &review.search,
            review.exact.as_ref().map(|t| &t.path),
            review.order,
        ))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut found = false;
            for (slot, kind) in [Side::Working, Side::Staged].into_iter().enumerate() {
                let indices = review.paths(&list.rows, kind);
                if indices.is_empty() {
                    continue;
                }
                found = true;
                let closed = &mut review.collapsed[slot];
                let (r, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 28.), Sense::click());
                let caption = format!("{}  {}", side(kind), indices.len());
                response.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, response.enabled(), &caption)
                });
                if response.hovered() || response.has_focus() {
                    ui.painter().rect_filled(r, 0., PANEL);
                }
                if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    *closed = !*closed;
                }
                symbol(
                    ui.painter(),
                    r.left_center() + vec2(10., 0.),
                    chevron(!*closed),
                    MUTED,
                );
                ui.painter().text(
                    r.left_center() + vec2(23., 0.),
                    Align2::LEFT_CENTER,
                    caption,
                    semibold(12.),
                    SECONDARY,
                );
                if *closed {
                    continue;
                }
                let dir = |i: &usize| navigation::directory(&list.rows[*i].path);
                let grouped = review.order == navigation::Order::Folder;
                for group in indices.chunk_by(|a, b| !grouped || dir(a) == dir(b)) {
                    if grouped {
                        let folder = dir(&group[0]);
                        let key = Id::unique((kind, folder));
                        let open = !review.folders.contains(&key);
                        if navigation::folder(ui, folder, group.len(), open) {
                            if open {
                                review.folders.insert(key);
                            } else {
                                review.folders.remove(&key);
                            }
                        }
                        if !open {
                            continue;
                        }
                    }
                    choice = group_rows(ui, _manager, list, group).or(choice);
                }
            }
            if !found {
                ui.add_space(14.);
                ui.weak(if review.exact.is_some() {
                    "No current change at this exact path in this scope."
                } else if list.rows.is_empty() {
                    "No local file changes"
                } else if review
                    .search
                    .as_deref()
                    .is_some_and(|q| !q.trim().is_empty())
                {
                    "No matching files"
                } else {
                    "No changes in this scope"
                });
            }
        });
    choice
}

fn group_rows(ui: &mut Ui, _manager: &mut Manager, list: &List, group: &[usize]) -> Option<usize> {
    let area = ui
        .allocate_space(vec2(ui.available_width(), ROW * group.len() as f32))
        .1;
    let visible = ui.clip_rect().intersect(area);
    let start = ((visible.top() - area.top()) / ROW).floor().max(0.) as usize;
    let end = ((visible.bottom() - area.top()) / ROW).ceil().max(0.) as usize;
    let mut choice = None;
    for (i, &index) in group.iter().enumerate().take(end).skip(start) {
        let rect =
            Rect::from_min_size(area.min + vec2(0., i as f32 * ROW), vec2(area.width(), ROW));
        let mut row = sub(ui, rect, ("changed file", index));
        let hit = file_header(&mut row, &list.rows[index], None);
        #[cfg(feature = "smoke")]
        _manager.watch(&format!("Changed path {index}"), &hit);
        if hit.clicked() {
            choice = Some(index);
        }
    }
    choice
}

fn chevron(open: bool) -> Icon {
    if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    }
}

fn file_header(ui: &mut Ui, file: &Change, patch: Option<&Patch>) -> Response {
    file_row(ui, file, patch, None)
}

fn file_row(
    ui: &mut Ui,
    file: &Change,
    patch: Option<&Patch>,
    counts: Option<(u64, u64)>,
) -> Response {
    let row = ui.allocate_space(vec2(ui.available_width(), ROW)).1;
    let p = ui.painter().clone();
    let menu = Rect::from_center_size(row.right_center() - vec2(15., 0.), Vec2::splat(26.));
    let mut r = row;
    r.max.x = menu.left();
    let hit = ui.interact(
        r,
        ui.make_persistent_id((file.side, &file.path)),
        Sense::click(),
    );
    p.rect_filled(
        row,
        0.,
        if hit.hovered() || hit.has_focus() {
            RAISED
        } else {
            PANEL
        },
    );
    p.hline(row.x_range(), row.top(), Stroke::new(1., SOFT_LINE));
    symbol(
        &p,
        r.left_center() + vec2(10., 0.),
        chevron(patch.is_some()),
        MUTED,
    );
    let mut path = r.shrink2(vec2(5., 0.));
    if r.width() > 175. {
        symbol(&p, r.left_center() + vec2(31., 0.), Icon::File, MUTED);
        path.min.x = r.left() + 44.;
    } else {
        path.min.x = r.left() + 23.;
    }
    let mut badge = |value: String, color| {
        let drawn = p.text(
            path.right_center(),
            Align2::RIGHT_CENTER,
            value,
            FontId::monospace(11.),
            color,
        );
        path.max.x = drawn.left() - 6.;
    };
    let totals = counts.or_else(|| patch.map(|data| (data.added as u64, data.removed as u64)));
    if let Some((added, removed)) = totals {
        if removed > 0 {
            badge(format!("−{removed}"), MINUS);
        }
        if added > 0 {
            badge(format!("+{added}"), PLUS);
        }
    }
    if totals.unwrap_or_default() == (0, 0) {
        let color = match file.status {
            "New" | "Added" => PLUS,
            "Deleted" | "Conflict" => MINUS,
            _ => MODIFIED,
        };
        badge(file.status.into(), color);
    }
    path_label(&p, path, &file.path);
    let title = format!("{} · {} · {}", file.path, side(file.side), file.status);
    hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), &title));
    let more = tool(ui, "File actions", menu, Icon::More, false);
    Popup::menu(&more).show(|ui| {
        ui.label(RichText::new(format!("{} · {}", side(file.side), file.status)).weak());
        if ui.button("Copy relative path").clicked() {
            ui.ctx().copy_text(file.path.clone());
            ui.close();
        }
        if let Some(patch) = patch
            && !patch.lines.is_empty()
            && ui.button("Copy diff").clicked()
        {
            ui.ctx().copy_text(patch.lines.join("\n"));
            ui.close();
        }
    });
    hit.on_hover_text(title)
        .on_hover_cursor(CursorIcon::PointingHand)
}

fn path_label(p: &Painter, rect: Rect, path: &str) {
    let path = path.trim_end_matches('/');
    let (dir, file) = path.split_at(path.rfind('/').map_or(0, |i| i + 1));
    let mut job = text::LayoutJob::simple_singleline(file.into(), semibold(12.), PAPER);
    job.wrap.max_width = rect.width().max(1.);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let name = p.layout_job(job);
    let x = if !dir.is_empty() && rect.width() - name.size().x > 29. {
        let folder = p.layout_no_wrap(dir.to_owned(), FontId::proportional(12.), MUTED);
        let width = folder.size().x.min(rect.width() - name.size().x);
        let dir_rect = Rect::from_min_size(rect.min, vec2(width, rect.height()));
        fit(p, dir_rect, dir, 12., MUTED);
        dir_rect.right()
    } else {
        rect.left()
    };
    p.with_clip_rect(rect)
        .galley(pos2(x, rect.center().y - name.size().y * 0.5), name, PAPER);
}
