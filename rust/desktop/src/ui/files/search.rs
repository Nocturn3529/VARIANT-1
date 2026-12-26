use super::*;
use crate::workbench::search::Search;

pub(super) fn show(ui: &mut Ui, manager: &mut Manager, search: &mut Search) -> Option<Intent> {
    search.poll();
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.), Sense::hover());
    let close = Rect::from_center_size(bar.right_center() - vec2(12., 0.), Vec2::splat(24.));
    fit_font(
        ui.painter(),
        bar.with_max_x(close.left()),
        "Search project",
        semibold(12.),
        PAPER,
    );
    let back = tool(ui, "Back to file tree", close, Icon::Close, false);
    manager.watch("Back to file tree", &back);
    if back.clicked() {
        return Some(Intent::Search);
    }
    let mode = search.text;
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut search.text, false, "Paths");
        let text = ui.selectable_value(&mut search.text, true, "Text");
        manager.watch("Search file contents", &text);
    });
    if search.text != mode {
        search.clear();
        search.focus = true;
    }
    let pending = search.pending();
    let field = ui.add_enabled(
        !pending,
        TextEdit::singleline(&mut search.query)
            .hint_text(if search.text {
                "Exact text on disk"
            } else {
                "Filename or path"
            })
            .desired_width(f32::INFINITY)
            .char_limit(160),
    );
    manager.watch("Project query", &field);
    if std::mem::take(&mut search.focus) {
        field.request_focus();
    }
    if field.changed() {
        search.clear();
    }
    let submit = ui
        .horizontal_wrapped(|ui| {
            if pending {
                ui.spinner();
                if ui.button("Stop").clicked() {
                    search.clear();
                    search.notice = Some("Search stopped.");
                }
                ui.ctx().request_repaint_after(Duration::from_millis(40));
                false
            } else {
                let ok = !search.query.trim().is_empty();
                let go = ui.add_enabled(ok, Button::new("Search"));
                manager.watch("Run project search", &go);
                go.clicked()
                    || (ok
                        && field.enabled()
                        && field.lost_focus()
                        && ui.input(|i| i.key_pressed(Key::Enter)))
            }
        })
        .inner;
    if submit {
        return Some(Intent::Submit);
    }
    if let Some(notice) = search.notice {
        ui.weak(notice);
    }
    let Some(report) = &search.results else {
        if !pending {
            let note = if search.text {
                "Search saved UTF-8 files, including unopened folders. Case sensitive."
            } else {
                "Match project paths, including unopened folders. Ignores case."
            };
            ui.add(Label::new(RichText::new(note).size(11.5).color(SECONDARY)).wrap());
            ui.add(
                Label::new(
                    RichText::new(
                        "Skips hidden items, links and common build folders. Up to 250 results.",
                    )
                    .size(11.)
                    .color(MUTED),
                )
                .wrap(),
            );
        }
        return None;
    };
    let label = if report.hits.is_empty() {
        "No matches".to_string()
    } else {
        format!("{} found", report.hits.len())
    };
    ui.label(
        RichText::new(format!("{label} · {} files", report.files))
            .color(SECONDARY)
            .size(11.5),
    );
    if report.partial {
        ui.add(
            Label::new(
                RichText::new("Some files were skipped or a limit was reached.")
                    .color(MUTED)
                    .size(11.),
            )
            .wrap(),
        );
    }
    ui.separator();
    let mut intent = None;
    ui.spacing_mut().item_spacing.y = 0.;
    let height = if search.text { 58. } else { 41. };
    ScrollArea::vertical()
        .id_salt(("project results", search.text, &search.query))
        .min_scrolled_height(1.)
        .show_rows(ui, height, report.hits.len(), |ui, range| {
            for i in range {
                let result = &report.hits[i];
                let path = result.file.relative();
                let (row, hit) =
                    ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
                let p = ui.painter_at(row);
                if hit.hovered() || hit.has_focus() {
                    p.rect_filled(row, 0., RAISED);
                }
                let name = result.file.name();
                let dir = path
                    .parent()
                    .filter(|v| !v.as_os_str().is_empty())
                    .map_or_else(|| ".".into(), Path::to_string_lossy);
                let mut top =
                    Rect::from_min_size(row.min + vec2(5., 2.), vec2(row.width() - 10., 18.));
                if let Some(line) = result.line {
                    let badge = p.text(
                        top.right_center(),
                        Align2::RIGHT_CENTER,
                        format!("L{line}"),
                        FontId::monospace(10.5),
                        MUTED,
                    );
                    top.max.x = badge.left() - 6.;
                    fit_font(
                        &p,
                        row.shrink2(vec2(5., 0.)).with_min_y(row.top() + 37.),
                        &result.snippet,
                        FontId::monospace(11.),
                        SECONDARY,
                    );
                }
                fit_font(&p, top, name, semibold(12.), PAPER);
                fit(
                    &p,
                    row.shrink2(vec2(5., 0.))
                        .with_min_y(row.top() + 20.)
                        .with_max_y(row.top() + 37.),
                    &dir,
                    10.5,
                    MUTED,
                );
                let full = path.display().to_string();
                hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), &full));
                manager.watch(&format!("Project result {i}"), &hit);
                if hit
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(full)
                    .clicked()
                {
                    intent = Some(Intent::Browse(Action::SearchHit(Box::new(result.clone()))));
                }
            }
        });
    intent
}
