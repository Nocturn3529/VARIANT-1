use super::*;
pub(super) use crate::workbench::changes::history::Action;
use crate::workbench::changes::history::{
    Branch, Commit, Comparison, History, MAX_COMMITS, Range, Totals,
};

pub(super) enum Nav {
    Live,
    Load(Action),
}

pub(super) fn show(ui: &mut Ui, state: &mut History, folds: &mut diff::View) -> Option<Nav> {
    ui.spacing_mut().item_spacing.y = 3.;
    let patch = state.patch.is_some();
    let files = state.comparison.is_some();
    let (back, title) = if patch {
        ("All files", "Diff")
    } else if files {
        ("History", "Compare")
    } else {
        ("Changes", "History")
    };
    let mut back_hit = false;
    let mut reset = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.;
        back_hit = ui
            .button(back)
            .on_hover_text(format!("Back to {back}"))
            .clicked();
        let r = ui.allocate_space(vec2(ui.available_width(), 26.)).1;
        fit_font(
            ui.painter(),
            Rect::from_min_max(r.min, r.max - vec2(27., 0.)),
            title,
            semibold(12.),
            PAPER,
        );
        let button = Rect::from_center_size(r.right_center() - vec2(13., 0.), Vec2::splat(26.));
        reset = tool(
            ui,
            "Refresh branches and reset selection",
            button,
            Icon::Refresh,
            false,
        )
        .clicked();
    });
    if back_hit || reset {
        folds.reset();
        if reset {
            return Some(Nav::Load(Action::Open));
        }
        state.error = None;
        if !files {
            return Some(Nav::Live);
        }
        if state.patch.take().is_none() {
            state.comparison = None;
        }
        ui.ctx().request_repaint();
        return None;
    }
    if let Some(message) = state.error {
        ui.colored_label(MINUS, message);
    }
    if state.catalog.branches.is_empty() {
        if state.error.is_none() {
            ui.weak("No commits yet.");
        }
        return None;
    }
    let action = if let Some(comparison) = &state.comparison {
        if let Some(patch) = state.patch.as_ref() {
            let index = comparison.preview?;
            let mut context = state.context;
            let key = ui.make_persistent_id("committed file filter");
            let query = ui.data(|d| d.get_temp::<String>(key)).unwrap_or_default();
            let paths = matching(comparison, &query);
            let mut file = None;
            ui.horizontal_wrapped(|ui| {
                file = navigation::files(ui, &paths, index);
                ComboBox::from_id_salt("commit context")
                    .width(138.)
                    .selected_text(format!("{context} context lines"))
                    .show_ui(ui, |ui| {
                        for count in [3, 15, 60, 250, 1000] {
                            ui.selectable_value(
                                &mut context,
                                count,
                                format!("{count} context lines"),
                            );
                        }
                    });
            });
            if file.is_some() || context != state.context {
                folds.reset();
                return Some(Nav::Load(Action::Preview(file.unwrap_or(index), context)));
            }
            ui.spacing_mut().item_spacing.y = 0.;
            if file_header(ui, &patch.file, Some(patch)).clicked() {
                state.patch = None;
                folds.reset();
                ui.ctx().request_repaint();
            } else {
                ui.push_id(("historical patch", &patch.file.path, context), |ui| {
                    folds.show(ui, patch)
                });
            }
            None
        } else {
            files_view(ui, state, comparison)
        }
    } else {
        timeline(ui, state)
    };
    if action.is_some() {
        folds.reset();
    }
    action.map(Nav::Load)
}

fn name(b: &Branch) -> String {
    if b.remote {
        format!("{} · remote", b.name)
    } else if b.current {
        format!("{} · current", b.name)
    } else {
        b.name.clone()
    }
}

fn pick(ui: &mut Ui, branches: &[Branch], current: &mut Option<usize>, base: bool) {
    let kind = if base { "Base" } else { "Branch" };
    let active = current.and_then(|i| branches.get(i));
    let text = active.map_or_else(|| "Choose…".into(), name);
    let label = format!("{kind}   {text}");
    let hit = ui
        .add_sized(
            [ui.available_width(), 24.],
            Button::new(&label).truncate().right_text("▾"),
        )
        .on_hover_text(&label);
    Popup::menu(&hit)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_width(255.);
            ui.strong(if base {
                "Comparison base"
            } else {
                "Browse branch"
            });
            let key = ui.make_persistent_id(("filter branches", kind));
            let mut filter = ui
                .data_mut(|d| d.remove_temp::<String>(key))
                .unwrap_or_default();
            ui.add(
                TextEdit::singleline(&mut filter)
                    .hint_text("Search branches")
                    .char_limit(128)
                    .desired_width(f32::INFINITY),
            );
            let query = filter.trim().to_lowercase();
            ui.data_mut(|d| d.insert_temp(key, filter));
            if base
                && ui
                    .selectable_value(current, None, "No comparison base")
                    .clicked()
            {
                ui.close();
            }
            let matches = branches
                .iter()
                .enumerate()
                .filter(|(_, b)| query.is_empty() || b.name.to_lowercase().contains(&query))
                .collect::<Vec<_>>();
            if matches.is_empty() {
                ui.weak("No matching branches");
            }
            ScrollArea::vertical()
                .max_height(255.)
                .id_salt(("branch menu", kind, query))
                .show_rows(ui, 24., matches.len(), |ui, range| {
                    for offset in range {
                        let (i, b) = matches[offset];
                        let text = name(b);
                        if ui
                            .add_sized(
                                [ui.available_width(), 24.],
                                Button::selectable(*current == Some(i), &text).truncate(),
                            )
                            .on_hover_text(format!("{text}\n{}", b.oid))
                            .clicked()
                        {
                            *current = Some(i);
                            ui.close();
                        }
                    }
                });
        });
}

fn timeline(ui: &mut Ui, state: &mut History) -> Option<Action> {
    let mut action = None;
    let count = state.selected.len();
    if count > 0 {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.;
            let width = ui.available_width();
            if ui
                .add_sized(
                    [width - 29., 26.],
                    Button::new(format!("Compare {count} selected")).truncate(),
                )
                .clicked()
            {
                action = Some(Action::Selected);
            }
            let clear = ui.allocate_space(Vec2::splat(26.)).1;
            if tool(ui, "Clear selection", clear, Icon::Close, false).clicked() {
                state.clear_selection();
            }
        });
    }
    let scroll_id = (
        "commit history",
        state.scope.tip,
        state.scope.base,
        state.scope.range as u8,
    );
    ScrollArea::vertical()
        .id_salt(scroll_id)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut scope = state.scope;
            let mut branch = Some(scope.tip);
            pick(ui, &state.catalog.branches, &mut branch, false);
            pick(ui, &state.catalog.branches, &mut scope.base, true);
            scope.tip = branch.unwrap_or_default();
            if scope.tip != state.scope.tip || scope.base != state.scope.base {
                scope.range = if scope.base.is_some_and(|i| i != scope.tip) {
                    Range::Unique
                } else {
                    Range::Full
                };
            }
            let labels = [
                (Range::Unique, "Since common ancestor"),
                (Range::Full, "Full branch history"),
                (Range::All, "All branches"),
            ];
            ComboBox::from_id_salt("commit range")
                .width(ui.available_width())
                .selected_text(labels.iter().find(|(r, _)| *r == scope.range).unwrap().1)
                .show_ui(ui, |ui| {
                    for (range, caption) in labels {
                        ui.add_enabled_ui(range != Range::Unique || state.common.is_some(), |ui| {
                            ui.selectable_value(&mut scope.range, range, caption);
                        });
                    }
                });
            if scope != state.scope {
                action = Some(Action::Browse(scope));
                return;
            }
            if let Some(count) = state.count {
                if ui
                    .add_sized(
                        [ui.available_width(), 25.],
                        Button::new(format!("All commits   {count}")).truncate(),
                    )
                    .on_hover_text("Compare this branch to its common ancestor with the base")
                    .clicked()
                {
                    action = Some(Action::Branch);
                }
            } else if scope.base.is_none() {
                ui.weak("Choose a base to compare the branch.");
            }
            let key = ui.make_persistent_id(("commit search", scroll_id));
            let mut filter = ui
                .data_mut(|d| d.remove_temp::<String>(key))
                .unwrap_or_default();
            ui.add(
                TextEdit::singleline(&mut filter)
                    .hint_text("Filter loaded commits")
                    .desired_width(f32::INFINITY)
                    .char_limit(128),
            )
            .on_hover_text("Search loaded commit messages, IDs, authors and dates");
            let query = filter.trim().to_lowercase();
            ui.data_mut(|d| d.insert_temp(key, filter));
            let visible = filtered_commits(&state.commits, &query);
            if state.commits.is_empty() && state.error.is_none() {
                ui.weak(if state.scope.range == Range::Unique {
                    "No commits since the common ancestor."
                } else {
                    "No commits yet."
                });
            } else if !query.is_empty() {
                let hidden = state
                    .selected
                    .iter()
                    .filter(|i| visible.binary_search(i).is_err())
                    .count();
                let mut text = format!("{} of {} loaded", visible.len(), state.commits.len());
                if hidden > 0 {
                    text.push_str(&format!(" · {hidden} selected outside filter"));
                }
                ui.label(RichText::new(text).size(11.).color(MUTED));
            } else {
                ui.label(
                    RichText::new("Select commits · Shift-click for a range")
                        .size(11.)
                        .color(MUTED),
                );
            }
            ui.spacing_mut().item_spacing.y = 0.;
            let height = 54.;
            let area = ui
                .allocate_space(vec2(ui.available_width(), height * visible.len() as f32))
                .1;
            let first = ((ui.clip_rect().top() - area.top()) / height).floor() as usize;
            let last = ((ui.clip_rect().bottom() - area.top()) / height).ceil() as usize;
            for (offset, &index) in visible.iter().enumerate().take(last).skip(first) {
                let rect = Rect::from_min_size(
                    area.min + vec2(0., offset as f32 * height),
                    vec2(area.width(), height),
                );
                if commit_row(
                    ui,
                    rect,
                    &state.commits[index],
                    state.selected.binary_search(&index).is_ok(),
                ) {
                    let extend = ui.input(|i| i.modifiers.shift);
                    if !query.is_empty() && extend {
                        state.extend_visible(index, &visible);
                    } else {
                        state.toggle(index, extend);
                    }
                }
            }
            if state.more {
                if state.commits.len() >= MAX_COMMITS {
                    ui.weak("Showing the first 10,000 commits.");
                } else if ui
                    .add_sized(
                        [ui.available_width(), 28.],
                        Button::new("Load more commits"),
                    )
                    .clicked()
                {
                    action = Some(Action::More);
                }
            }
        });
    action
}

fn filtered_commits(commits: &[Commit], query: &str) -> Vec<usize> {
    commits
        .iter()
        .enumerate()
        .filter_map(|(i, commit)| {
            (query.is_empty()
                || commit.oid.contains(query)
                || commit.subject.to_lowercase().contains(query)
                || commit.author.to_lowercase().contains(query)
                || commit.date.to_lowercase().contains(query))
            .then_some(i)
        })
        .collect()
}

fn commit_row(ui: &mut Ui, r: Rect, commit: &Commit, selected: bool) -> bool {
    let response = ui.interact(r, ui.scope_id().with(&commit.oid), Sense::click());
    let p = ui.painter();
    if selected || response.has_focus() || response.hovered() {
        p.rect_filled(r, 0., if selected { RAISED } else { PANEL });
    }
    p.hline(r.x_range(), r.top(), Stroke::new(1., SOFT_LINE));
    let check = Rect::from_min_size(r.min + vec2(4., 7.), Vec2::splat(12.));
    p.rect_stroke(
        check,
        0.,
        Stroke::new(1., if selected { PLUS } else { MUTED }),
        StrokeKind::Inside,
    );
    if selected {
        p.rect_filled(check.shrink(3.), 0., PLUS);
    }
    let line =
        |y: f32| Rect::from_min_max(r.min + vec2(21., y), r.right_top() + vec2(-3., y + 16.));
    let title = if commit.subject.is_empty() {
        "(No subject)"
    } else {
        &commit.subject
    };
    fit_font(p, line(4.), title, semibold(12.), PAPER);
    let detail = format!("{}  ·  {}", commit.author, commit.date);
    fit(p, line(20.), &detail, 11., MUTED);
    let mut tag = commit.oid[..9].to_owned();
    if commit.merge {
        tag.push_str("  merge");
    }
    let mut hash = line(35.);
    let totals = commit
        .totals
        .map_or_else(|| "Totals unavailable".into(), summary);
    if let Some(t) = commit.totals {
        for (value, tint) in [
            (format!("−{}", t.removed), MINUS),
            (format!("+{}", t.added), PLUS),
        ] {
            let text = p.layout_no_wrap(value, FontId::monospace(11.), tint);
            if hash.width() < text.size().x + 44. {
                break;
            }
            hash.max.x -= text.size().x;
            p.galley(
                hash.right_center() - vec2(0., text.size().y / 2.),
                text,
                tint,
            );
            hash.max.x -= 6.;
        }
    }
    fit_font(p, hash, &tag, FontId::monospace(11.), SECONDARY);
    let description = format!("{title}\n{detail}\n{}\n{totals}", commit.oid);
    response.widget_info(|| {
        WidgetInfo::selected(Role::CheckBox, response.enabled(), selected, &description)
    });
    response.context_menu(|ui| {
        if ui.button("Copy commit ID").clicked() {
            ui.ctx().copy_text(commit.oid.clone());
            ui.close();
        }
    });
    response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(description)
        .clicked()
}

fn summary(totals: Totals) -> String {
    let suffix = if totals.binary > 0 {
        format!(" · {} binary", totals.binary)
    } else {
        String::new()
    };
    let noun = if totals.files == 1 { "file" } else { "files" };
    format!(
        "{} {noun}  ·  +{}  −{}{suffix}",
        totals.files, totals.added, totals.removed
    )
}

fn matching(comparison: &Comparison, filter: &str) -> Vec<usize> {
    let query = filter.trim().to_lowercase();
    comparison
        .files
        .iter()
        .enumerate()
        .filter_map(|(i, file)| {
            (query.is_empty()
                || file.change.path.to_lowercase().contains(&query)
                || file
                    .original()
                    .is_some_and(|s| s.to_lowercase().contains(&query)))
            .then_some(i)
        })
        .collect()
}

fn files_view(ui: &mut Ui, state: &History, comparison: &Comparison) -> Option<Action> {
    let title = if comparison.selected {
        format!("{} selected · first-parent edits", state.selected.len())
    } else {
        let tip = &state.catalog.branches[state.scope.tip];
        let base = &state.catalog.branches[state.scope.base?];
        format!(
            "{} · net changes since branching from {}",
            name(tip),
            name(base)
        )
    };
    ui.add(Label::new(RichText::new(&title).strong()).truncate())
        .on_hover_text(title);
    ui.label(summary(comparison.totals));
    if comparison.files.is_empty() {
        ui.weak("No file changes.");
        return None;
    }
    let key = ui.make_persistent_id("committed file filter");
    let mut filter = ui
        .data_mut(|d| d.remove_temp::<String>(key))
        .unwrap_or_default();
    ui.add(
        TextEdit::singleline(&mut filter)
            .hint_text("Filter changed files")
            .char_limit(256)
            .desired_width(f32::INFINITY),
    );
    let paths = matching(comparison, &filter);
    let query = filter.trim().to_lowercase();
    ui.data_mut(|d| d.insert_temp(key, filter));
    if paths.is_empty() {
        ui.weak("No matching files");
    }
    ui.spacing_mut().item_spacing.y = 0.;
    let mut action = None;
    ScrollArea::vertical()
        .id_salt(("comparison files", query))
        .auto_shrink([false, false])
        .show_rows(ui, ROW, paths.len(), |ui, range| {
            for offset in range {
                let index = paths[offset];
                let file = &comparison.files[index];
                let hit = ui
                    .push_id(index, |ui| {
                        file_row(
                            ui,
                            &file.change,
                            None,
                            Some((file.totals.added, file.totals.removed)),
                        )
                    })
                    .inner;
                let hit = if let Some(old) = file.original() {
                    hit.on_hover_text(format!("Renamed from {old}"))
                } else {
                    hit
                };
                if hit.clicked() {
                    action = Some(Action::Preview(index, state.context.max(3)));
                }
            }
        });
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtered_range_selects_only_the_displayed_commits_and_never_renumbers_them() {
        let mut history = History::default();
        for text in ["Fix Alpha", "unrelated", "fix Beta", "other", "fix 中文"] {
            let number = history.commits.len() + 1;
            history.commits.push(Commit {
                oid: format!("{number:040x}"),
                parent: None,
                author: "Élodie".into(),
                subject: text.into(),
                date: "2026-12-25 UTC".into(),
                merge: false,
                totals: None,
            });
        }
        let shown = filtered_commits(&history.commits, "fix");
        assert_eq!(shown, [0, 2, 4]);
        history.toggle(0, false);
        history.extend_visible(4, &shown);
        assert_eq!(history.selected, shown);
        history.extend_visible(3, &shown);
        assert_eq!(history.selected, shown);
        assert_eq!(filtered_commits(&history.commits, "élodie").len(), 5);
        assert_eq!(filtered_commits(&history.commits, "中文"), [4]);
        assert_eq!(filtered_commits(&history.commits, "00003"), [2]);
        assert_eq!(filtered_commits(&history.commits, "25 utc").len(), 5);
    }
}
