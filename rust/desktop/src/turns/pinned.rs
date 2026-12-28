use super::*;

impl Deck {
    pub(crate) fn owns_origin(&self, id: &str) -> bool {
        self.supports_turn_controls() && self.origin == id
    }

    // The window's command allowlist restricts message kinds. For turn writes,
    // also check the exact intent still held by this connection before posting.
    pub(crate) fn permits_window_turn(&self, cmd: &Value) -> bool {
        let kind = cmd["type"].as_str().unwrap_or_default();
        if !matches!(
            kind,
            "chat"
                | "cancel"
                | "chat:pause"
                | "chat:resume"
                | "chat:queue:remove"
                | "chat:queue:continue"
                | "chat:execution:get"
        ) {
            return true;
        }
        if cmd["session_id"] != self.active
            || self.active.is_empty()
            || self.epoch == 0
            || !self.supports_turn_controls()
        {
            return false;
        }
        let Some(chat) = self.current() else {
            return false;
        };
        let controls = &chat.controls;
        if kind == "chat:execution:get" {
            return controls.read.as_ref().is_some_and(|read| {
                read.run == controls.run
                    && read.admission == controls.admission
                    && read.command(&self.active) == *cmd
            });
        }
        if !self.ready() {
            return false;
        }
        let fields = cmd.as_object().map_or(0, |obj| obj.len());
        if kind == "cancel" {
            return fields == 4
                && chat.pending.as_ref().is_some_and(|turn| {
                    turn.stopping
                        && !turn.run.is_empty()
                        && !turn.admission.is_empty()
                        && cmd["run_id"] == turn.run
                        && cmd["admission_id"] == turn.admission
                });
        }
        if self.questions.pending(&self.active) || chat.goals.writing() {
            return false;
        }
        if kind == "chat" && cmd.get("delivery").is_none() {
            return chat.pending.as_ref().is_some_and(|turn| {
                turn.run.is_empty()
                    && turn.admission.is_empty()
                    && !turn.ticket.is_empty()
                    && cmd["ticket_id"] == turn.ticket
                    && cmd["request_id"] == turn.ticket
                    && cmd["client_id"] == self.client
                    && cmd["text"] == turn.text
                    && fields == 6 + usize::from(cmd.get("attachments").is_some())
            });
        }
        let Some(write) = controls.write.as_ref() else {
            return false;
        };
        if write.epoch != self.epoch
            || !controls.synced
            || cmd["request_id"] != write.key
            || write
                .key
                .split_once('.')
                .is_none_or(|(origin, _)| origin != self.origin)
        {
            return false;
        }
        if let Action::Remove(ticket) | Action::Continue(ticket) = &write.action {
            let remove = matches!(write.action, Action::Remove(_));
            return fields == 5
                && cmd["ticket_id"] == *ticket
                && write.revision == controls.revision
                && controls
                    .revision
                    .is_some_and(|rev| cmd["expected_revision"] == rev)
                && controls.items.iter().any(|item| {
                    &item.ticket == ticket
                        && if remove {
                            kind == "chat:queue:remove" && item.removable()
                        } else {
                            kind == "chat:queue:continue"
                                && item.state == "parked"
                                && chat.pending.is_none()
                        }
                });
        }
        if !controls.active(cmd) || !chat.active_turn(&controls.run, &controls.admission) {
            return false;
        }
        match write.action {
            Action::Pause => {
                fields == 5 && kind == "chat:pause" && controls.pause == Pause::Running
            }
            Action::Resume => {
                fields == 5 && kind == "chat:resume" && controls.pause != Pause::Running
            }
            Action::Steer | Action::FollowUp => {
                let delivery = if matches!(write.action, Action::Steer) {
                    "steer"
                } else {
                    "follow_up"
                };
                fields == 9
                    && kind == "chat"
                    && cmd["delivery"] == delivery
                    && cmd["client_id"] == self.client
                    && controls
                        .input
                        .as_ref()
                        .is_some_and(|input| input.matches(cmd) && cmd["text"] == input.text.trim())
            }
            _ => false,
        }
    }
}
