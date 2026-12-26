mod chrome;
mod find;
mod keys;
mod split;
mod surface;

use super::{sidebar::Manager, *};
use crate::console::{Console, Dimensions, Kind, Mode};
use std::time::Instant;

impl Desktop {
    pub(super) fn tick_console(&mut self, ctx: &Context) {
        let visible = self.console.open
            && !self.pinned
            && !self.windows.contains(&self.deck.active)
            && self.dock.visible(Pane::Terminal)
            && !self.list_only
            && !self.settings.open
            && !self.tasks.open
            && self.deck.library.edit.is_none()
            && !self.menu
            && self.computer.pending.is_none()
            && self.reviews.pending.is_none();
        let covered = self.quit_active()
            || self.footer_ui.blocking()
            || self.voice_modal_active()
            || self.attachments.reviewing()
            || self.deck.deletion.active()
            || self.dock.dragging()
            || Popup::is_any_open(ctx);
        #[cfg(target_os = "macos")]
        let covered = covered || self.trace_reviewing();
        if covered || !visible || !self.dock.terminal_focused(ctx) {
            self.console.direct.reset();
            self.console.output.plain_selection = None;
            if self.console.paste().is_some() || self.console.draft_review().is_some() {
                self.console.cancel();
            }
        }
        if self.quit_active() && self.console.active(&self.deck) {
            return;
        }
        let request = self.console.update(&mut self.deck, visible, Instant::now());
        self.post(request);
        if visible {
            ctx.request_repaint_after(Duration::from_millis(if self.console.direct.focused {
                32
            } else {
                200
            }));
        }
    }

    pub(super) fn console_panel(&mut self, ui: &mut Ui, rect: Rect) {
        let ui = &mut sub(ui, rect, ("console", &self.deck.active, self.deck.epoch));
        let console = &mut self.console;
        let manager = &mut self.manager;
        let now = Instant::now();
        let active =
            console.active(&self.deck) && !self.pinned && !self.windows.contains(&self.deck.active);
        if active && console.picking_split {
            let mut picker = sub(ui, rect.shrink(10.), "terminal split picker");
            let action = split::picker(&mut picker, console, manager, &self.deck, now);
            self.post(action);
            return;
        }
        if active && console.draft_review().is_some() {
            let ui = &mut sub(ui, rect.shrink(10.), "review terminal draft");
            review_output(ui, manager, console, &mut self.deck, now);
            return;
        }
        if active && console.reviewing_size() {
            let fit = console.output.screen.as_ref().and_then(|screen| {
                let mut measure = sub(
                    ui,
                    split::primary(chrome::body(rect), console),
                    "terminal viewport",
                );
                measure.set_invisible();
                let viewport = output_rect(&mut measure, console, true);
                surface::fit(&measure, viewport, screen)
            });
            let ui = &mut sub(ui, rect.shrink(10.), "review terminal size");
            let action = resize(ui, manager, console, &self.deck, now, fit);
            self.post(action);
            return;
        }
        if active && console.paste().is_some() {
            let ui = &mut sub(ui, rect.shrink(10.), "review terminal paste");
            let action = paste(ui, manager, console, &self.deck, now);
            self.post(action);
            return;
        }
        let (body, action) = chrome::panel(ui, manager, console, active);
        let body = if active && console.ready() && !console.confirming() {
            split::show(ui, body, console, manager)
        } else {
            body
        };
        let ui = &mut sub(ui, body, "terminal body");
        if !active {
            ui.weak("Waiting for the current chat…");
            return;
        }
        let mut command = None;
        match action {
            Some(chrome::Action::Split) => {
                if console.watch.is_some() {
                    console.end_watch()
                } else {
                    console.direct.reset();
                    console.picking_split = true;
                }
                ui.ctx().request_repaint();
                return;
            }
            Some(chrome::Action::Find) => {
                if console.output.search.take().is_none() {
                    console.open_search();
                }
                ui.ctx().request_repaint();
            }
            Some(chrome::Action::Latest) => {
                console.output.jump_bottom = true;
            }
            Some(chrome::Action::Open) => command = console.start(&self.deck, now),
            Some(chrome::Action::Interrupt) => command = console.interrupt(&self.deck, now),
            Some(chrome::Action::ReviewStop) => console.review_stop(now),
            Some(chrome::Action::ReviewOutput) => {
                console.review_output(&self.deck, now);
                ui.ctx().request_repaint();
                return;
            }
            Some(chrome::Action::Clear) => {
                console.clear_scrollback(&self.deck);
                ui.ctx().request_repaint();
                return;
            }
            Some(chrome::Action::Resize) => {
                console.review_resize(now);
                ui.ctx().request_repaint();
                return;
            }
            Some(chrome::Action::Refresh) => {
                console.refresh();
                ui.ctx().request_repaint();
                return;
            }
            None => {}
        }
        if !console.note.is_empty() {
            ui.colored_label(Color32::LIGHT_YELLOW, console.note);
        }
        if !console.ready() {
            return;
        }
        if !console.controls() {
            ui.weak("Read only. This host can’t verify process changes.");
        }
        if console.rows.is_empty() {
            if console.controls() {
                let folder = self
                    .deck
                    .sessions
                    .iter()
                    .find(|s| s.id == self.deck.active)
                    .map(|s| s.root.as_str())
                    .filter(|s| !s.is_empty());
                if open_button(ui, manager, folder, console.writing()) {
                    command = console.start(&self.deck, now);
                }
            } else {
                ui.weak("No sessions in this chat");
            }
        } else if let Some(entry) = console.selected() {
            let terminal = entry.key.kind == Kind::Terminal;
            let running = console.controls() && entry.running();
            let key = entry.key.clone();
            if console.confirming() {
                ui.label(
                    RichText::new(if terminal {
                        "Close this terminal and stop its running command?"
                    } else {
                        "Stop this process?"
                    })
                    .font(semibold(12.))
                    .color(PAPER),
                );
                ui.horizontal_wrapped(|ui| {
                    let cancel = ui.button("Cancel");
                    manager.watch("Cancel terminal stop", &cancel);
                    let stop = ui.button(if terminal {
                        "Close terminal"
                    } else {
                        "Stop process"
                    });
                    manager.watch("Confirm terminal stop", &stop);
                    if cancel.clicked() {
                        console.cancel();
                    } else if stop.clicked() {
                        command = console.stop(&self.deck, now);
                    }
                });
            }
            if !console.confirming() {
                find::bar(ui, manager, console);
            } else {
                console.output.search = None;
            }
            let input =
                terminal && running && !console.confirming() && console.output.search.is_none();
            let rect = output_rect(ui, console, input);
            let view = &mut sub(ui, rect, ("output", &key));
            if console.output.screen.is_some() {
                surface::show(view, console, &self.deck, manager);
            } else {
                output(view, console, running);
            }
            if input && let Some(line) = send_line(ui, manager, console, &self.deck, now) {
                command = Some(line);
            }
        }
        self.post(command);
    }
}

fn open_button(ui: &mut Ui, manager: &mut Manager, folder: Option<&str>, opening: bool) -> bool {
    let area = ui.available_rect_before_wrap();
    let width = area.width().min(158.);
    let center = pos2(
        area.center().x,
        (area.center().y - 10.).max(area.top() + 15.),
    );
    let rect = Rect::from_center_size(center, vec2(width, 30.));
    let mut button = sub(ui, rect, "open terminal");
    if opening {
        button.disable();
    }
    let hit = button.interact(rect, button.make_persistent_id("create"), Sense::click());
    let title = if opening {
        "Opening terminal…"
    } else {
        "Open terminal"
    };
    hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), title));
    let p = button.painter();
    p.rect_filled(
        rect,
        0.,
        if hit.hovered() || hit.has_focus() {
            EDGE
        } else {
            RAISED
        },
    );
    let text = p.layout_no_wrap(title.into(), semibold(12.), PAPER);
    let start = center.x - (text.size().x + 23.) * 0.5;
    symbol(p, pos2(start + 8., center.y), Icon::Terminal, PAPER);
    p.galley(
        pos2(start + 23., center.y - text.size().y * 0.5),
        text,
        PAPER,
    );
    manager.watch("New terminal", &hit);
    let detail = Rect::from_center_size(center + vec2(0., 29.), vec2(area.width(), 20.));
    let note = if let Some(path) = folder {
        format!("Starts in {path}")
    } else {
        "Starts in this chat’s workspace".into()
    };
    let label = ui.place(
        detail,
        Label::new(RichText::new(&note).size(11.).color(MUTED)).truncate(),
    );
    label.on_hover_text(note);
    hit.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn output_rect(ui: &mut Ui, console: &Console, input: bool) -> Rect {
    if console
        .output
        .screen
        .as_ref()
        .is_some_and(|s| console.output.clipped || s.discarded > 0)
    {
        ui.weak("Showing recent output");
    }
    let height = (ui.available_height() - if input { 68. } else { 0. }).max(1.);
    ui.allocate_space(vec2(ui.available_width(), height)).1
}

fn output(ui: &mut Ui, console: &mut Console, running: bool) {
    let last = std::mem::take(&mut console.output.jump_bottom);
    let jump = console.output.search.as_mut().and_then(|s| s.take_jump());
    ScrollArea::vertical()
        .auto_shrink([false, false])
        .stick_to_bottom(console.output.search.is_none())
        .show(ui, |ui| {
            if console.output.clipped {
                ui.weak("Showing recent output");
            }
            if console.output.text.is_empty() {
                ui.weak(if running {
                    "Waiting for output…"
                } else {
                    "No output"
                });
            } else if let Some(search) = &console.output.search {
                console.output.plain_selection = find::plain(
                    ui,
                    &console.output.text,
                    search,
                    jump.map(|(_, i)| i),
                    console.output.cursor,
                );
            } else if console.local_terminal() {
                let mut text = console.output.text.as_str();
                let mut edit = TextEdit::multiline(&mut text)
                    .id_salt(("terminal transcript", console.output.cursor))
                    .frame(Frame::NONE)
                    .font(FontId::monospace(12.))
                    .desired_width(f32::INFINITY)
                    .show(ui);
                edit.state.clear_undoer();
                if let Some(cursor) = edit.cursor_range {
                    let range = cursor.as_sorted_char_range();
                    console.output.plain_selection =
                        (!cursor.is_empty()).then_some(range.start.0..range.end.0);
                }
            } else {
                ui.add(
                    Label::new(
                        RichText::new(&console.output.text)
                            .font(FontId::monospace(12.))
                            .color(Color32::from_rgb(207, 212, 220)),
                    )
                    .wrap()
                    .selectable(true),
                );
            }
            if last {
                ui.scroll_to_cursor(Some(Align::BOTTOM));
            }
        });
}

fn send_line(
    ui: &mut Ui,
    manager: &mut Manager,
    console: &mut Console,
    deck: &Deck,
    now: Instant,
) -> Option<Value> {
    let key = console.selected()?.key.clone();
    let frame = ui.allocate_space(vec2(ui.available_width(), 30.)).1;
    let width = frame.width();
    let panel = &mut sub(ui, frame, ("terminal input", &key));
    panel.painter().rect_filled(frame, 0., PANEL);
    let submit = Rect::from_center_size(frame.right_center() - vec2(15., 0.), Vec2::splat(26.));
    let bounds = Rect::from_min_max(
        frame.min + vec2(6., 0.),
        pos2(submit.left() - 4., frame.bottom()),
    );
    let mut input = sub(panel, bounds, "one line");
    if console.writing() {
        input.disable();
    }
    let edit = input.place(
        bounds,
        TextEdit::singleline(&mut *console.line)
            .id_salt(("input", &key))
            .frame(Frame::NONE)
            .font(FontId::monospace(12.))
            .hint_text("Send one line")
            .desired_width((width - 38.).max(1.)),
    );
    manager.watch("Terminal input", &edit);
    let mut button = sub(panel, submit, "send line");
    if !console.can_send() {
        button.disable();
    }
    let send = tool(&mut button, "Send terminal line", submit, Icon::Send, false);
    manager.watch("Send terminal line", &send);
    let status = if console.can_type() {
        if console.direct.focused {
            "Live keys · Avoid secrets. Input and output may be saved."
        } else {
            "Click the screen to type · Input and output may be saved."
        }
    } else {
        "Input and output may be saved. Avoid secrets."
    };
    ui.label(
        RichText::new(status)
            .size(11.)
            .color(if console.direct.focused { GREEN } else { MUTED }),
    );
    if send.clicked() || (edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))) {
        console.submit(deck, now)
    } else {
        None
    }
}

fn paste(
    ui: &mut Ui,
    manager: &mut Manager,
    console: &mut Console,
    deck: &Deck,
    now: Instant,
) -> Option<Value> {
    let (text, bracketed) = console.paste()?;
    let row = console.selected()?;
    ui.strong("Review terminal paste");
    ui.add(
        Label::new(format!(
            "PID {} · {} · {} bytes",
            row.pid?,
            row.label,
            text.len()
        ))
        .truncate(),
    );
    ui.weak(if bracketed {
        "Bracketed paste requested. The program may still execute commands."
    } else {
        "Pasted line breaks can run commands immediately."
    });
    let room = (ui.available_height() - 38.).max(24.);
    ScrollArea::vertical()
        .max_height(room)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.add(
                Label::new(
                    RichText::new(text.replace('\r', "↵\n").replace('\t', "⇥   "))
                        .monospace()
                        .size(12.),
                )
                .wrap(),
            );
        });
    ui.horizontal_wrapped(|ui| {
        let cancel = ui.button("Cancel");
        manager.watch("Cancel terminal paste", &cancel);
        let send = ui.button("Paste text");
        manager.watch("Confirm terminal paste", &send);
        if cancel.clicked() {
            console.cancel();
        } else if send.clicked() {
            return console.confirm_paste(deck, now);
        }
        None
    })
    .inner
}

fn review_output(
    ui: &mut Ui,
    manager: &mut Manager,
    console: &mut Console,
    deck: &mut Deck,
    now: Instant,
) {
    let Some((text, selected, clipped)) = console.draft_review() else {
        return;
    };
    ui.strong(if selected {
        "Review selection"
    } else {
        "Review terminal output"
    });
    ui.add(Label::new(format!("Draft · {}", deck.title())).truncate());
    if clipped {
        ui.weak("Only the last 12,000 characters are included.");
    }
    ui.weak("Check for secrets. Nothing will be sent.");
    let room = (ui.available_height() - 38.).max(24.);
    ScrollArea::vertical()
        .max_height(room)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.add(Label::new(RichText::new(text).monospace().size(12.)).wrap());
        });
    ui.horizontal_wrapped(|ui| {
        let cancel = ui.button("Cancel");
        let add = ui.button("Add to draft");
        manager.watch("Cancel terminal output", &cancel);
        manager.watch("Add terminal output to draft", &add);
        if cancel.clicked() {
            console.cancel();
        } else if add.clicked() {
            console.add_to_draft(deck, now);
        }
    });
}

fn resize(
    ui: &mut Ui,
    manager: &mut Manager,
    console: &mut Console,
    deck: &Deck,
    now: Instant,
    fit: Option<Dimensions>,
) -> Option<Value> {
    let row = console.selected()?;
    let title = format!("PID {}  ·  {}", row.pid?, row.label);
    let (before, after, fitting) = console.resize_draft()?;
    let mut answer = None;
    ScrollArea::vertical().show(ui, |ui| {
        ui.strong("Resize terminal");
        ui.add(Label::new(&title).truncate()).on_hover_text(title);
        ui.weak(format!(
            "Current size  ·  {} columns × {} rows",
            before.cols, before.rows
        ));
        ui.add_space(5.);
        if let Some(dim) = fit {
            let button = ui.button(format!("Fit · {} × {}", dim.cols, dim.rows));
            manager.watch("Fit terminal to pane", &button);
            if button.clicked() {
                *after = dim;
                *fitting = true;
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Columns");
            let cols = ui.add(DragValue::new(&mut after.cols).range(2..=1000));
            manager.watch("Terminal columns", &cols);
            ui.label("Rows");
            let rows = ui.add(DragValue::new(&mut after.rows).range(1..=500));
            manager.watch("Terminal rows", &rows);
            if cols.changed() || rows.changed() {
                *fitting = false;
            }
        });
        ui.add_space(4.);
        let stale = *fitting && fit != Some(*after);
        if stale {
            ui.weak("The pane changed. Choose Fit again or enter a size.");
        } else {
            ui.label("Programs in this terminal may redraw or wrap text differently.");
        }
        ui.horizontal_wrapped(|ui| {
            let back = ui.button("Back");
            let apply = ui.add_enabled(!stale && *after != before, Button::new("Resize"));
            manager.watch("Cancel terminal resize", &back);
            manager.watch("Confirm terminal resize", &apply);
            if back.clicked() {
                answer = Some(false);
            } else if apply.clicked() {
                answer = Some(true);
            }
        });
    });
    if answer? {
        console.resize(deck, now, fit)
    } else {
        console.cancel();
        None
    }
}
