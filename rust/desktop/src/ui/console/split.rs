use super::*;

pub(super) fn picker(
    ui: &mut Ui,
    console: &mut Console,
    manager: &mut Manager,
    deck: &Deck,
    now: Instant,
) -> Option<Value> {
    let mut choice = None;
    let mut new = false;
    let mut cancel = false;
    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Split terminal");
                let back = ui.small_button("Back");
                manager.watch("Cancel terminal split", &back);
                cancel = back.clicked();
            });
            ui.weak("Watch a second session. Switch to it before typing.");
            if console.controls() {
                let start = ui.button("Open new terminal beside");
                manager.watch("Open terminal beside", &start);
                new = start.clicked();
            }
            ui.separator();
            let selected = console.selected().map(|e| &e.key);
            for (i, entry) in console.rows.iter().enumerate() {
                if Some(&entry.key) == selected {
                    continue;
                }
                let title = chrome::session_title(entry, i);
                let first = title.lines().next().unwrap_or("Session");
                let label = format!(
                    "{}  ·  {}  ·  {}",
                    i + 1,
                    first,
                    entry.state.replace('_', " ")
                );
                let hit = ui
                    .push_id(&entry.key, |ui| {
                        ui.add_sized(
                            vec2(ui.available_width(), 26.),
                            Button::new(label).truncate(),
                        )
                    })
                    .inner
                    .on_hover_text(title);
                manager.watch(&format!("Watch session {i}"), &hit);
                if hit.clicked() {
                    choice = Some(entry.key.clone());
                }
            }
        });
    if cancel {
        console.picking_split = false;
    } else if new {
        return console.start_beside(deck, now);
    } else {
        console.watch(&choice?);
    }
    ui.ctx().request_repaint();
    None
}

struct Layout {
    first: Rect,
    divider: Rect,
    second: Rect,
    horizontal: bool,
}

fn layout(rect: Rect, ratio: f32) -> Option<Layout> {
    let horizontal = rect.width() >= 522.;
    let length = if horizontal {
        rect.width()
    } else {
        rect.height()
    };
    let (min_a, min_b) = if horizontal {
        (248., 220.)
    } else {
        (116., 66.)
    };
    if length < min_a + min_b + 6. || rect.height() < 104. {
        return None;
    }
    let offset = (length * ratio).clamp(min_a + 3., length - min_b - 3.);
    let (first, second) = if horizontal {
        (
            rect.with_max_x(rect.left() + offset - 3.),
            rect.with_min_x(rect.left() + offset + 3.),
        )
    } else {
        (
            rect.with_max_y(rect.top() + offset - 3.),
            rect.with_min_y(rect.top() + offset + 3.),
        )
    };
    let divider = if horizontal {
        rect.with_min_x(first.right()).with_max_x(second.left())
    } else {
        rect.with_min_y(first.bottom()).with_max_y(second.top())
    };
    Some(Layout {
        first,
        divider,
        second,
        horizontal,
    })
}

pub(super) fn primary(rect: Rect, console: &Console) -> Rect {
    console
        .watch
        .as_ref()
        .and_then(|side| layout(rect, side.ratio))
        .map_or(rect, |l| l.first)
}

pub(super) fn show(ui: &mut Ui, rect: Rect, console: &mut Console, manager: &mut Manager) -> Rect {
    let Some(watch) = console.watch.as_ref() else {
        return rect;
    };
    let Some(layout) = layout(rect, watch.ratio) else {
        return rect;
    };
    let Some(entry) = console.watched() else {
        return rect;
    };
    let index = console
        .rows
        .iter()
        .position(|e| e.key == entry.key)
        .unwrap();
    let status = if entry.running() { "live" } else { "ended" };
    let label = format!("{} · {}", index + 1, status);
    let detail = chrome::session_title(entry, index);
    let enabled =
        console.ready() && !console.writing() && !console.confirming() && !console.direct.pending();
    let side = layout.second;
    let divider = ui
        .interact(
            layout.divider,
            ui.make_persistent_id("terminal divider"),
            Sense::click_and_drag(),
        )
        .on_hover_cursor(if layout.horizontal {
            CursorIcon::ResizeHorizontal
        } else {
            CursorIcon::ResizeVertical
        })
        .on_hover_text("Drag to resize the views. Double-click to reset.");
    ui.painter().rect_filled(
        layout.divider.shrink2(if layout.horizontal {
            vec2(2., 0.)
        } else {
            vec2(0., 2.)
        }),
        0.,
        if divider.dragged() || divider.hovered() {
            PAPER
        } else {
            EDGE
        },
    );
    let mut head = sub(
        ui,
        side.with_max_y(side.top() + 26.),
        ("watch header", &entry.key),
    );
    head.painter().rect_filled(head.max_rect(), 0., PANEL);
    if !enabled {
        head.disable();
    }
    let header = head.max_rect();
    let close_rect =
        Rect::from_center_size(header.right_center() - vec2(13., 0.), Vec2::splat(24.));
    let close = tool(
        &mut head,
        "Close split without stopping the session",
        close_rect,
        Icon::Close,
        false,
    );
    manager.watch("Close terminal split", &close);
    let switch_rect = close_rect.translate(vec2(-42., 0.)).expand2(vec2(18., 0.));
    let switch = head
        .place(switch_rect, Button::new("Switch").small())
        .on_hover_text("Move this session to the active side");
    manager.watch("Switch terminal split", &switch);
    let title = header
        .with_max_x(switch_rect.left() - 4.)
        .shrink2(vec2(4., 0.));
    fit_font(
        head.painter(),
        title,
        &format!("Watching {label}"),
        FontId::monospace(11.),
        SECONDARY,
    );
    head.interact(title, head.make_persistent_id("session"), Sense::hover())
        .on_hover_text(detail);
    let mut output = sub(
        ui,
        side.with_min_y(header.bottom() + 2.),
        ("watch", &entry.key),
    );
    if let Some(screen) = watch.output.screen.as_ref() {
        surface::watch(&mut output, screen);
    } else {
        ScrollArea::both()
            .stick_to_bottom(true)
            .show(&mut output, |ui| {
                if watch.output.text.is_empty() {
                    ui.weak("No output");
                } else {
                    ui.add(
                        Label::new(RichText::new(&watch.output.text).monospace().size(12.))
                            .extend()
                            .selectable(true),
                    );
                }
            });
    }
    if close.clicked() {
        console.end_watch();
        ui.ctx().request_repaint();
        return rect;
    }
    if switch.clicked() {
        console.swap_watch();
        ui.ctx().request_repaint();
    }
    if let Some(watch) = console.watch.as_mut() {
        if divider.double_clicked() {
            watch.ratio = 0.55;
        } else if divider.dragged()
            && let Some(pos) = divider.interact_pointer_pos()
        {
            watch.ratio = if layout.horizontal {
                (pos.x - rect.left()) / rect.width()
            } else {
                (pos.y - rect.top()) / rect.height()
            }
            .clamp(0.18, 0.82);
        }
    }
    layout.first
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn side_by_side_or_stacked_leaves_input_and_output_reachable() {
        for size in [
            vec2(223., 192.),
            vec2(316., 530.),
            vec2(522., 200.),
            vec2(880., 460.),
        ] {
            let rect = Rect::from_min_size(pos2(12., 43.), size);
            for ratio in [0., 0.3, 0.55, 1.] {
                let l = layout(rect, ratio).unwrap();
                assert!(rect.contains_rect(l.first) && rect.contains_rect(l.second));
                assert!(!l.first.intersects(l.second));
                assert!(l.first.height() >= 116. && l.second.height() >= 66.);
                assert_eq!(l.horizontal, size.x >= 522.);
            }
        }
        assert!(layout(Rect::from_min_size(Pos2::ZERO, vec2(280., 140.)), 0.55).is_none());
    }
}
