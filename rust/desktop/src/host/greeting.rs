use super::{Record, native_host};
use serde_json::Value;

pub(crate) struct Greeting {
    instance: String,
    version: String,
    trial: bool,
    pinned: Option<String>,
}

impl Greeting {
    pub(super) fn new(record: &Record, trial: bool, pinned: Option<&str>) -> Self {
        Self {
            instance: record.instance_id.clone(),
            version: record.version.clone(),
            trial,
            pinned: pinned.map(str::to_owned),
        }
    }

    pub(crate) fn accepts(&self, frame: &Value) -> bool {
        if frame["type"] != "hello"
            || frame["ready"] != true
            || frame["version"] != self.version
            || frame["instance_id"] != self.instance
        {
            return false;
        }
        if !native_host(frame)
            || frame["trial_profile"] != self.trial
            || frame["view_handoff"] != self.pinned.is_some()
        {
            return false;
        }
        match self.pinned.as_deref() {
            Some(chat) => frame["view_role"] == "detached_chat" && frame["view_chat_id"] == chat,
            None => {
                frame["view_role"] == "main"
                    && frame["view_chat_id"].as_str().is_some_and(|id| {
                        !id.is_empty() && id.trim() == id && !id.chars().any(char::is_control)
                    })
            }
        }
    }
}

#[cfg(test)]
mod tests;
