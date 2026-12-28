use super::*;
use crate::console::search::Search;
use eframe::egui::text::{CCursor, LayoutJob};

pub(super) fn highlight(active: bool) -> Color32 {
    if active {
        Color32::from_rgb(231, 178, 82)
    } else {
        Color32::from_rgb(97, 79, 37)
    }
}

pub(super) fn shortcut(ctx: &Context, console: &mut Console) -> bool {
    if !console.ready() || console.selected().is_none() || console.confirming() {
        return false;
    }
    if console.picking_split {
        if ctx.input_mut(|i| take_key(i, Modifiers::NONE, Key::Escape)) {
            console.picking_split = false;
            ctx.request_repaint();
            return true;
        }
        return false;
    }
    if console.output.search.is_some()
        && ctx.input_mut(|i| take_key(i, Modifiers::NONE, Key::Escape))
    {
        console.output.search = None;
        ctx.request_repaint();
        return true;
    }
    let keys = if cfg!(target_os = "macos") {
        Modifiers::COMMAND
    } else {
        Modifiers::CTRL | Modifiers::SHIFT
    };
    if ctx.input_mut(|i| take_key(i, keys, Key::F)) {
        console.open_search();
        ctx.request_repaint();
        return true;
    }
    false
}

pub(super) fn bar(ui: &mut Ui, manager: &mut Manager, console: &mut Console) {
    let Some(mut search) = console.output.search.take() else {
        return;
    };
    let narrow = ui.available_width() < 366.;
    let query = ui.allocate_space(vec2(ui.available_width(), 26.)).1;
    let controls = if narrow {
        ui.allocate_space(vec2(ui.available_width(), 24.)).1
    } else {
        query
    };
    let mut row = sub(
        ui,
        controls,
        ("terminal find", console.selected().map(|e| &e.key)),
    );
    let right = controls.right();
    let button = |distance: f32, width: f32| {
        Rect::from_center_size(
            pos2(right - distance - width * 0.5, controls.center().y),
            vec2(width, 23.),
        )
    };
    let close = tool(
        &mut row,
        "Close output search",
        button(0., 23.),
        Icon::Close,
        false,
    );
    let next = tool(
        &mut row,
        "Next match",
        button(24., 23.),
        Icon::ChevronRight,
        false,
    );
    let prev = row
        .place(button(48., 23.), Button::new("‹").frame(false))
        .on_hover_text("Previous match");
    let exact = row
        .place(
            button(72., 27.),
            Button::selectable(search.exact, "Aa").frame(false),
        )
        .on_hover_text("Match case");
    let word = row
        .place(
            button(101., 44.),
            Button::selectable(search.word, "Word").frame(false),
        )
        .on_hover_text("Whole words");
    manager.watch("Close terminal search", &close);
    manager.watch("Next terminal match", &next);
    manager.watch("Previous terminal match", &prev);
    if close.clicked() {
        ui.ctx().request_repaint();
        return;
    }
    if exact.clicked() {
        search.exact = !search.exact;
    }
    if word.clicked() {
        search.word = !search.word;
    }
    let field = if narrow {
        query
    } else {
        query.with_max_x(right - 220.)
    };
    let mut input = sub(
        ui,
        field,
        ("output search", console.selected().map(|e| &e.key)),
    );
    let edit = input.place(
        field,
        TextEdit::singleline(&mut *search.query)
            .hint_text("Find in output")
            .font(FontId::monospace(12.))
            .char_limit(128)
            .desired_width(field.width()),
    );
    manager.watch("Terminal search input", &edit);
    if std::mem::take(&mut search.focus) {
        edit.request_focus();
    }
    let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
    if enter {
        edit.request_focus();
    }
    search.refresh(
        &console.output,
        edit.changed() || exact.clicked() || word.clicked(),
    );
    if next.clicked() || prev.clicked() || enter {
        search.step(prev.clicked() || enter && ui.input(|i| i.modifiers.shift));
        if !enter {
            edit.request_focus();
        }
    }
    let count = if search.hits.is_empty() {
        if search.query.is_empty() {
            String::new()
        } else {
            "No match".into()
        }
    } else {
        format!(
            "{}/{}{}",
            search.current + 1,
            search.hits.len(),
            if search.clipped { "+" } else { "" }
        )
    };
    let status = button(147., 70.);
    row.painter().text(
        status.center(),
        Align2::CENTER_CENTER,
        count,
        FontId::monospace(10.),
        SECONDARY,
    );
    row.interact(status, row.make_persistent_id("count"), Sense::hover())
        .on_hover_text(if search.clipped {
            "Showing the last 1,000 matches"
        } else {
            "Enter for next match, Shift+Enter for previous"
        });
    console.output.search = Some(search);
}

pub(super) fn plain(
    ui: &mut Ui,
    mut text: &str,
    search: &Search,
    jump: Option<usize>,
    cursor: u64,
) -> Option<std::ops::Range<usize>> {
    let format = TextFormat {
        font_id: FontId::monospace(12.),
        color: SECONDARY,
        ..Default::default()
    };
    let mut job = LayoutJob::default();
    let mut pos = 0;
    for (i, hit) in search.hits.iter().enumerate() {
        let start = hit.start.1;
        let end = hit.end.1 + 1;
        if start > pos {
            job.append(&text[pos..start], 0., format.clone());
        }
        let current = i == search.current;
        job.append(
            &text[start..end],
            0.,
            TextFormat {
                background: highlight(current),
                color: if current { INK } else { PAPER },
                ..format.clone()
            },
        );
        pos = end;
    }
    job.append(&text[pos..], 0., format);
    let mut edit = TextEdit::multiline(&mut text)
        .id_salt(("terminal transcript", cursor))
        .frame(Frame::NONE)
        .font(FontId::monospace(12.))
        .desired_width(f32::INFINITY)
        .layouter(&mut |ui, _, width| {
            job.wrap.max_width = width.max(1.);
            ui.painter().layout_job(job.clone())
        })
        .show(ui);
    edit.state.clear_undoer();
    if let Some(index) = jump {
        let cursor = CCursor::new(text[..index].chars().count());
        let target = edit
            .galley
            .pos_from_cursor(cursor)
            .translate(edit.galley_pos.to_vec2());
        ui.scroll_to_rect(target, Some(Align::Center));
    }
    edit.cursor_range.filter(|r| !r.is_empty()).map(|r| {
        let range = r.as_sorted_char_range();
        range.start.0..range.end.0
    })
}
