use super::*;

pub(in crate::ui) struct ChatDrag {
    id: String,
    epoch: u64,
}

impl ChatDrag {
    pub(in crate::ui) fn new(id: &str, epoch: u64) -> Self {
        Self {
            id: id.into(),
            epoch,
        }
    }

    fn target(&self, deck: &Deck) -> bool {
        self.epoch != 0
            && self.epoch == deck.epoch
            && !self.id.is_empty()
            && self.id != deck.active
            && deck.sessions.iter().any(|s| s.id == self.id && !s.archived)
    }
}

impl Desktop {
    pub(super) fn split_drop(&mut self, ui: &Ui, area: Rect, blocked: bool) {
        let ctx = ui.ctx();
        if blocked
            || !ui.is_enabled()
            || !self.windows.supported
            || self.windows.has_inline()
            || self.deck.switching.is_some()
            || self.pinned
            || Popup::is_any_open(ctx)
        {
            return;
        }
        let Some(drag) = DragAndDrop::payload::<ChatDrag>(ctx) else {
            return;
        };
        if !drag.target(&self.deck) || self.windows.opening(&drag.id) {
            return;
        }
        let Some(pos) = ui
            .input(|i| i.pointer.interact_pos())
            .filter(|p| area.contains(*p))
        else {
            return;
        };
        let below = pos.y > area.top() + area.height() * 0.65;
        let mut guide = area;
        if below {
            guide.min.y = area.center().y;
        } else {
            guide.min.x = area.center().x;
        }
        let painter = ctx.layer_painter(LayerId::new(Order::Foreground, Id::unique("split chat")));
        painter.rect_filled(guide, 0., Color32::from_black_alpha(160));
        painter.text(
            guide.center(),
            Align2::CENTER_CENTER,
            if below { "Open below" } else { "Open beside" },
            semibold(14.),
            PAPER,
        );
        if ui.input(|i| i.pointer.button_released(PointerButton::Primary) && i.focused) {
            DragAndDrop::take_payload::<ChatDrag>(ctx);
            self.open_split_chat(ctx, &drag.id, below);
        }
    }

    pub(in crate::ui) fn dock_keys(&mut self, ctx: &Context) -> bool {
        if self.pinned
            || self.menu
            || self.deck.switching.is_some()
            || self.dock.dragging()
            || Popup::is_any_open(ctx)
        {
            return false;
        }
        let key = |mods, key| ctx.input_mut(|i| take_key(i, mods, key));
        let command = Modifiers::COMMAND;
        let shift = command | Modifiers::SHIFT;
        let target = if key(command, Key::J) {
            Some(Pane::Files)
        } else if key(command, Key::G) {
            Some(Pane::Changes)
        } else {
            #[cfg(any(windows, target_os = "macos"))]
            if key(shift, Key::L) {
                #[cfg(windows)]
                if !self.browser_available() {
                    return false;
                }
                if !self.web_open() {
                    self.toggle_pane(Pane::Browser);
                }
                self.dock.reveal(Pane::Browser);
                self.list_only = false;
                return true;
            }
            None
        };
        if let Some(pane) = target {
            self.toggle_pane(pane);
            return true;
        }
        if key(shift, Key::T) {
            if let Some(pane) = self.dock.closed.pop()
                && !self.open_panes().contains(&pane)
            {
                self.toggle_pane(pane);
            }
            return true;
        }
        if !ctx.text_edit_focused()
            && self.dock.focus.tool()
            && self.dock.visible(self.dock.focus)
            && key(command, Key::W)
        {
            self.toggle_pane(self.dock.focus);
            return true;
        }
        let panes: Vec<_> = self
            .dock
            .tiles
            .items()
            .filter(|p| {
                !self.dock.detached(*p)
                    && !self.dock.view.minimized.contains(p)
                    && (!p.tool() || !self.dock.view.hidden)
            })
            .collect();
        if panes.len() < 2 {
            return false;
        }
        let prev = key(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab);
        let next = if prev || key(Modifiers::CTRL, Key::Tab) {
            let i = panes
                .iter()
                .position(|p| *p == self.dock.focus)
                .unwrap_or_default();
            Some((i + if prev { panes.len() - 1 } else { 1 }) % panes.len())
        } else {
            [
                Key::Num1,
                Key::Num2,
                Key::Num3,
                Key::Num4,
                Key::Num5,
                Key::Num6,
                Key::Num7,
                Key::Num8,
                Key::Num9,
            ]
            .iter()
            .take(panes.len())
            .position(|k| key(command, *k))
        };
        if let Some(index) = next {
            self.dock.reveal(panes[index]);
            self.list_only = false;
            ctx.request_repaint();
        }
        next.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chat_drag_excludes_same_chat_archived_chats_and_a_previous_connection() {
        let mut deck = Deck::default();
        deck.active = "a".into();
        deck.epoch = 3;
        deck.sessions.push(crate::deck::Summary {
            id: "b".into(),
            ..Default::default()
        });
        let drag = ChatDrag::new("b", 3);
        assert!(drag.target(&deck));
        assert!(!ChatDrag::new("a", 3).target(&deck));
        assert!(!ChatDrag::new("b", 2).target(&deck));
        deck.sessions[0].archived = true;
        assert!(!drag.target(&deck));
    }
}
