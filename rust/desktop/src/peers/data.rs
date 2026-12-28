use super::{PAGE, Query, controller::Control};
use crate::local_models::hex;
use serde_json::{Value, json};
use std::collections::HashSet;
use zeroize::Zeroizing;

pub(super) fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

fn id(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| {
        !s.is_empty()
            && *s == s.trim()
            && s.chars().take(513).count() <= 512
            && !s.chars().any(hidden)
    })
}

fn literal(value: &Value, limit: usize) -> Option<String> {
    let text = value.as_str()?;
    if text.chars().take(limit + 1).count() > limit {
        return None;
    }
    Some(
        text.replace("\r\n", "\n")
            .replace(|c| hidden(c) && !matches!(c, '\n' | '\t'), "�"),
    )
}

pub struct Entry {
    pub peer: String,
    pub name: String,
    pub status: String,
    pub external: bool,
    pub archived: bool,
}

pub struct Message {
    pub id: String,
    pub request: Option<String>,
    pub peer: String,
    pub sent: bool,
    pub kind: &'static str,
    pub body: String,
    pub sequence: u64,
}

pub enum Data {
    Directory(Vec<Entry>),
    Messages(Vec<Message>),
    Bridge(Bridge),
}

impl Data {
    pub(crate) fn read(chat: &str, query: &Query, raw: &Value) -> Option<(Self, Option<Query>)> {
        match query {
            Query::Bridge => Some((Self::Bridge(Bridge::read(chat, raw)?), None)),
            Query::Directory { search, offset } => {
                let rows = raw["items"].as_array()?;
                let more = raw["has_more"].as_bool()?;
                if rows.len() > PAGE || (more && rows.len() != PAGE) {
                    return None;
                }
                let mut seen = HashSet::new();
                let mut entries = Vec::new();
                for row in rows {
                    let peer = id(&row["peer_id"])?;
                    if !seen.insert(peer) {
                        return None;
                    }
                    let external = match row["kind"].as_str()? {
                        "variant_chat"
                            if peer.strip_prefix("chat:") == Some(id(&row["chat_id"])?) =>
                        {
                            false
                        }
                        "external_harness" if !peer.starts_with("chat:") => true,
                        _ => return None,
                    };
                    entries.push(Entry {
                        peer: peer.into(),
                        name: literal(&row["display_name"], 4096)?.replace(['\t', '\n'], " "),
                        status: id(&row["status"])?.to_owned(),
                        external,
                        archived: row["archived"] == true,
                    });
                }
                let next = if more {
                    let next = raw["next_offset"].as_u64()?;
                    if next != offset.checked_add(PAGE as u64)? || next > i32::MAX as u64 {
                        return None;
                    }
                    Some(Query::Directory {
                        search: search.clone(),
                        offset: next,
                    })
                } else {
                    None
                };
                Some((Self::Directory(entries), next))
            }
            Query::Inbox { .. } | Query::Sent { .. } | Query::History { .. } => {
                messages(chat, query, raw)
            }
        }
    }
}

fn messages(chat: &str, query: &Query, raw: &Value) -> Option<(Data, Option<Query>)> {
    let owner = format!("chat:{chat}");
    if raw["peer_id"] != owner {
        return None;
    }
    let (other, mut edge) = match query {
        Query::Inbox { before }
            if raw["direction"] == "incoming" && raw["other_peer_id"].is_null() =>
        {
            (None, *before)
        }
        Query::Sent { before }
            if raw["direction"] == "outgoing" && raw["other_peer_id"].is_null() =>
        {
            (None, *before)
        }
        Query::History { peer, after } if raw["other_peer_id"] == *peer => (Some(peer), *after),
        _ => return None,
    };
    let rows = raw["messages"].as_array()?;
    if rows.len() > PAGE + usize::from(other.is_some()) {
        return None;
    }
    let mut seen = HashSet::new();
    let mut messages = Vec::new();
    for row in rows {
        let sequence = row["sequence"]
            .as_u64()
            .filter(|v| *v > 0 && *v <= i64::MAX as u64)?;
        let sender = id(&row["sender_peer_id"])?;
        let target = id(&row["target_peer_id"])?;
        let sent = sender == owner;
        let peer = if sent { target } else { sender };
        let message_id = id(&row["message_id"])?;
        if !seen.insert(message_id)
            || peer == owner
            || (!sent && target != owner)
            || if let Some(peer_id) = other {
                peer != peer_id || sequence <= edge
            } else {
                sent != matches!(query, Query::Sent { .. }) || (edge != 0 && sequence >= edge)
            }
        {
            return None;
        }
        edge = sequence;
        let kind = match row["message_kind"].as_str()? {
            "request" => "Request",
            "notice" => "Notice",
            "result" => "Result",
            _ => return None,
        };
        messages.push(Message {
            id: message_id.into(),
            request: if sent {
                id(&row["request_id"]).map(str::to_owned)
            } else {
                None
            },
            peer: peer.to_owned(),
            sent,
            kind,
            body: literal(&row["content"], 80_000)?,
            sequence,
        });
    }
    let next = if let Some(peer) = other {
        if raw["cursor"].as_u64()? != edge {
            return None;
        }
        if messages.len() > PAGE {
            messages.pop();
            Some(Query::History {
                peer: peer.clone(),
                after: messages.last()?.sequence,
            })
        } else {
            None
        }
    } else {
        if raw["cursor"].as_u64()? != messages.first().map_or(0, |m| m.sequence) {
            return None;
        }
        if raw["has_more"].as_bool()? {
            if messages.len() != PAGE || raw["next_before"].as_u64()? != edge {
                return None;
            }
            Some(if matches!(query, Query::Sent { .. }) {
                Query::Sent { before: edge }
            } else {
                Query::Inbox { before: edge }
            })
        } else {
            None
        }
    };
    Some((Data::Messages(messages), next))
}

pub struct Bridge {
    pub published: bool,
    pub(super) profile: String,
    pub(super) guarded_setup: bool,
    pub(super) guarded_sessions: bool,
    pub(super) guarded_launch: bool,
    pub rows: Vec<Connection>,
}

pub struct Connection {
    pub peer: String,
    pub epoch: u64,
    pub legacy: bool,
    pub conflicted: bool,
    pub revision: u64,
    pub(super) control: Option<Control>,
    proof: Option<Zeroizing<String>>,
    profile: String,
}

impl Bridge {
    fn read(chat: &str, raw: &Value) -> Option<Self> {
        if raw["adapter"] != "grok-peer-bridge" || raw["bridge_only"] != true {
            return None;
        }
        let published = raw["published"].as_bool()?;
        let items = raw["items"].as_array()?;
        if !published && !items.is_empty() {
            return None;
        }
        let profile = if published {
            raw["profile_id"].as_str().filter(|v| hex(v, 32))?
        } else {
            ""
        };
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        let guarded = cfg!(unix) && published && raw["guarded_connect"] == true;
        let mut attached = 0;
        let mut uncertain = false;
        for item in items {
            let peer = id(&item["peer_id"])?;
            let session = id(&item["session_id"])?;
            let epoch = item["connection_epoch"]
                .as_u64()
                .filter(|e| *e <= i64::MAX as u64)?;
            let conflicted = match item["status"].as_str()? {
                "connected" if epoch > 0 && item["mcp_ready"] == true => false,
                "conflicted" if epoch == 0 && item["mcp_ready"] == false => true,
                _ => return None,
            };
            if !seen.insert(peer)
                || peer.strip_prefix("grok:") != Some(session)
                || item["binding_id"] != format!("session_{session}")
                || item["viewer_chat_id"] != chat
                || item["delivery_mode"] != "inbox"
                || item["automatic_wake_available"] != false
                || item["live_ingress"] != false
                || item["native_agent_origin"] != false
            {
                return None;
            }
            let legacy = match item["preferred_delivery_mode"].as_str()? {
                "agent_context_prompt" => true,
                "inbox" => false,
                _ => return None,
            };
            let proof = if raw["guarded_delivery"] == true && !conflicted && legacy {
                item["review_id"]
                    .as_str()
                    .filter(|s| hex(s, 64))
                    .map(|s| Zeroizing::new(s.to_owned()))
            } else {
                None
            };
            let control = (guarded && !conflicted)
                .then(|| Control::read(item))
                .flatten();
            attached += usize::from(item["controller_connected"] == true);
            uncertain |= !conflicted && item["controller_connected"].as_bool().is_none();
            rows.push(Connection {
                peer: peer.into(),
                epoch,
                legacy,
                conflicted,
                proof,
                control,
                profile: profile.into(),
                revision: item["revision"]
                    .as_u64()
                    .filter(|r| *r <= i64::MAX as u64)?,
            });
        }
        for row in &mut rows {
            if attached > 1
                || ((attached == 1 || uncertain)
                    && !row.control.as_ref().is_some_and(Control::attached))
            {
                row.control = None;
            }
        }
        Some(Self {
            published,
            profile: profile.to_owned(),
            guarded_setup: raw["guarded_setup"] == true,
            guarded_sessions: raw["guarded_sessions"] == true,
            guarded_launch: raw["guarded_launch"] == true,
            rows,
        })
    }
}

impl Connection {
    pub fn editable(&self) -> bool {
        self.proof.is_some()
    }

    pub(super) fn apply(&self, chat: &str, request: &str) -> Option<Value> {
        Some(
            json!({"type":"peers:grok:delivery","chat_id":chat,"request_id":request,
            "peer_id":self.peer,"expected_profile_id":self.profile,"expected_connection_epoch":self.epoch,
            "expected_revision":self.revision,"expected_review_id":self.proof.as_ref()?.as_str(),
            "expected_delivery_mode":"agent_context_prompt","delivery_mode":"inbox"}),
        )
    }

    pub(super) fn confirms(&self, chat: &str, result: &Value) -> bool {
        result["viewer_chat_id"] == chat
            && result["peer_id"] == self.peer
            && result["profile_id"] == self.profile
            && result["connection_epoch"] == self.epoch
            && result["revision"]
                .as_u64()
                .is_some_and(|r| r > self.revision && r <= i64::MAX as u64)
            && self
                .proof
                .as_ref()
                .is_some_and(|p| result["review_id"] == p.as_str())
            && result["preferred_delivery_mode"] == "inbox"
            && result["delivery_mode"] == "inbox"
            && result["automatic_wake_available"] == false
            && result["native_agent_origin"] == false
            && result["live_ingress"] == false
    }
}
