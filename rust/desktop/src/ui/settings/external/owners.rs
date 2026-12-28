use super::*;
use std::collections::HashSet;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Child {
    pub id: String,
    pub name: String,
}

pub(super) struct Roster {
    pub items: Vec<Child>,
    truncated: bool,
}

impl Roster {
    pub fn parse(value: &Value) -> Option<Self> {
        let rows = value["items"].as_array().filter(|v| v.len() <= 100)?;
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for row in rows {
            let id = data::identifier(&row["child_id"], 512)?;
            if !seen.insert(id) || row["deletion_state"] != "" {
                return None;
            }
            items.push(Child {
                id: id.to_owned(),
                name: data::identifier(&row["name"], 256)
                    .unwrap_or("Agent")
                    .to_owned(),
            });
        }
        Some(Self {
            items,
            truncated: value["truncated"].as_bool()?,
        })
    }
}

impl Panel {
    fn can_jump(&self, deck: &Deck) -> bool {
        self.current(deck)
            && self.selected.is_none()
            && self.pending.is_none()
            && !self.reviewing
            && self.export.is_none()
    }

    pub(in crate::ui::settings) fn chat_jump(&self, ui: &mut Ui, deck: &Deck) -> Option<String> {
        if !self.can_jump(deck) {
            return None;
        }
        let mut destinations = deck
            .sessions
            .iter()
            .filter(|s| {
                !s.archived
                    && !s.id.is_empty()
                    && s.id != self.owner
                    && !s.id.starts_with("childchat_")
                    && !s.id.starts_with("worker:")
            })
            .peekable();
        destinations.peek()?;
        let mut jump = None;
        ComboBox::from_id_salt(("external-chat", &self.owner, self.epoch))
            .selected_text("Switch session…")
            .width(ui.available_width().min(300.))
            .show_ui(ui, |ui| {
                ui.weak("Switches this window to the selected chat.");
                for chat in destinations {
                    let title = if chat.title.is_empty() {
                        "New chat"
                    } else {
                        &chat.title
                    };
                    ui.push_id(&chat.id, |ui| {
                        if ui
                            .add(Button::selectable(false, title).truncate())
                            .on_hover_text(&chat.id)
                            .clicked()
                        {
                            jump = Some(chat.id.clone());
                        }
                    });
                }
            });
        jump
    }

    pub(super) fn source_picker(&mut self, ui: &mut Ui) -> Option<Action> {
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            if self.child.is_some() {
                if ui.small_button("Back to chat views").clicked() {
                    action = Some(Action::Source(None));
                }
            } else if ui
                .small_button(if self.roster.is_some() {
                    "Reload agents"
                } else {
                    "Agent views…"
                })
                .clicked()
            {
                action = Some(Action::Children);
            }
            let Some(roster) = &self.roster else { return };
            if roster.items.is_empty() {
                ui.weak("No available agents");
            } else {
                ComboBox::from_id_salt(("external-agent", &self.owner, self.epoch))
                    .selected_text("Select agent…")
                    .show_ui(ui, |ui| {
                        for (index, child) in roster.items.iter().enumerate() {
                            let selected = Some(child) == self.child.as_ref();
                            if ui
                                .selectable_label(
                                    selected,
                                    format!("{} · {}", child.name, child.id),
                                )
                                .clicked()
                                && !selected
                            {
                                action = Some(Action::Source(Some(index)));
                            }
                        }
                    });
            }
            if roster.truncated {
                ui.weak("Only the first group is listed. You can also enter an owned child ID.");
            }
        });
        if self.child.is_none() {
            ui.collapsing("Open an owned child by ID", |ui| {
                ui.weak(
                    "Only children of this session can be opened. The host verifies ownership.",
                );
                let edit = ui.add(
                    TextEdit::singleline(&mut self.child_id)
                        .id_salt(("owned child id", self.epoch, &self.owner))
                        .hint_text("Child ID")
                        .char_limit(512)
                        .desired_width(f32::INFINITY),
                );
                let valid = data::identifier(&json!(self.child_id.trim()), 512).is_some();
                if ui.add_enabled(valid, Button::new("Use child")).clicked()
                    || valid && edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
                {
                    action = Some(Action::EnterChild);
                }
            });
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::opened;
    use super::*;

    #[test]
    fn chat_jump_excludes_pending_review_or_changed_owner() {
        let (mut d, mut p, now) = opened();
        assert!(p.can_jump(&d));
        p.act(&d, Action::Review, now);
        assert!(!p.can_jump(&d));
        p.act(&d, Action::Cancel, now);
        let request = p.act(&d, Action::Children, now).unwrap();
        assert!(!p.can_jump(&d));
        p.failed(&request);
        assert!(p.can_jump(&d));
        d.epoch += 1;
        assert!(!p.can_jump(&d));
    }
}
