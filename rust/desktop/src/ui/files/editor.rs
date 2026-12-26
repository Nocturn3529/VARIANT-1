use super::*;
use crate::ui::replies;
mod navigation;

fn command(ui: &mut Ui, rect: Rect, title: &str, enabled: bool, color: Color32) -> Response {
    let mut control = sub(ui, rect, title);
    if !enabled {
        control.disable();
    }
    control.spacing_mut().button_padding = vec2(2., 0.);
    control.place(
        rect,
        Button::new(RichText::new(title).size(11.5).color(color))
            .stroke(Stroke::new(1., EDGE))
            .truncate(),
    )
}

fn toolbar(
    ui: &mut Ui,
    manager: &mut Manager,
    path: &Path,
    dirty: bool,
    confirming: bool,
    preview: Option<&mut bool>,
    find: &mut bool,
) -> Option<Action> {
    let width = ui.available_width();
    let controls = if confirming || preview.is_some() {
        156.
    } else {
        96.
    };
    let stacked = width < controls + 60.;
    let bar = ui
        .allocate_space(vec2(width, if stacked { 53. } else { 35. }))
        .1;
    let name = if stacked {
        Rect::from_min_size(bar.min, vec2(width, 19.))
    } else {
        Rect::from_min_max(bar.min, bar.max - vec2(controls + 10., 0.))
    };
    let name = if !confirming && !preview.as_deref().copied().unwrap_or(false) {
        let slot = Rect::from_center_size(name.right_center() - vec2(10., 0.), vec2(20., 20.));
        let lookup = tool(ui, "Find text in file", slot, Icon::Search, *find);
        manager.watch("Find text in file", &lookup);
        if lookup.clicked() {
            *find = !*find;
        }
        name.with_max_x(slot.left() - 2.)
    } else {
        name
    };
    let path = path.to_string_lossy();
    fit_font(ui.painter(), name, &path, FontId::monospace(11.), MUTED);
    ui.interact(name, ui.make_persistent_id("file path"), Sense::hover())
        .on_hover_text(&*path);
    ui.painter()
        .hline(bar.x_range(), bar.bottom(), (1., SOFT_LINE));
    let slot = |right: f32, w: f32| {
        Rect::from_min_size(bar.right_bottom() - vec2(right + w, 29.), vec2(w, 23.))
    };
    if confirming {
        let discard = command(
            ui,
            slot(78., 78.),
            "Discard edits",
            true,
            Color32::from_rgb(239, 170, 162),
        );
        manager.watch("Discard edits", &discard);
        let keep = command(ui, slot(0., 74.), "Keep editing", true, PAPER);
        if discard.clicked() {
            return Some(Action::Discard);
        }
        return keep.clicked().then_some(Action::Keep);
    }
    if let Some(active) = preview {
        let label = if *active { "Edit" } else { "Preview" };
        let toggle = command(ui, slot(100., 56.), label, true, SECONDARY);
        if toggle
            .on_hover_text(if *active {
                "Edit Markdown source"
            } else {
                "Preview this draft"
            })
            .clicked()
        {
            *active = !*active;
        }
    }
    let save = command(ui, slot(56., 40.), "Save", dirty, PAPER);
    manager.watch("Save file", &save);
    let reload = slot(28., 24.);
    let mut control = sub(ui, reload, "reload");
    if dirty {
        control.disable();
    }
    let reload = tool(&mut control, "Reload file", reload, Icon::Refresh, false)
        .on_disabled_hover_text("Save or discard your changes before reloading.");
    let close = tool(ui, "Close tab", slot(0., 24.), Icon::Close, false);
    manager.watch("Close file", &close);
    if save.clicked() {
        Some(Action::Save)
    } else if reload.clicked() {
        Some(Action::Reload)
    } else {
        close.clicked().then_some(Action::Close)
    }
}

pub(super) fn source(text: &str, language: &str, width: f32) -> text::LayoutJob {
    let mut job = if text.is_empty() {
        text::LayoutJob::simple(String::new(), FontId::monospace(12.), PAPER, width)
    } else {
        replies::highlight_code(text, language)
    };
    for section in &mut job.sections {
        section.format.font_id.size = 12.;
        section.format.line_height = Some(18.);
    }
    job.wrap.max_width = width;
    job.keep_trailing_whitespace = true;
    job
}

fn footer(ui: &mut Ui, dirty: bool, preview: bool) {
    let bar = ui.allocate_space(vec2(ui.available_width(), 22.)).1;
    let p = ui.painter();
    p.hline(bar.x_range(), bar.top(), (1., SOFT_LINE));
    let (status, color) = if dirty {
        ("Unsaved changes", Color32::from_rgb(228, 199, 141))
    } else {
        ("Saved", MUTED)
    };
    let mode = if preview && bar.width() >= 225. {
        "Read only  ·  UTF-8"
    } else {
        "UTF-8"
    };
    let encoding = p.text(
        bar.right_center(),
        Align2::RIGHT_CENTER,
        mode,
        FontId::monospace(10.5),
        MUTED,
    );
    fit(
        p,
        Rect::from_min_max(bar.min, pos2(encoding.left() - 8., bar.bottom())),
        status,
        11.,
        color,
    );
}

pub(super) fn editor(
    ui: &mut Ui,
    manager: &mut Manager,
    state: &mut Workspace,
    index: usize,
    action: &mut Option<Action>,
) {
    let tab = &mut state.tabs[index];
    if tab.conflict {
        ui.colored_label(
            Color32::from_rgb(234, 180, 108),
            "Changed on disk. Your draft is preserved. Check the file before saving.",
        );
    }
    let language = tab
        .path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let markdown = language.eq_ignore_ascii_case("md") || language.eq_ignore_ascii_case("markdown");
    let view = ui.make_persistent_id(("file-preview", tab.id));
    let previous = markdown && ui.data(|d| d.get_temp::<bool>(view).unwrap_or_default());
    let mut preview = previous && tab.jump.is_none();
    let id = Id::unique(("file-editor", tab.id));
    let mut find = tab.find.is_some();
    let shortcut = ui.is_enabled()
        && !state.confirming
        && ui.memory(|m| m.has_focus(id) || m.has_focus(id.with("search")))
        && ui.input_mut(|i| take_key(i, Modifiers::COMMAND, Key::F));
    if let Some(next) = toolbar(
        ui,
        manager,
        &tab.path,
        tab.dirty(),
        state.confirming,
        markdown.then_some(&mut preview),
        &mut find,
    ) {
        *action = Some(next);
    }
    if preview != previous {
        ui.data_mut(|d| d.insert_temp(view, preview));
    }
    let active_match = if (find || shortcut) && !preview && tab.jump.is_none() && !state.confirming
    {
        let focus = tab.find.is_none() || shortcut;
        navigation::search(ui, id, &tab.draft, tab.find.get_or_insert_default(), focus)
    } else {
        tab.find = None;
        None
    };
    let height = (ui.available_height() - 22. - ui.spacing().item_spacing.y).max(45.);
    Frame::new()
        .fill(INK)
        .inner_margin(Margin::symmetric(6, 8))
        .show(ui, |ui| {
            let height = (height - 16.).max(22.);
            ScrollArea::vertical()
                .id_salt((tab.id, preview))
                .auto_shrink([false, false])
                .min_scrolled_height(1.)
                .max_height(height)
                .show(ui, |ui| {
                    if preview {
                        replies::preview(ui, &tab.draft);
                        return;
                    }
                    let lines = tab.draft.bytes().filter(|&b| b == b'\n').count() + 1;
                    let gutter = 8.0 + lines.to_string().len() as f32 * 7.;
                    let area = ui.available_rect_before_wrap();
                    let left = area.left() + gutter;
                    let width = (area.width() - gutter).max(1.);
                    let mut layout = |ui: &Ui, buffer: &dyn TextBuffer, wrap: f32| {
                        let mut job = source(buffer.as_str(), language, wrap);
                        if let (Some(hit), Some(find)) = (&active_match, &tab.find) {
                            hit.mark(&mut job, &find.query);
                        }
                        ui.fonts_mut(|f| f.layout_job(job))
                    };
                    let output = ui
                        .scope_builder(UiBuilder::new().max_rect(area.with_min_x(left)), |ui| {
                            TextEdit::multiline(&mut tab.draft)
                                .id(id)
                                .code_editor()
                                .desired_width(width)
                                .font(FontId::monospace(12.))
                                .layouter(&mut layout)
                                .desired_rows((height / 18.).ceil() as usize)
                                .frame(Frame::NONE)
                                .show(ui)
                        })
                        .inner;
                    navigation::gutter(ui, &output, left);
                    if let Some(hit) =
                        active_match.filter(|hit| hit.reveal && !output.response.changed())
                    {
                        let range = hit.cursor(&tab.draft);
                        let rect = output
                            .galley
                            .pos_from_cursor(range.secondary)
                            .translate(output.galley_pos.to_vec2());
                        ui.scroll_to_rect(rect, Some(Align::Center));
                    }
                    if let Some(line) = tab.jump.take() {
                        let start: usize = tab
                            .draft
                            .split_inclusive('\n')
                            .take(line.saturating_sub(1) as usize)
                            .map(|s| s.chars().count())
                            .sum();
                        let cursor = text::CCursor::new(start);
                        let rect = output
                            .galley
                            .pos_from_cursor(cursor)
                            .translate(output.galley_pos.to_vec2());
                        ui.scroll_to_rect(rect, Some(Align::Center));
                        let mut state = output.state;
                        state
                            .cursor
                            .set_char_range(Some(text::CCursorRange::one(cursor)));
                        state.store(ui.ctx(), id);
                        ui.memory_mut(|m| m.request_focus(id));
                    }
                    let response = output.response;
                    manager.watch("Edit file", &response);
                    if response.has_focus()
                        && response.enabled()
                        && !state.confirming
                        && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S))
                    {
                        *action = Some(Action::Save);
                    }
                });
        });
    footer(ui, tab.dirty(), preview);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_colors_preserve_the_edit_buffer() {
        let code = "fn test() {\r\n\tlet name = \"東京\";  // Δ\n}\n   ";
        let job = source(code, "rs", 132.);
        assert_eq!(job.text, code);
        assert!(job.sections.len() > 1);
        assert!(job.keep_trailing_whitespace);
        assert_eq!(job.wrap.max_width, 132.);
        assert_eq!(source("", "rs", 132.).sections.len(), 1);
        let long = code.repeat(512);
        let plain = source(&long, "rs", 132.);
        assert_eq!(plain.text, long);
        assert_eq!(plain.sections.len(), 1);
    }

    #[test]
    fn compact_preview_keeps_the_draft_local_and_omits_reply_controls() {
        let ctx = Context::default();
        ctx.set_fonts(crate::art::desktop_fonts());
        let mut manager = Manager::default();
        let text = "# Notes\n\n```rs\nlet v = 42;\n```\n\n![remote](https://example.invalid)";
        for width in [160., 360.] {
            for (mut preview, confirming) in [(false, false), (true, false), (true, true)] {
                let input = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 420.))),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    let action = toolbar(
                        ui,
                        &mut manager,
                        Path::new("notes/東京/notes.md"),
                        true,
                        confirming,
                        Some(&mut preview),
                        &mut false,
                    );
                    assert!(action.is_none());
                    if preview {
                        replies::preview(ui, text);
                    }
                    footer(ui, true, preview);
                    assert!(ui.min_rect().right() <= width + 1.);
                });
                out.textures_delta.clear();
                assert!(out.platform_output.commands.is_empty());
                let visible = |title| {
                    out.shapes.iter().any(
                        |shape| matches!(&shape.shape, Shape::Text(t) if t.galley.text() == title),
                    )
                };
                assert!(visible("Unsaved changes"));
                assert_eq!(visible("Notes"), preview);
                assert!(!visible("Copy response") && !visible("Copy code"));
                if confirming {
                    assert!(visible("Discard edits") && visible("Keep editing"));
                    assert!(!visible("Save"));
                } else {
                    assert!(visible("Save"));
                    assert!(visible(if preview { "Edit" } else { "Preview" }));
                }
            }
        }
    }
}
