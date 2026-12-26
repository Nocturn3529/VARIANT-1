use super::*;
use zeroize::Zeroizing;

mod destination;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod folder;
mod receipt;
#[cfg(test)]
mod tests;
mod view;

use receipt::Saved;

const UNKNOWN: &str =
    "Export unconfirmed. The file may already exist. Check the destination before exporting again.";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Format {
    #[default]
    Markdown,
    JsonLines,
}

impl Format {
    fn name(self) -> &'static str {
        match self {
            Self::Markdown => "Markdown",
            Self::JsonLines => "JSON Lines",
        }
    }

    fn wire(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::JsonLines => "jsonl",
        }
    }
}

pub(super) enum Outcome {
    Saved(Saved),
    Exists,
    Refused,
    Unknown,
}

#[derive(Default)]
struct Choice {
    path: Zeroizing<String>,
    format: Format,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    picker: Option<folder::Picker>,
}

impl Choice {
    fn picking(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        return self.picker.is_some();
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        false
    }
}

enum Stage {
    Choose(Choice),
    Review(Choice),
    Pending {
        choice: Choice,
        key: String,
        until: Instant,
        sent: bool,
    },
    Done(Choice, Outcome),
}

pub(super) struct Export {
    pub(super) view: Status,
    stage: Stage,
    editor: Uuid,
}

enum Decision {
    Back,
    Review,
    Confirm,
    Done,
}

impl Export {
    pub(super) fn new(view: &Status) -> Self {
        Self {
            view: view.clone(),
            stage: Stage::Choose(Choice::default()),
            editor: Uuid::new_v4(),
        }
    }

    pub(super) fn matches(&self, msg: &Value) -> bool {
        matches!(&self.stage, Stage::Pending { key, .. } if msg["request_id"] == *key)
    }

    fn take(&mut self, owner: &str, cmd: &Value, now: Instant) -> bool {
        let Stage::Pending {
            choice,
            key,
            until,
            sent,
        } = &mut self.stage
        else {
            return false;
        };
        if *sent
            || now >= *until
            || cmd
                .as_object()
                .is_none_or(|fields| fields.len() != 10 + usize::from(self.view.child.is_some()))
            || match &self.view.child {
                Some(agent) => cmd["child_id"] != agent.id,
                None => cmd.get("child_id").is_some(),
            }
            || cmd["type"] != "external-context:request"
            || cmd["operation"] != "export"
            || cmd["chat_id"] != owner
            || cmd["request_id"] != *key
            || cmd["view_id"] != self.view.id
            || cmd["format"] != choice.format.wire()
            || cmd["path"] != choice.path.as_str()
            || cmd["approved_path"] != cmd["path"]
            || cmd["overwrite"] != false
            || cmd["user_initiated"] != true
        {
            return false;
        }
        *sent = true;
        true
    }
}

impl Panel {
    pub(in crate::ui::settings) fn editing_export(&self) -> bool {
        self.export.as_ref().is_some_and(|export| {
            matches!(export.stage, Stage::Review(_))
                || matches!(&export.stage, Stage::Choose(c) if c.picking() || !c.path.is_empty())
        })
    }

    pub(in crate::ui::settings) fn sending_export(&self) -> bool {
        self.export
            .as_ref()
            .is_some_and(|export| matches!(export.stage, Stage::Pending { .. }))
    }

    fn decide(&mut self, deck: &Deck, decision: Decision, now: Instant) -> Option<Value> {
        if !self.current(deck) {
            self.export = None;
            return None;
        }
        let mut export = self.export.take()?;
        let mut command = None;
        self.next_state();
        export.stage = match (export.stage, decision) {
            (Stage::Choose(_), Decision::Back) | (Stage::Done(..), Decision::Done) => return None,
            (Stage::Choose(choice), Decision::Review)
                if !choice.picking() && destination::valid(&choice.path) =>
            {
                Stage::Review(choice)
            }
            (Stage::Review(choice), Decision::Back) => Stage::Choose(choice),
            (Stage::Review(choice), Decision::Confirm) if destination::valid(&choice.path) => {
                let key = Uuid::new_v4().to_string();
                let mut request = json!({
                    "type":"external-context:request", "operation":"export", "request_id":key,
                    "chat_id":self.owner, "view_id":export.view.id, "format":choice.format.wire(),
                    "path":choice.path.as_str(), "approved_path":choice.path.as_str(),
                    "user_initiated":true, "overwrite":false
                });
                if let Some(child) = &export.view.child {
                    request["child_id"] = json!(child.id);
                }
                command = Some(request);
                Stage::Pending {
                    choice,
                    key,
                    until: now + TIMEOUT,
                    sent: false,
                }
            }
            (stage, _) => stage,
        };
        self.export = Some(export);
        command
    }

    pub(super) fn finish_export(&mut self, outcome: Outcome) {
        if let Some(mut export) = self.export.take() {
            if let Stage::Pending { choice, .. } = export.stage {
                export.stage = Stage::Done(choice, outcome);
                self.next_state();
            }
            self.export = Some(export);
        }
    }
}

impl Settings {
    pub(in crate::ui) fn check_external(&mut self, deck: &mut Deck, owner: bool) {
        if self
            .external
            .as_ref()
            .is_some_and(|p| !self.open || !owner || !p.current(deck))
        {
            self.discard_external(deck);
        }
    }

    pub(in crate::ui) fn context_window(&mut self, deck: &mut Deck, msg: &Value) {
        if msg["type"] == "chat:window:state"
            && msg["session_id"] == deck.active
            && matches!(msg["state"].as_str(), Some("detached" | "elsewhere"))
        {
            self.discard_external(deck);
        }
    }

    pub(in crate::ui) fn take_export(&mut self, deck: &Deck, cmd: &Value, now: Instant) -> bool {
        self.open
            && self.external.as_mut().is_some_and(|panel| {
                panel.current(deck)
                    && panel
                        .export
                        .as_mut()
                        .is_some_and(|export| export.take(&panel.owner, cmd, now))
            })
    }

    pub(in crate::ui) fn discard_external(&mut self, deck: &mut Deck) {
        if self.external.take().is_some_and(|p| p.sending_export()) {
            deck.notice = UNKNOWN.into();
        }
    }
}
