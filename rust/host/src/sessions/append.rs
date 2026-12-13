use super::store::DEFAULT_TITLE;
use super::{id, now};
use super::{trimmed, SessionHead};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, Transaction};
use serde_json::{json, Value};
use std::collections::HashSet;

const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;

struct Message<'a> {
    role: &'a str,
    text: &'a str,
    metadata: Value,
}

pub(super) fn normalized(text: &str, limit: usize) -> String {
    let words = text
        .split(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
        .filter(|s| !s.is_empty());
    let mut result = String::new();
    let mut count = 0;
    for word in words {
        if !result.is_empty() {
            result.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            if count == limit {
                return result;
            }
            result.push(ch);
            count += 1;
        }
        if count == limit {
            break;
        }
    }
    result
}

fn title(text: &str) -> String {
    let mut value = normalized(text, 81);
    if value.chars().count() > 80 {
        value = value
            .chars()
            .take(79)
            .collect::<String>()
            .trim_end()
            .to_owned();
        value.push('…');
    }
    value
}

fn bounded(value: &Value, max: usize) -> String {
    trimmed(value.as_str().unwrap_or_default())
        .chars()
        .take(max)
        .collect()
}

fn user_metadata(raw: &Value) -> Result<Value> {
    let mut data = json!({});
    for (key, limit) in [("ticket_id", 96), ("transcript_id", 160)] {
        if let Some(value) = raw.get(key).filter(|v| !v.is_null()) {
            ensure!(
                value
                    .as_str()
                    .is_some_and(|s| trimmed(s).chars().count() <= limit),
                "invalid message identity"
            );
        }
        let text = bounded(&raw[key], limit);
        if !text.is_empty() {
            data[key] = text.into();
        }
    }
    if let Some(values) = raw["attachments"].as_array() {
        let mut files = Vec::new();
        let mut refs = Vec::new();
        for item in values.iter().take(24) {
            let kind = item["kind"].as_str().unwrap_or("text");
            if kind == "browser_tab" {
                let tab = bounded(&item["tab_id"], 200);
                if !tab.is_empty() && refs.len() < 8 {
                    refs.push(json!({"tab_id":tab,"title":bounded(&item["title"],300),
                        "url":bounded(&item["url"],2000)}));
                }
            } else {
                let name = bounded(&item["name"], 200);
                if !name.is_empty() {
                    let kind = match kind {
                        "image" | "path" | "folder" => kind,
                        _ => "text",
                    };
                    files.push(json!({"name":name,"kind":kind}));
                }
            }
        }
        if !files.is_empty() {
            data["attachments"] = Value::Array(files);
        }
        if !refs.is_empty() {
            data["references"] = Value::Array(refs);
        }
    }
    let origin = &raw["origin"];
    if !origin.is_null() {
        match origin["kind"].as_str() {
            Some("goal") => {
                let event = &origin["event"];
                ensure!(
                    event == "submission" || event == "continuation",
                    "invalid goal origin"
                );
                data["origin"] = json!({"kind":"goal","event":event});
                let goal = bounded(&origin["goal_id"], 160);
                if !goal.is_empty() {
                    data["origin"]["goal_id"] = goal.into();
                }
            }
            Some("peer") => {
                data["origin"] = super::peer::origin(origin)?;
                if let Some(display) = raw["peer_display"].as_object() {
                    data["peer_display"] = json!({
                        "content":display.get("content").and_then(Value::as_str).unwrap_or_default(),
                        "display_name":display.get("display_name").and_then(Value::as_str).unwrap_or_default(),
                    });
                }
            }
            _ => anyhow::bail!("invalid message origin"),
        }
    }
    Ok(data)
}

fn clean<'a>(sid: &str, raw: &'a Value, receipt: Option<&Value>) -> Result<Message<'a>> {
    let role = raw["role"].as_str().context("missing message role")?;
    let text = raw["text"].as_str().context("missing message text")?;
    ensure!(text.len() <= MAX_JSON_BYTES, "message too large");
    let (text, metadata) = match role {
        "user" => {
            let data = user_metadata(raw)?;
            let text = trimmed(text);
            ensure!(
                !text.is_empty() || data["attachments"].is_array() || data["references"].is_array(),
                "empty user message"
            );
            (text, data)
        }
        "assistant" => {
            let mut data = json!({});
            let run = bounded(&raw["run_id"], 512);
            if !run.is_empty() {
                data["run_id"] = run.into();
                data["run_chat_id"] = sid.into();
            }
            let raw_receipt = &raw["receipt"];
            ensure!(
                raw_receipt
                    .get("run_id")
                    .is_none_or(|id| *id == data["run_id"]),
                "assistant receipt identity mismatch"
            );
            if let Some(value) =
                super::display::turn_receipt(receipt.unwrap_or(raw_receipt), &data["run_id"])
            {
                data["receipt"] = value;
            }
            let mood = bounded(&raw["mood"], 160);
            if !mood.is_empty() {
                data["mood"] = mood.into();
            }
            for key in ["steps", "provider_summaries", "text_segments"] {
                let items = super::display::steps(&raw[key], key);
                if !items.is_empty() {
                    data[key] = Value::Array(items);
                }
            }
            (text, data)
        }
        _ => anyhow::bail!("unsupported message role"),
    };
    Ok(Message {
        role,
        text,
        metadata,
    })
}

struct Segment<'a> {
    db: &'a Transaction<'a>,
    owner: &'a SessionHead,
    head: String,
    fts: bool,
}

impl Segment<'_> {
    fn insert(&mut self, message: &Message<'_>, turn: &str, stamp: f64) -> Result<String> {
        let node = id("node")?;
        let cid = &self.owner.conversation_id;
        let previous = (!self.head.is_empty()).then_some(&self.head);
        let text = serde_json::to_string(message.text)?;
        let metadata = serde_json::to_string(&message.metadata)?;
        ensure!(
            text.len() <= MAX_JSON_BYTES && metadata.len() <= MAX_JSON_BYTES,
            "conversation inline JSON is too large"
        );
        let preview = normalized(message.text, 500);
        self.db.execute(
            "INSERT INTO conversation_node(node_id,conversation_id,role,content_json,content_text,
             preview,metadata_json,turn_id,created_at) VALUES(?,?,?,?,?,?,?,?,?)",
            params![
                node,
                cid,
                message.role,
                text,
                message.text,
                preview,
                metadata,
                turn,
                stamp
            ],
        )?;
        if self.fts {
            self.db.execute(
                "INSERT INTO conversation_node_fts(node_id,conversation_id,role,content,preview) VALUES(?,?,?,?,?)",
                params![node,cid,message.role,message.text,preview],
            )?;
        }
        self.db.execute(
            "INSERT INTO conversation_edge(edge_id,conversation_id,from_node_id,to_node_id,kind,created_at)
             VALUES(?,?,?,?,'continuation',?)", params![id("edge")?,cid,previous,node,stamp],
        )?;
        self.head.clone_from(&node);
        Ok(node)
    }

    fn turn(
        &mut self,
        user: Option<&Message<'_>>,
        assistant: Option<&Message<'_>>,
        stamp: f64,
    ) -> Result<()> {
        let turn = id("turn")?;
        let before = self.head.clone();
        let user_id = user
            .map(|msg| self.insert(msg, &turn, stamp))
            .transpose()?
            .unwrap_or_default();
        let assistant_id = assistant
            .map(|msg| self.insert(msg, &turn, stamp + 0.000001))
            .transpose()?
            .unwrap_or_default();
        let run = assistant
            .and_then(|msg| msg.metadata["run_id"].as_str())
            .unwrap_or_default();
        let cid = &self.owner.conversation_id;
        let bid = &self.owner.branch_id;
        self.db.execute(
            "INSERT INTO conversation_turn(turn_id,conversation_id,branch_id,user_node_id,
             assistant_node_id,run_id,status,created_at,updated_at) VALUES(?,?,?,?,?,?,'completed',?,?)",
            params![turn,cid,bid,user_id,assistant_id,run,stamp,stamp],
        )?;
        self.log(&before, &turn, "turn.appended", stamp)
    }

    fn log(&self, before: &str, turn: &str, operation: &str, stamp: f64) -> Result<()> {
        self.db.execute(
            "INSERT INTO conversation_reflog(reflog_id,conversation_id,branch_id,old_head_node_id,
             new_head_node_id,operation,actor,metadata_json,created_at)
             VALUES(?,?,?,?,?,?,'assistant',?,?)",
            params![
                id("reflog")?,
                self.owner.conversation_id,
                self.owner.branch_id,
                before,
                self.head,
                operation,
                json!({"turn_id":turn,"status":"completed"}).to_string(),
                stamp
            ],
        )?;
        Ok(())
    }
}

pub(super) fn recorded(db: &Connection, branch: &str, key: &str, token: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_turn t JOIN conversation_node n ON n.node_id=t.user_node_id
         WHERE t.branch_id=? AND json_extract(n.metadata_json,?)=?)",
        params![branch,format!("$.{key}"),token], |row| row.get(0),
    )?)
}

pub(super) fn segment(
    db: &Transaction<'_>,
    owner: &SessionHead,
    messages: &[Value],
    fts: bool,
) -> Result<()> {
    ensure!(!messages.is_empty(), "empty transcript");
    let items = messages
        .iter()
        .map(|m| clean(&owner.session_id, m, None))
        .collect::<Result<Vec<_>>>()?;
    let mut seen = HashSet::new();
    for item in &items {
        for key in ["ticket_id", "transcript_id"] {
            if let Some(token) = item.metadata[key].as_str() {
                ensure!(
                    seen.insert((key, token)) && !recorded(db, &owner.branch_id, key, token)?,
                    "{key} already recorded"
                );
            }
        }
    }
    let first = items
        .iter()
        .find(|msg| msg.role == "user" && !msg.text.is_empty())
        .map(|msg| match msg.metadata["origin"]["kind"].as_str() {
            Some("goal") if msg.metadata["origin"]["event"] == "continuation" => "Continuing goal",
            Some("peer") => "Peer message",
            _ => msg.text,
        });
    let mut segment = Segment {
        db,
        owner,
        head: owner.head_node_id.clone(),
        fts,
    };
    let mut stamp = now()?;
    let mut iter = items.into_iter().peekable();
    while let Some(current) = iter.next() {
        stamp += 0.00001;
        if current.role == "user" {
            let assistant = iter.next_if(|m| m.role == "assistant");
            segment.turn(Some(&current), assistant.as_ref(), stamp)?;
        } else {
            segment.turn(None, Some(&current), stamp)?;
        }
    }
    finish(&segment, first, stamp)
}

pub(super) fn complete(
    db: &Transaction<'_>,
    owner: &SessionHead,
    ticket: &str,
    reply: &Value,
    receipt: Option<&Value>,
    fts: bool,
) -> Result<()> {
    let token = trimmed(ticket);
    ensure!(
        !token.is_empty() && token.chars().count() <= 96,
        "invalid ticket"
    );
    let message = clean(&owner.session_id, reply, receipt)?;
    ensure!(message.role == "assistant", "expected an assistant reply");
    let turn: String = db.query_row(
        "SELECT t.turn_id FROM conversation_turn t JOIN conversation_node n ON n.node_id=t.user_node_id
         WHERE t.conversation_id=? AND t.branch_id=? AND t.user_node_id=? AND t.assistant_node_id=''
            AND n.role='user' AND n.conversation_id=t.conversation_id AND n.turn_id=t.turn_id
            AND json_extract(n.metadata_json,'$.ticket_id')=?",
        params![owner.conversation_id,owner.branch_id,owner.head_node_id,token], |row|row.get(0),
    ).context("no unanswered ticket at current head")?;
    let mut segment = Segment {
        db,
        owner,
        head: owner.head_node_id.clone(),
        fts,
    };
    let stamp = now()?;
    let assistant = segment.insert(&message, &turn, stamp)?;
    let run = message.metadata["run_id"].as_str().unwrap_or_default();
    let changed = db.execute(
        "UPDATE conversation_turn SET assistant_node_id=?,run_id=?,status='completed',version=version+1,updated_at=?
         WHERE turn_id=? AND user_node_id=? AND assistant_node_id=''",
        params![assistant,run,stamp,turn,owner.head_node_id],
    )?;
    ensure!(changed == 1, "ticket already completed");
    segment.log(&owner.head_node_id, &turn, "turn.completed", stamp)?;
    finish(&segment, None, stamp)
}

fn finish(segment: &Segment<'_>, first: Option<&str>, stamp: f64) -> Result<()> {
    let db = segment.db;
    let owner = segment.owner;
    let (mut label, version): (String, i64) = db.query_row(
        "SELECT title,version FROM conversation WHERE conversation_id=? AND tombstoned_at IS NULL",
        [&owner.conversation_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if let Some(text) = first.filter(|_| label == DEFAULT_TITLE) {
        label = title(text);
    }
    let changed = db.execute(
        "UPDATE conversation_branch SET head_node_id=?,version=version+1,updated_at=?
         WHERE branch_id=? AND conversation_id=? AND runtime_chat_id=? AND version=? AND head_node_id=?
         AND tombstoned_at IS NULL",
        params![segment.head,stamp,owner.branch_id,owner.conversation_id,owner.session_id,owner.version,owner.head_node_id],
    )?;
    ensure!(changed == 1, "session head changed");
    let changed = db.execute(
        "UPDATE conversation SET title=?,version=version+1,updated_at=?
         WHERE conversation_id=? AND version=? AND tombstoned_at IS NULL",
        params![label, stamp, owner.conversation_id, version],
    )?;
    ensure!(changed == 1, "conversation version changed");
    Ok(())
}
