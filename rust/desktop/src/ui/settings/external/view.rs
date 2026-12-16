use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn age(at: f64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    match now.saturating_sub(at as u64) {
        0..60 => "Just now".into(),
        n @ 60..3600 => format!("{} min ago", n / 60),
        n @ 3600..86400 => format!("{} h ago", n / 3600),
        n => format!("{} d ago", n / 86400),
    }
}

pub(super) fn code(ui: &mut Ui, text: &str) {
    ui.add(
        Label::new(RichText::new(text).monospace().size(12.))
            .selectable(true)
            .wrap(),
    );
}

fn button(ui: &mut Ui, m: &mut sidebar::Manager, label: &str) -> bool {
    let response = ui.add(Button::new(label).corner_radius(3.));
    m.watch(label, &response);
    response.clicked()
}

fn kind(value: &str) -> &'static str {
    match value {
        "message" => "Message",
        "cell" => "Cell",
        "snapshot" => "Snapshot",
        _ => "All",
    }
}

impl Panel {
    fn review(&self, ui: &mut Ui, m: &mut sidebar::Manager, trial: bool) -> Option<Action> {
        ui.strong("Save a frozen view of this chat?");
        ui.label("This saves retained messages, Python cells and snapshot metadata. These can contain private information.");
        ui.label(if trial {
            "The new view stays in the trial copy."
        } else {
            "The new view stays in this profile."
        });
        if let Some(selection) = &self.selected {
            ui.label("The current view will stay unchanged.");
            code(ui, &selection.id);
        }
        ui.weak("No prompt is sent. Saving a view won’t run earlier commands.");
        ui.add_space(6.);
        ui.horizontal_wrapped(|ui| {
            if button(ui, m, "Back") {
                Some(Action::Cancel)
            } else if button(ui, m, "Save view") {
                Some(Action::Save)
            } else {
                None
            }
        })
        .inner
    }

    fn list(&self, ui: &mut Ui, m: &mut sidebar::Manager) -> Option<Action> {
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            if button(ui, m, "Reload list") {
                action = Some(Action::List);
            }
            if self.views.is_some() && button(ui, m, "Capture view…") {
                action = Some(Action::Review);
            }
        });
        let Some(views) = &self.views else {
            return action;
        };
        ui.weak("Saved views keep the chat as it was when captured. Later messages stay outside earlier views.");
        if views.rows.is_empty() {
            ui.label("No saved views for this chat.");
        }
        for (index, (id, at)) in views.rows.iter().enumerate() {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                let hit = ui.small_button("Open");
                if index == 0 {
                    m.watch("Open saved view", &hit);
                }
                if hit.clicked() {
                    action = Some(Action::Open(index));
                }
                ui.label(age(*at));
            });
            code(ui, id);
        }
        if views.cursor.is_some() && button(ui, m, "Older views") {
            action = Some(Action::Older);
        }
        action
    }

    fn expanded(&self, ui: &mut Ui, m: &mut sidebar::Manager, detail: &Detail) -> Option<Action> {
        let row = self.records.as_ref()?.records.get(detail.row)?;
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            if button(ui, m, "Back to entries") {
                action = Some(Action::Back);
            }
            if detail.next.is_some() && button(ui, m, "Next text") {
                action = Some(Action::Continue);
            }
        });
        ui.strong(format!("{}  ·  {}", kind(row.kind), detail.part));
        code(ui, &row.key);
        ui.weak(if detail.total == 0 {
            "Empty text".into()
        } else {
            format!(
                "Characters {}–{} of {}",
                detail.offset + 1,
                detail.next.unwrap_or(detail.total),
                detail.total
            )
        });
        ui.separator();
        code(ui, &detail.text);
        if detail.next.is_some() && ui.small_button("Continue reading").clicked() {
            action = Some(Action::Continue);
        }
        action
    }

    fn browse(
        &mut self,
        ui: &mut Ui,
        m: &mut sidebar::Manager,
        can_export: bool,
    ) -> Option<Action> {
        let status = self.selected.as_ref()?;
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            if button(ui, m, "Back to views") {
                action = Some(Action::Back);
            }
            if button(ui, m, "Capture latest…") {
                action = Some(Action::Review);
            }
            if can_export && button(ui, m, "Export view…") {
                action = Some(Action::Export);
            }
        });
        code(ui, &status.id);
        let [messages, cells, snapshots] = status.counts;
        ui.weak(format!(
            "{messages} messages   ·   {cells} cells   ·   {snapshots} snapshots"
        ));
        if status.total == 0 {
            ui.label("This view is empty.");
            return action;
        }
        ui.separator();
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            for k in std::iter::once("").chain(KINDS) {
                changed |= ui.selectable_value(&mut self.kind, k, kind(k)).changed();
            }
        });
        let edit = ui.add(
            TextEdit::singleline(&mut self.query)
                .hint_text("Find text in this view")
                .desired_width(f32::INFINITY)
                .char_limit(1000),
        );
        m.watch("External context query", &edit);
        if changed || edit.changed() {
            self.records = None;
            self.notice = "";
        }
        ui.horizontal_wrapped(|ui| {
            if button(ui, m, "Read entries") {
                action = Some(Action::Page(false));
            }
            let search = ui.add_enabled(
                data::valid_query(&self.query),
                Button::new("Search view").corner_radius(3.),
            );
            m.watch("Search view", &search);
            if search.clicked() {
                action = Some(Action::Page(true));
            }
        });
        let Some(page) = &self.records else {
            ui.weak("Read entries in capture order or search retained text and snapshot metadata.");
            return action;
        };
        if page.incomplete > 0 {
            ui.label(format!(
                "Partial results. Search text is incomplete for {} cells.",
                page.incomplete
            ));
        }
        if page.records.is_empty() {
            ui.weak("No matching entries.");
        }
        for (index, row) in page.records.iter().enumerate() {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.strong(format!("{}  ·  {}", row.ordinal + 1, kind(row.kind)));
                if let Some(offset) = row.offset {
                    ui.weak(format!("Search offset {offset}"));
                }
            });
            if row.preview.is_empty() {
                ui.weak("No text preview.");
            } else {
                ui.add(Label::new(&row.preview).selectable(true).wrap());
            }
            ui.horizontal_wrapped(|ui| {
                let parts = &[
                    ("Result", "result"),
                    ("Source", "source"),
                    ("Text", "text"),
                    ("Output", "output"),
                ];
                if row.kind == "cell" {
                    for &(title, part) in parts {
                        if ui.small_button(title).clicked() {
                            action = Some(Action::Expand(index, part));
                        }
                    }
                } else {
                    let expand = ui.small_button("Expand");
                    if index == 0 {
                        m.watch("Expand entry", &expand);
                    }
                    if expand.clicked() {
                        action = Some(Action::Expand(index, "result"));
                    }
                }
            });
        }
        if page.cursor.is_some() && button(ui, m, "Next entries") {
            action = Some(Action::Next);
        }
        action
    }

    pub(in crate::ui::settings) fn draw(
        &mut self,
        ui: &mut Ui,
        deck: &Deck,
        trial: bool,
        m: &mut sidebar::Manager,
        now: Instant,
    ) -> Option<Value> {
        if !self.current(deck) {
            return None;
        }
        self.expire(now);
        ui.horizontal(|ui| {
            ui.strong("External context");
            ui.add(Label::new(RichText::new(deck.title()).weak()).truncate());
        });
        ui.separator();
        if self.export.is_some() {
            return self.draw_export(ui, deck, trial, now);
        }
        if self.pending.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            ui.weak(
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|p| matches!(p.read, Read::Save))
                {
                    "Saving view…"
                } else {
                    "Reading saved context…"
                },
            );
            return None;
        }
        if !self.notice.is_empty() {
            ui.label(self.notice);
        }
        let action = if self.reviewing {
            self.review(ui, m, trial)
        } else if let Some(detail) = &self.detail {
            self.expanded(ui, m, detail)
        } else if self.selected.is_some() {
            self.browse(ui, m, deck.context_export)
        } else {
            self.list(ui, m)
        };
        self.act(deck, action?, now)
    }
}
