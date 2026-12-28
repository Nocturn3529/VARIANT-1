use super::{Action, Data, Duration, Instant, Panel, REVIEW, Uuid, Value, data, json};

pub const LIMIT: usize = 80_000;
const UNKNOWN: &str =
    "Delivery unconfirmed. Check this receipt or open Sent before composing another message.";
const UNVERIFIED: &str =
    "Couldn’t verify the saved receipt. Check again before sending anything else.";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Notice,
    Result,
}

impl Kind {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Notice => "notice",
            Self::Result => "result",
        }
    }
}

pub enum Stage {
    Edit,
    Review(Instant),
    Waiting {
        id: String,
        operation: &'static str,
        until: Instant,
    },
    Unconfirmed,
    Stored {
        sequence: u64,
        replied: bool,
    },
}

pub struct Composer {
    pub to: String,
    pub reply_to: Option<String>,
    pub name: String,
    pub stage: Stage,
    pub notice: &'static str,
    kind: Kind,
    body: String,
    restored_digest: Option<String>,
    request: String,
}

impl Composer {
    pub fn editor(&mut self) -> Option<(&mut String, &mut Kind)> {
        matches!(self.stage, Stage::Edit).then_some((&mut self.body, &mut self.kind))
    }

    pub fn preview(&self) -> (&str, Kind) {
        (self.body.trim(), self.kind)
    }

    pub fn request(&self) -> &str {
        &self.request
    }

    pub fn valid_body(&self) -> bool {
        !self.body.trim().is_empty()
            && self.body.chars().take(LIMIT + 1).count() <= LIMIT
            && !self
                .body
                .chars()
                .any(|c| data::hidden(c) && !matches!(c, '\n' | '\t'))
    }

    pub(super) fn waiting(&self) -> bool {
        matches!(self.stage, Stage::Waiting { .. })
    }

    pub(super) fn sending(&self) -> bool {
        matches!(
            self.stage,
            Stage::Waiting {
                operation: "send" | "reply",
                ..
            }
        )
    }

    fn uncertain(&mut self) {
        self.notice = if self.sending() { UNKNOWN } else { UNVERIFIED };
        self.stage = Stage::Unconfirmed;
    }

    pub(super) fn tick(&mut self, now: Instant) {
        match self.stage {
            Stage::Review(until) if now >= until => {
                self.stage = Stage::Edit;
                self.notice = "Review expired. Check the message again before sending.";
            }
            Stage::Waiting { until, .. } if now >= until => self.uncertain(),
            _ => {}
        }
    }

    pub(super) fn failed(&mut self, frame: &Value) -> bool {
        if matches!(&self.stage, Stage::Waiting { id, .. } if frame["request_id"] == *id) {
            self.uncertain();
            return true;
        }
        false
    }

    fn check(&self, chat: &str, row: &Value) -> bool {
        let sender = format!("chat:{chat}");
        let digest = crate::review::sha256(format!("{sender}\0{}", self.request).as_bytes());
        row["sender_peer_id"] == sender
            && row["target_peer_id"] == self.to
            && row["request_id"] == self.request
            && row["message_id"] == format!("peer_message_{}", &digest[..32])
            && row["in_reply_to"] == self.reply_to.as_deref().unwrap_or_default()
            && row["message_kind"] == self.kind.wire()
            && row["delivery"] == "follow_up"
            && match &self.restored_digest {
                None => row["content"] == self.body.trim(),
                Some(digest) => row["content"].as_str().is_some_and(|text| {
                    text.len() <= 4 * LIMIT && crate::review::sha256(text.as_bytes()) == *digest
                }),
            }
            && row["sequence"]
                .as_u64()
                .is_some_and(|n| n > 0 && n <= i64::MAX as u64)
            && matches!(row["state"].as_str(), Some("queued" | "replied"))
            && row["evidence"]["sender_kind"] == "variant_chat"
            && row["evidence"].get("sender_invocation").is_none()
    }

    pub(super) fn receive(&mut self, chat: &str, msg: &Value, lookups: &super::Lookups) -> bool {
        let Stage::Waiting { id, operation, .. } = &self.stage else {
            return false;
        };
        if msg["request_id"] != *id {
            return false;
        }
        let matches = msg["type"] == "peers:result"
            && msg["operation"] == *operation
            && msg["chat_id"] == chat
            && msg.get("session_id").is_none_or(|owner| owner == chat);
        let result = &msg["result"];
        if matches && msg["ok"] == true && msg["error"].is_null() && self.check(chat, result) {
            lookups.forget(chat, &self.request);
            self.stage = Stage::Stored {
                sequence: result["sequence"].as_u64().unwrap(),
                replied: result["state"] == "replied",
            };
            self.notice = "";
            return true;
        }
        if matches
            && self.sending()
            && msg["ok"] == false
            && result.is_null()
            && msg["error"]["commit_state"] == "not_committed"
            && msg["error"]["code"] != "peer_request_conflict"
        {
            self.notice = "The host declined this message. Review the recipient and text again.";
            self.stage = Stage::Edit;
            lookups.forget(chat, &self.request);
            self.request.clear();
        } else {
            self.uncertain();
        }
        false
    }

    fn submit(
        &mut self,
        chat: &str,
        now: Instant,
        operation: &'static str,
        id: String,
        mut command: Value,
    ) -> Value {
        command["type"] = format!("peers:{operation}").into();
        command["chat_id"] = chat.into();
        command["request_id"] = json!(id);
        self.stage = Stage::Waiting {
            id,
            operation,
            until: now + Duration::from_secs(15),
        };
        self.notice = "";
        command
    }

    fn act(&mut self, chat: &str, action: Action, now: Instant) -> Option<Value> {
        match action {
            Action::ReviewMessage if matches!(self.stage, Stage::Edit) && self.valid_body() => {
                self.stage = Stage::Review(now + REVIEW);
                self.notice = "";
            }
            Action::EditMessage if matches!(self.stage, Stage::Review(_)) => {
                self.stage = Stage::Edit
            }
            Action::SendMessage
                if matches!(self.stage, Stage::Review(until) if now < until)
                    && self.request.is_empty()
                    && self.valid_body() =>
            {
                let mut cmd = json!({"text":self.body.trim(), "delivery":"follow_up", "message_kind":self.kind.wire()});
                let operation = if let Some(parent) = &self.reply_to {
                    cmd["message_id"] = json!(parent);
                    "reply"
                } else {
                    cmd["peer_id"] = json!(self.to);
                    "send"
                };
                self.request = Uuid::new_v4().to_string();
                return Some(self.submit(chat, now, operation, self.request.clone(), cmd));
            }
            Action::InspectReceipt
                if matches!(self.stage, Stage::Unconfirmed | Stage::Stored { .. }) =>
            {
                let command = json!({"lookup_request_id":self.request});
                return Some(self.submit(
                    chat,
                    now,
                    "inspect",
                    Uuid::new_v4().to_string(),
                    command,
                ));
            }
            _ => {}
        }
        None
    }
}

impl Panel {
    pub(super) fn reopen_lookup(&mut self, request: &str) {
        if !self.messaging {
            return;
        }
        let Some(row) = self.lookups.find(&self.chat, request) else {
            return;
        };
        self.composer = Some(Composer {
            to: row.to,
            name: "Previous delivery".into(),
            kind: row.kind,
            reply_to: row.reply_to,
            body: String::new(),
            restored_digest: Some(row.digest),
            request: row.request,
            stage: Stage::Unconfirmed,
            notice: UNKNOWN,
        });
        self.serial = self.serial.wrapping_add(1);
    }

    pub fn editing_message(&self) -> bool {
        self.composer.as_ref().is_some_and(|c| {
            matches!(c.stage, Stage::Edit | Stage::Review(_)) && !c.body.trim().is_empty()
        })
    }

    pub(super) fn start_message(&mut self, action: Action) {
        if !self.messaging {
            return;
        }
        let (to, name, reply_to) = match (&self.data, action) {
            (Some(Data::Directory(entries)), Action::Compose(i)) => {
                let Some(row) = entries.get(i).filter(|e| !e.external && !e.archived) else {
                    return;
                };
                (&row.peer, row.name.clone(), None)
            }
            (Some(Data::Messages(entries)), Action::ReplyTo(i)) => {
                let Some(row) = entries.get(i).filter(|r| !r.sent) else {
                    return;
                };
                (
                    &row.peer,
                    format!("Reply to message #{}", row.sequence),
                    Some(row.id.clone()),
                )
            }
            _ => return,
        };
        if to
            .strip_prefix("chat:")
            .is_none_or(|id| id.trim().is_empty() || id == self.chat)
        {
            return;
        }
        if let Some((id, _)) = self.unconfirmed().into_iter().find(|(_, peer)| peer == to) {
            self.reopen_lookup(&id);
            return;
        }
        self.composer = Some(Composer {
            to: to.clone(),
            name,
            kind: if reply_to.is_some() {
                Kind::Result
            } else {
                Kind::Notice
            },
            reply_to,
            body: String::new(),
            restored_digest: None,
            request: String::new(),
            stage: Stage::Edit,
            notice: "",
        });
        self.serial = self.serial.wrapping_add(1);
    }

    pub(super) fn message_action(&mut self, action: Action, now: Instant) -> Option<Value> {
        if matches!(action, Action::Cancel) {
            self.composer = None;
            self.serial = self.serial.wrapping_add(1);
            return None;
        }
        if !self.messaging {
            return None;
        }
        let draft = self.composer.as_mut()?;
        if matches!(action, Action::ForgetLookup) && matches!(draft.stage, Stage::Unconfirmed) {
            self.lookups.forget(&self.chat, draft.request());
            self.composer = None;
            self.notice =
                "Lookup dismissed. Check Sent before retyping. The original may have arrived.";
            self.serial = self.serial.wrapping_add(1);
            return None;
        }
        let command = draft.act(&self.chat, action, now);
        if command.is_some() && draft.sending() {
            self.lookups.remember(&self.chat, draft);
        }
        self.serial = self.serial.wrapping_add(1);
        command
    }
}
