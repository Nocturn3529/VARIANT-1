use super::{invalid, PeerService};
use anyhow::Result;
use serde_json::{json, Value};

pub(super) type Observer = Box<dyn Fn(&Change<'_>) + Send + Sync>;

pub struct Change<'a> {
    sender: Option<&'a str>,
    recipient: Option<&'a str>,
    message: &'a str,
    revision: i64,
}

impl<'a> Change<'a> {
    fn committed(row: &'a Value) -> Option<Self> {
        let chat = |key: &str| {
            row[key]
                .as_str()?
                .strip_prefix("chat:")
                .filter(|s| !s.is_empty())
        };
        Some(Self {
            sender: chat("sender_peer_id"),
            recipient: chat("target_peer_id"),
            message: row["message_id"].as_str().filter(|s| !s.is_empty())?,
            revision: row["revision"].as_i64().filter(|&n| n > 0)?,
        })
    }

    pub fn for_chat(&self, chat: &str) -> Option<Value> {
        if self.sender != Some(chat) && self.recipient != Some(chat) {
            return None;
        }
        Some(json!({
            "type":"peer:changed", "chat_id":chat, "peer_id":format!("chat:{chat}"),
            "message_id": self.message, "revision":self.revision
        }))
    }
}

impl PeerService {
    pub fn on_change(&self, listener: impl Fn(&Change<'_>) + Send + Sync + 'static) -> Result<()> {
        self.observer
            .set(Box::new(listener))
            .map_err(|_| invalid("Peer listener already installed"))
    }

    pub(super) fn changed(&self, row: &Value) {
        if let (Some(observer), Some(change)) = (self.observer.get(), Change::committed(row)) {
            observer(&change);
        }
    }
}
