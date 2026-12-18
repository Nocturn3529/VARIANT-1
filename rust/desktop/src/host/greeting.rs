use super::{Record, Runtime};
use serde_json::Value;

pub(crate) struct Greeting {
    instance: String,
    version: String,
    runtime: Runtime,
    trial: bool,
    pinned: Option<String>,
}

impl Greeting {
    pub(super) fn new(
        record: &Record,
        runtime: Runtime,
        trial: bool,
        pinned: Option<&str>,
    ) -> Self {
        Self {
            instance: record.instance_id.clone(),
            version: record.version.clone(),
            runtime,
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
        match self.runtime {
            Runtime::Python | Runtime::Adapter => {
                !self.trial
                    && self.pinned.is_none()
                    && [
                        "host_runtime",
                        "service_runtime",
                        "trial_profile",
                        "view_role",
                        "view_handoff",
                        "view_chat_id",
                    ]
                    .iter()
                    .all(|key| frame.get(*key).is_none())
            }
            Runtime::Native => {
                if frame["host_runtime"] != "rust"
                    || frame["service_runtime"] != "native"
                    || frame["trial_profile"] != self.trial
                    || frame["view_handoff"] != self.pinned.is_some()
                {
                    return false;
                }
                match self.pinned.as_deref() {
                    Some(chat) => {
                        frame["view_role"] == "detached_chat" && frame["view_chat_id"] == chat
                    }
                    None => {
                        frame["view_role"] == "main"
                            && frame["view_chat_id"].as_str().is_some_and(|id| {
                                !id.is_empty()
                                    && id.trim() == id
                                    && !id.chars().any(char::is_control)
                            })
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
