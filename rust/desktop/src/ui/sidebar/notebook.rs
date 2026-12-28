//! Explicit, folder-scoped recall. Opening this view never changes a draft.
//! Only an idle chat with a blank composer can accept a saved task or handoff.
use super::*;
use crate::deck::notebook::{Entry, Notebook};

enum Choice {
    Request(Option<Value>),
    Open(String),
    Draft(Entry),
}

fn minor(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(11.).color(SECONDARY));
}

fn action(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        Button::new(RichText::new(text).size(11.5)).min_size(vec2(0., 23.)),
    )
    .clicked()
}

fn draft_ready(deck: &Deck) -> bool {
    deck.has_notebook()
        && !deck.questions.pending(&deck.active)
        && deck.recovery.status().is_none()
        && deck.match_window().is_none()
        && deck.earlier_lines().is_none()
        && deck.current().is_some_and(|c| {
            c.pending.is_none()
                && c.goals.current.is_none()
                && c.controls_idle()
                && !c.has_draft()
                && !c.has_rejected()
        })
}

fn draft(deck: &mut Deck, entry: &Entry) -> bool {
    if !entry.valid() || !draft_ready(deck) {
        return false;
    }
    let Some(chat) = deck.chats.get_mut(&deck.active) else {
        return false;
    };
    chat.draft = entry.prompt();
    chat.goals.draft_edited();
    true
}

impl Desktop {
    pub(super) fn project_tabs(&mut self, ui: &mut Ui, rect: Rect) -> bool {
        if self.focus_search {
            self.deck.notebook.open = false;
        }
        for (index, name) in ["Chats", "Project notes"].iter().enumerate() {
            let size = vec2(rect.width() * 0.5, rect.height());
            let tab = Rect::from_min_size(rect.min + vec2(size.x * index as f32, 0.), size);
            let response =
                ui.interact(tab, Id::unique(("project notebook", index)), Sense::click());
            response.widget_info(|| WidgetInfo::labeled(Role::Button, response.enabled(), *name));
            self.manager.watch(name, &response);
            if response.clicked() {
                self.deck.notebook.open = index == 1;
                if self.deck.notebook.open && !self.deck.notebook.waiting() {
                    let command = self.deck.notebook.load(0);
                    self.post(command);
                }
            }
            let selected = self.deck.notebook.open == (index == 1);
            if response.hovered() || response.has_focus() {
                ui.painter().rect_filled(tab, 0., RAISED);
            }
            ui.painter().text(
                tab.center(),
                Align2::CENTER_CENTER,
                *name,
                FontId::proportional(11.5),
                if selected { PAPER } else { SECONDARY },
            );
            ui.painter().hline(
                tab.x_range(),
                tab.bottom(),
                if selected { (2., GREEN) } else { (1., EDGE) },
            );
            response.on_hover_cursor(CursorIcon::PointingHand);
        }
        self.deck.notebook.open
    }

    fn accepts_note(&self) -> bool {
        self.project_owner()
            && !self.dictating()
            && !self.attachments.busy()
            && !self.attachments.reviewing()
            && self.reviews.pending.is_none()
            && self.computer.pending.is_none()
            && draft_ready(&self.deck)
    }

    pub(super) fn project_notes(&mut self, ui: &mut Ui, area: Rect) {
        if !area.is_positive() {
            return;
        }
        let owner = &self.deck.active;
        let can_draft = self.accepts_note();
        let mut panel = sub(ui, area, ("notebook", owner, self.deck.epoch));
        panel.spacing_mut().item_spacing = vec2(5., 6.);
        let book = &mut self.deck.notebook;
        let mut choice = None;
        let last = self
            .deck
            .chats
            .get(owner)
            .and_then(|c| {
                c.lines
                    .iter()
                    .rev()
                    .find(|l| l.user && l.meta.origin.is_none())
            })
            .filter(|l| !l.omitted && l.text.chars().count() <= 4000)
            .map(|l| l.text.as_str());
        let scroll_key = (
            book.editor.is_some(),
            book.offset,
            book.page.as_ref().map(|p| p.offset),
        );
        ScrollArea::vertical()
            .id_salt(scroll_key)
            .auto_shrink([false, false])
            .show(&mut panel, |ui| {
                ui.set_max_width(ui.available_width());
                let pending = book.waiting();
                ui.horizontal_wrapped(|ui| {
                    if action(ui, "Refresh", !pending) {
                        choice = Some(Choice::Request(book.load(0)));
                    }
                    if pending {
                        minor(
                            ui,
                            if book.writing() {
                                "Saving…"
                            } else {
                                "Reading…"
                            },
                        );
                    } else {
                        minor(ui, "Local to this profile");
                    }
                });
                if !book.notice.is_empty() {
                    minor(ui, book.notice);
                }
                ui.add_enabled_ui(!pending, |ui| {
                    if book.editor.is_some() {
                        if let Some(action) = edit(ui, book, last) {
                            choice = Some(action);
                        }
                    } else if let Some(action) = browse(ui, book, owner, can_draft) {
                        choice = Some(action);
                    }
                });
            });
        match choice {
            Some(Choice::Request(cmd)) => self.post(cmd),
            Some(Choice::Open(id)) => {
                self.deck.notebook.open = false;
                if id != self.deck.active {
                    self.change(Some(&id));
                } else {
                    self.list_only = false;
                }
            }
            Some(Choice::Draft(entry)) if self.accepts_note() && draft(&mut self.deck, &entry) => {
                self.list_only = false;
                self.deck.notebook.notice = "Added to draft. Review before sending.";
            }
            _ => {}
        }
    }
}

fn edit(ui: &mut Ui, book: &mut Notebook, last: Option<&str>) -> Option<Choice> {
    let stale = book.stale();
    let recorded = book.recorded();
    let editor = book.editor.as_mut()?;
    let entry = &mut editor.entry;
    ui.strong(entry.label());
    if recorded {
        minor(
            ui,
            "An identical note is already saved in this chat. Close this draft to see the list.",
        );
    } else if stale {
        minor(
            ui,
            "Saved notes need a new review. Copy your changes before discarding this draft.",
        );
    }
    let mut save = false;
    let mut close = false;
    if editor.confirm && !stale {
        ui.label(RichText::new(entry.prompt()).size(12.));
        minor(
            ui,
            "Visible to chats in this folder. Nothing is sent to a model.",
        );
        ui.horizontal_wrapped(|ui| {
            save = action(ui, "Save note", true);
            if action(ui, "Back", true) {
                editor.confirm = false;
            }
        });
    } else {
        let width = ui.available_width();
        ui.add(
            TextEdit::singleline(&mut entry.title)
                .hint_text("Title")
                .desired_width(width)
                .char_limit(80),
        );
        let hint = match entry.kind.as_str() {
            "task" => "Steps and expected result",
            "decision" => "Decision and why it matters",
            "instruction" => "Instructions for future work",
            _ => "Progress, open questions and next steps",
        };
        ui.add(
            TextEdit::multiline(&mut entry.body)
                .desired_rows(5)
                .hint_text(hint)
                .desired_width(width)
                .char_limit(4000),
        );
        if let Some(text) = last
            && entry.body.is_empty()
            && action(ui, "Use last request", true)
        {
            entry.body = text.to_owned();
        }
        if entry.kind == "task" {
            minor(ui, "Checks to review");
            ui.add(
                TextEdit::multiline(&mut entry.checks)
                    .desired_rows(3)
                    .hint_text("One check per line")
                    .desired_width(width)
                    .char_limit(1000),
            );
            minor(
                ui,
                "Tasks fill a draft. Each run still needs your approval.",
            );
        }
        let valid = editor.dirty() && editor.entry.valid() && !stale;
        ui.horizontal_wrapped(|ui| {
            if action(ui, "Review", valid) {
                editor.confirm = true;
            }
            close = action(
                ui,
                if recorded {
                    "Close draft"
                } else if editor.dirty() {
                    "Discard draft"
                } else {
                    "Cancel"
                },
                true,
            );
        });
    }
    if close {
        book.editor = None;
    }
    save.then(|| Choice::Request(book.save()))
}

fn paging(ui: &mut Ui, offset: usize, next: Option<usize>) -> Option<usize> {
    let mut page = None;
    if offset > 0 || next.is_some() {
        ui.horizontal_wrapped(|ui| {
            if action(ui, "Previous", offset > 0) {
                page = Some(offset.saturating_sub(16));
            }
            if action(ui, "Next", next.is_some()) {
                page = next;
            }
        });
    }
    page
}

fn browse(ui: &mut Ui, book: &mut Notebook, owner: &str, can_draft: bool) -> Option<Choice> {
    let mut choice = None;
    let input = ui.add(
        TextEdit::singleline(&mut book.query)
            .hint_text("Search project messages")
            .char_limit(300)
            .desired_width(f32::INFINITY),
    );
    if input.changed() {
        book.hits.clear();
        book.term.clear();
        book.next = None;
    }
    let query = !book.query.trim().is_empty();
    ui.horizontal_wrapped(|ui| {
        if action(ui, "Find", query)
            || (input.lost_focus() && query && ui.input(|i| i.key_pressed(Key::Enter)))
        {
            choice = Some(Choice::Request(book.search(0)));
        }
        if query && action(ui, "Clear", true) {
            book.term.clear();
            book.hits.clear();
            book.query.clear();
            book.next = None;
        }
    });
    if !book.term.is_empty() {
        if book.hits.is_empty() && !book.waiting() && book.notice.is_empty() {
            minor(ui, "No messages found in this project.");
        }
        let mut jump = None;
        for (i, hit) in book.hits.iter().enumerate() {
            let title = if hit.chat == owner {
                "This chat"
            } else {
                hit.title.as_str()
            };
            ui.add(Label::new(RichText::new(title).size(11.).color(SECONDARY)).truncate())
                .on_hover_text(title);
            if ui
                .add(Button::new(RichText::new(&hit.text).size(12.)).wrap())
                .clicked()
            {
                jump = Some(i);
            }
        }
        if let Some(index) = jump {
            return book.jump_to(index).map(Choice::Open);
        }
        if let Some(offset) = paging(ui, book.offset, book.next) {
            return Some(Choice::Request(book.search(offset)));
        }
    }
    ui.separator();
    let Some(page) = &book.page else {
        return choice;
    };
    let mut create = None;
    if page.full {
        minor(ui, "This chat has 32 notes. Remove one to create another.");
    } else {
        minor(ui, "New in this chat");
        ui.horizontal_wrapped(|ui| {
            for (name, kind) in [
                ("Handoff", "handoff"),
                ("Decision", "decision"),
                ("Instructions", "instruction"),
                ("Task", "task"),
            ] {
                if action(ui, name, true) {
                    create = Some(kind);
                }
            }
        });
    }
    if let Some(kind) = create {
        book.edit("", kind);
        return None;
    }
    ui.separator();
    ui.checkbox(&mut book.only_tasks, RichText::new("Tasks only").size(11.5));
    let mut editing = None;
    let mut deleting = None;
    let mut count = 0;
    for note in &page.rows {
        let entry = &note.entry;
        if book.only_tasks && entry.kind != "task" {
            continue;
        }
        count += 1;
        ui.push_id((&note.session_id, &note.id), |ui| {
            let open = book.expanded.as_deref() == Some(&note.id);
            let owned = note.session_id == owner;
            if ui
                .add(
                    Button::new(RichText::new(&entry.title).size(12.5).color(if open {
                        GREEN
                    } else {
                        PAPER
                    }))
                    .wrap()
                    .min_size(vec2(ui.available_width(), 24.))
                    .fill(RAISED),
                )
                .clicked()
            {
                book.expanded = (!open).then(|| note.id.clone());
                book.remove = None;
            }
            let source = if owned {
                "This chat"
            } else {
                note.chat_title.as_str()
            };
            ui.add(
                Label::new(
                    RichText::new(format!("{} · {source}", entry.label()))
                        .size(11.)
                        .color(SECONDARY),
                )
                .truncate(),
            )
            .on_hover_text(source);
            if !open {
                return;
            }
            ui.label(RichText::new(&entry.body).size(12.));
            if !entry.checks.is_empty() {
                minor(ui, "Checks to review");
                ui.label(RichText::new(&entry.checks).size(12.));
            }
            if book.remove.as_deref() == Some(&note.id) {
                minor(ui, "Remove this note from the project?");
                ui.horizontal_wrapped(|ui| {
                    if action(ui, "Remove", true) {
                        deleting = Some(note.id.clone());
                    }
                    if action(ui, "Cancel", true) {
                        book.remove = None;
                    }
                });
            } else {
                ui.horizontal_wrapped(|ui| {
                    if action(ui, "Use in draft", can_draft) {
                        choice = Some(Choice::Draft(entry.clone()));
                    }
                    if owned {
                        if action(ui, "Edit", true) {
                            editing = Some(note.id.clone());
                        }
                        if action(ui, "Remove…", true) {
                            book.remove = Some(note.id.clone());
                        }
                    } else if action(ui, "Open chat", true) {
                        choice = Some(Choice::Open(note.session_id.clone()));
                    }
                });
                if !can_draft {
                    minor(ui, "Use an empty draft in an idle chat.");
                }
            }
        });
    }
    if count == 0 {
        minor(
            ui,
            if book.only_tasks {
                "No tasks on this page."
            } else {
                "Keep decisions and next steps with this folder. Notes enter a draft only when you choose."
            },
        );
    }
    if let Some(offset) = paging(ui, page.offset, page.next) {
        return Some(Choice::Request(book.load(offset)));
    }
    if let Some(id) = editing {
        book.edit(&id, "");
    }
    if let Some(id) = deleting {
        return Some(Choice::Request(book.delete(&id)));
    }
    choice
}

#[cfg(test)]
mod tests;
