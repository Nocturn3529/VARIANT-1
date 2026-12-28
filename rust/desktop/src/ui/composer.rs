use super::*;
use crate::deck::turns::Action;
mod chrome;
mod meter;

mod suggestions;
#[cfg(test)]
mod tests;

pub(super) fn popup_frame(margin: i8) -> Frame {
    Frame::new()
        .fill(PANEL)
        .stroke((1., Color32::from_gray(55)))
        .inner_margin(margin)
        .shadow(epaint::Shadow {
            offset: [0, 6],
            blur: 22,
            spread: 0,
            color: Color32::from_black_alpha(105),
        })
}

fn plain_key(input: &mut InputState, expected: Key) -> bool {
    take_key(input, Modifiers::NONE, expected)
}

fn newline_shortcut(input: &InputState) -> Option<KeyboardShortcut> {
    // TextEdit also matches logically. Disable its shortcut for a chord such
    // as Shift+Alt+Enter while leaving those events available to other widgets.
    let modified = input.events.iter().any(|event| matches!(event,
        Event::Key { key:Key::Enter, pressed:true, modifiers, .. }
            if modifiers.matches_logically(Modifiers::SHIFT) && !modifiers.matches_exact(Modifiers::SHIFT)
    ));
    (!modified).then_some(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
}

#[derive(Default)]
pub(super) struct State {
    pub(super) new_chat: Option<(u64, String)>,
    suggestions: suggestions::Menu,
    pub(super) delivery: Delivery,
}

#[derive(Default)]
pub(super) struct Delivery {
    owner: Option<(u64, String, String, String)>,
    pub(super) queued: bool,
    pub(super) focus_draft: bool,
}

impl Delivery {
    fn bind(&mut self, deck: &Deck) {
        // A click belongs only to this frame's strip and its bound turn.
        self.focus_draft = false;
        let Some(turn) = deck
            .current()
            .and_then(|c| c.pending.as_ref())
            .filter(|turn| !turn.run.is_empty() && !turn.admission.is_empty() && !turn.stopping)
        else {
            *self = Self::default();
            return;
        };
        if !self
            .owner
            .as_ref()
            .is_some_and(|(epoch, chat, run, admission)| {
                *epoch == deck.epoch
                    && chat == &deck.active
                    && run == &turn.run
                    && admission == &turn.admission
            })
        {
            self.queued = false;
            self.owner = Some((
                deck.epoch,
                deck.active.clone(),
                turn.run.clone(),
                turn.admission.clone(),
            ));
        }
    }

    fn action(&self) -> Action {
        if self.queued {
            Action::FollowUp
        } else {
            Action::Steer
        }
    }
}

impl Desktop {
    pub(super) fn composer_bounds(&mut self, ui: &Ui, rect: Rect, width: f32, chips: f32) -> Rect {
        self.compose.delivery.bind(&self.deck);
        let draft = self.deck.current().map_or("", |c| c.draft.as_str());
        // Match the editor's wrapping and the original 18vh / 120pt cap.
        // Avoid a second full layout of very large drafts. The actual editor
        // retains the complete draft and scrolls once the cap is reached.
        let limit = (rect.height() * 0.18).clamp(38., 120.);
        let text_height = if draft.len() > 4096 {
            limit
        } else if draft.is_empty() {
            38.
        } else {
            ui.painter()
                .layout(
                    draft.to_owned(),
                    FontId::proportional(15.),
                    PAPER,
                    (width - 38.).max(1.),
                )
                .size()
                .y
                .ceil()
                .clamp(38., limit)
        };
        let height = 70. + text_height + chips + self.goal_header_height();
        Rect::from_center_size(
            rect.center_bottom() - vec2(0., 14. + height / 2.),
            vec2(width, height),
        )
    }

    pub(super) fn dismiss_composer(&mut self, ctx: &Context) -> bool {
        if self.menu
            || self.settings.open
            || Popup::is_any_open(ctx)
            || self.attachments.reviewing()
        {
            return false;
        }
        if self.dismiss_suggestions() {
            ctx.memory_mut(|m| m.request_focus(Id::unique(("draft", &self.deck.active))));
            ctx.request_repaint();
            return true;
        }
        false
    }

    // Only a matching new-chat acknowledgement may focus the draft. Never
    // claim a window or interrupt an editor the user opened while waiting.
    pub(super) fn receive_chat_frame(&mut self, ctx: &Context, value: Value) -> Vec<Value> {
        let follow = self.compose.new_chat.as_ref().is_some_and(|(epoch, key)| {
            *epoch == self.deck.epoch
                && self
                    .deck
                    .switching
                    .as_ref()
                    .is_some_and(|(id, _)| key == id)
                && value["type"] == "chat:session"
                && value["navigation"]["request_id"] == *key
        });
        let old_draft = Id::unique(("draft", &self.deck.active));
        let commands = self.deck.ingest(value);
        if self.deck.switching.is_none() {
            self.compose.new_chat = None;
            if follow
                && self.deck.ready()
                && self.commands_available()
                && !self.list_only
                && !self.focus_search
                && ctx.input(|i| i.focused)
                && !Popup::is_any_open(ctx)
                && (!ctx.text_edit_focused() || ctx.memory(|m| m.has_focus(old_draft)))
            {
                ctx.memory_mut(|m| m.request_focus(Id::unique(("draft", &self.deck.active))));
            }
        }
        commands
    }

    pub(super) fn render_composer(&mut self, ui: &mut Ui, box_rect: Rect, files_height: f32) {
        let w = box_rect.width();
        let active = self.deck.active.clone();
        self.composer = box_rect;
        let focus = Id::unique(("draft", &active));
        let p = ui.painter().clone();
        let engaged = ui.memory(|m| m.has_focus(focus));
        self.paste_images(ui, engaged);
        chrome::surface(ui, box_rect, focus, engaged);
        if files_height > 0. {
            self.draft_files(ui, box_rect);
        }
        let header = self.goal_header_height();
        let input = Rect::from_min_max(
            box_rect.min + vec2(19., 17. + files_height + header),
            box_rect.right_bottom() - vec2(19., 53.),
        );
        let editor_clicked = self.goal_header(ui, box_rect, input, header);
        let ready = self.deck.ready();
        let waiting = self.deck.current().is_some_and(|c| c.pending.is_some());
        let show_delivery =
            self.deck.supports_turn_controls() && self.compose.delivery.owner.is_some();
        let enabled = ui.is_enabled()
            && ready
            && !self.voice_modal_active()
            && !self.attachments.busy()
            && self.deck.recovery.status().is_none()
            && !self.deck.questions.pending(&active)
            && self.reviews.pending.is_none()
            && self.computer.pending.is_none()
            && !self.tasks.open
            && self.deck.library.edit.is_none()
            && !self.deck.deletion.active()
            && !self.menu
            && !self.settings.open
            && !self.footer_ui.blocking();
        let can_type = enabled && !Popup::is_any_open(ui.ctx());
        let completed = self.suggest(ui, focus, can_type);
        if engaged
            && can_type
            && !waiting
            && let Some(chat) = self.deck.chats.get_mut(&active)
            && !chat.history_unavailable
            && chat.draft.is_empty()
            && (!chat.files.is_empty() || !chat.mentions.is_empty())
            && ui.input_mut(|i| plain_key(i, Key::Backspace))
        {
            remove_last_chip(chat);
        }
        let send_enabled = enabled
            && self.deck.current().is_some_and(|c| {
                c.controls_idle()
                    && c.has_input()
                    && (!waiting
                        || show_delivery
                            && c.controls.ready()
                            && c.files.is_empty()
                            && c.mentions.is_empty()
                            && crate::goals::shortcut(&c.draft).is_none())
            });
        let enter = engaged
            && can_type
            && !completed
            && send_enabled
            && ui.input_mut(|i| plain_key(i, Key::Enter));
        if let Some(chat) = self.deck.chats.get_mut(&active) {
            let mut editor = sub(ui, input, ("editor", &active));
            ScrollArea::vertical()
                .id_salt("draft-scroll")
                .auto_shrink([false, true])
                .show(&mut editor, |ui| {
                    let editor = ui.add(
                        TextEdit::multiline(&mut chat.draft)
                            .interactive(
                                !chat.history_unavailable && !self.deck.deletion.committing(),
                            )
                            .id(focus)
                            .font(FontId::proportional(15.))
                            .desired_width(f32::INFINITY)
                            .desired_rows((input.height() / 20.).floor().max(2.) as usize)
                            .frame(Frame::NONE)
                            .hint_text(
                                RichText::new(if show_delivery && chat.controls.synced {
                                    if self.compose.delivery.queued {
                                        "Queue after this reply…"
                                    } else {
                                        "Steer at the next step…"
                                    }
                                } else {
                                    "Ask VARIANT-1 anything…"
                                })
                                .size(14.5)
                                .color(Color32::from_gray(175)),
                            )
                            .return_key(ui.input(newline_shortcut)),
                    );
                    if editor.changed() {
                        chat.goals.draft_edited();
                    }
                    // TextEdit surrenders focus on an outside click as it is
                    // registered. Hand off from composer controls afterwards.
                    let delivery_clicked =
                        std::mem::take(&mut self.compose.delivery.focus_draft) && show_delivery;
                    if (delivery_clicked || editor_clicked || completed)
                        && can_type
                        && !chat.history_unavailable
                    {
                        editor.request_focus();
                    }
                    self.manager.watch("Chat draft", &editor);
                });
        }
        let attachment_width = self.attach_button(ui, box_rect);
        let center = box_rect.left_bottom() + vec2(15. + attachment_width, -30.);
        let label_text = self
            .deck
            .current()
            .map_or_else(|| "Choose model".into(), |c| c.model_label());
        let pending = self
            .deck
            .setting
            .as_ref()
            .filter(|change| change.owner == active);
        let setup_needed = pending.is_none() && self.model_setup_needed();
        let label_text = if let Some(change) = pending {
            let action = if change.future {
                "New chats"
            } else {
                "Applying"
            };
            format!("{action} · {}", change.target.model)
        } else if setup_needed {
            "Continue setup".to_owned()
        } else {
            label_text
        };
        let delivery_width = if show_delivery { 40. } else { 0. };
        // Leave room for the compact Context ring while long model names truncate.
        let voice_width = if cfg!(target_os = "macos") && !waiting && !self.pinned {
            38.
        } else {
            0.
        };
        let meter_width = if self.pinned { 0. } else { 32. };
        let available = w - 62. - attachment_width - delivery_width - voice_width - meter_width;
        let model_w = (label_text.chars().count() as f32 * 6.4 + 60.)
            .clamp(130., 260.)
            .min(available.max(44.));
        self.model = Rect::from_center_size(center + vec2(model_w * 0.5, 0.), vec2(model_w, 31.));
        let hit = if self.pinned {
            ui.interact(
                self.model,
                Id::unique(("pinned-model", &active)),
                Sense::hover(),
            )
            .on_hover_text("Dock the chat to change its model")
        } else {
            ui.interact(
                self.model,
                Id::unique(("select-model", &active)),
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand)
        };
        hit.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                ready && !self.pinned && !waiting,
                "Select model",
            )
        });
        chrome::model(
            &p,
            &hit,
            &label_text,
            self.deck
                .current()
                .and_then(|c| c.route["provider"].as_str()),
            self.pinned,
            self.menu,
        );
        if pending.is_some() {
            hit.clone().on_hover_text(&label_text);
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        } else if hit.hovered()
            && let Some(chat) = self.deck.current()
            && let (Some(provider), Some(model)) = (
                chat.route["provider"].as_str(),
                chat.route["model"].as_str(),
            )
        {
            hit.clone().on_hover_text(format!("{provider} · {model}"));
        }
        if !self.pinned && ready && !waiting {
            if setup_needed {
                self.manager.watch("Continue setup", &hit);
            }
            if hit.clicked() {
                if !self.menu && setup_needed {
                    self.open_model_onboarding(ui.ctx());
                } else {
                    self.menu = !self.menu;
                    if self.menu {
                        self.models.open();
                    }
                }
            }
        }
        self.send =
            Rect::from_center_size(box_rect.right_bottom() - vec2(30., 30.), vec2(32., 32.));
        #[cfg(not(target_os = "macos"))]
        let right = self.send.left();
        #[cfg(target_os = "macos")]
        let right = if self.pinned {
            self.send.left()
        } else {
            self.dictation_button(ui, waiting)
        };
        let right = right - delivery_width;
        if !self.pinned && right - self.model.right() >= 32. {
            self.context_meter(ui, right);
        }
        if !waiting
            && right - self.model.right() >= 173.
            && enabled
            && self.commands_available()
            && !Popup::is_any_open(ui.ctx())
            && chrome::palette(ui, right, self.send.center().y)
        {
            self.open_commands(ui.ctx());
        }
        let goal_shortcut = self
            .deck
            .current()
            .is_some_and(|c| crate::goals::shortcut(&c.draft).is_some());
        let needs_setup = !waiting && !goal_shortcut && self.draft_needs_setup();
        let mut deliver = false;
        if show_delivery {
            let rect = self.send.translate(vec2(-40., 0.));
            let title = if self.compose.delivery.queued {
                "Queue follow-up"
            } else {
                "Send steering message"
            };
            let button = ui.interact(rect, Id::unique(("deliver", &active)), Sense::click());
            button.widget_info(|| WidgetInfo::labeled(Role::Button, send_enabled, title));
            if send_enabled {
                self.manager.watch(title, &button);
            }
            chrome::submit(
                ui,
                &button,
                send_enabled,
                false,
                self.compose.delivery.queued,
            );
            deliver = button.on_hover_text(title).clicked() && send_enabled;
        }
        let hit = ui
            .interact(self.send, Id::unique(("submit", &active)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        hit.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                send_enabled || waiting,
                if waiting {
                    "Stop"
                } else if needs_setup {
                    "Continue setup and keep your draft"
                } else if goal_shortcut {
                    "Set a chat goal"
                } else {
                    "Send"
                },
            )
        });
        chrome::submit(ui, &hit, send_enabled || waiting, waiting, false);
        if goal_shortcut && !waiting && send_enabled {
            self.manager.watch("Review goal draft", &hit);
        }
        if waiting {
            self.manager.watch("Stop", &hit);
            hit.clone().on_hover_text("Stop current turn");
        } else if needs_setup {
            hit.clone()
                .on_hover_text("Continue setup · your draft and attachments stay here");
        } else if goal_shortcut {
            hit.clone().on_hover_text("Set a chat goal");
        }
        if waiting && hit.clicked() {
            let cmd = self.deck.cancel();
            self.post(cmd);
        } else if needs_setup && (enter || hit.clicked() && send_enabled) {
            self.route_to_setup(ui.ctx());
        } else if !waiting && goal_shortcut && (enter || hit.clicked() && send_enabled) {
            if self.can_open_control(turns::Control::Goal) {
                let cmd = self.deck.submit();
                self.post(cmd);
                if self.deck.current().is_some_and(|c| c.notice.is_empty()) {
                    self.open_control(turns::Control::Goal);
                }
            } else if let Some(chat) = self.deck.chats.get_mut(&active) {
                chat.notice = "Use /goal in the main window with a connected goal service.".into();
            }
        } else if waiting && (enter || deliver) {
            let cmd = self.deck.turn_action(self.compose.delivery.action());
            self.post(cmd);
            ui.memory_mut(|m| m.request_focus(focus));
        } else if enter || hit.clicked() && send_enabled {
            let cmd = if self.attachments.busy() || !self.validate_mentions() {
                None
            } else {
                self.deck.submit()
            };
            self.post(cmd);
            ui.memory_mut(|m| m.request_focus(focus));
        }
        if self.menu {
            self.picker(ui);
        }
    }
}

fn remove_last_chip(chat: &mut crate::deck::Chat) {
    if let Some(last) = chat.mentions.items().len().checked_sub(1) {
        chat.mentions.remove(last);
    } else if let Some(last) = chat.files.items().len().checked_sub(1) {
        chat.files.remove(last);
    }
}

impl Desktop {
    fn goal_header_height(&self) -> f32 {
        if self
            .deck
            .current()
            .is_some_and(|c| crate::goals::shortcut(&c.draft).is_some())
        {
            24.
        } else {
            0.
        }
    }

    fn goal_header(&mut self, ui: &mut Ui, bounds: Rect, input: Rect, header: f32) -> bool {
        let active = &self.deck.active;
        let Some(chat) = self.deck.chats.get_mut(active) else {
            return false;
        };
        let Some(objective) = crate::goals::shortcut(&chat.draft) else {
            return false;
        };
        let info = if objective.is_empty() {
            "Goal · What should the agent accomplish?".to_owned()
        } else {
            let count = objective.chars().take(32_001).count();
            if count > 32_000 {
                "Goal · over 32,000 characters".into()
            } else {
                format!(
                    "Goal · ≈ {} tokens · {count} / 32,000 characters",
                    count.div_ceil(4)
                )
            }
        };
        let line = Rect::from_min_max(
            input.left_top() - vec2(0., header + 4.),
            pos2(bounds.right() - 14., input.top() - 4.),
        );
        let exit = Rect::from_center_size(line.right_center() - vec2(32., 0.), vec2(64., 22.));
        fit(
            ui.painter(),
            Rect::from_min_max(line.min, pos2(exit.left() - 5., line.bottom())),
            &info,
            12.,
            GREEN,
        );
        if ui
            .put(exit, Button::new("Exit goal").small())
            .on_hover_text("Keep the objective as a regular draft")
            .clicked()
        {
            chat.draft = objective.to_owned();
            chat.goals.draft_edited();
            suggestions::set_cursor(ui.ctx(), active, chat.draft.chars().count());
            return true;
        }
        false
    }
}
