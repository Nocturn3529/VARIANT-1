use super::{trimmed, Snapshot};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row};
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path, time::Duration};

const LEGACY_HINT: &str = "\n\nReply only when useful with peers.inspect_message(...).reply(...).";
const HINT: &str = concat!(
    "\n\nReply only when useful. Select ipython(category='operate') first; ",
    "then use the mounted peers object, not a Python import or session.context(). ",
    "Set message_id to the exact Message ID above; ",
    "message = peers.inspect_message(message_id=message_id); ",
    "message.reply(text=reply_text), where reply_text is your actual result. ",
    "The message handle preserves the original exchange. ",
    "Use toolbelt.search('peer reply') or peers.describe('inspect_message') ",
    "if the current mount or call shape is unclear."
);

fn identifier(raw: &Value) -> Result<&str> {
    let value = raw.as_str().context("missing peer identifier")?;
    ensure!(
        !value.is_empty()
            && trimmed(value) == value
            && value.chars().count() <= 512
            && !value.chars().any(char::is_control),
        "invalid peer identity"
    );
    Ok(value)
}

pub(super) fn origin(raw: &Value) -> Result<Value> {
    ensure!(raw["kind"] == "peer", "invalid peer origin");
    Ok(
        json!({"kind":"peer","peer_id":identifier(&raw["peer_id"])?,"message_id":identifier(&raw["message_id"])?}),
    )
}

fn open(path: &Path) -> Result<Option<Connection>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let parent = path.parent().context("missing peer directory")?;
    ensure!(
        parent.symlink_metadata()?.is_dir() && path.symlink_metadata()?.is_file(),
        "invalid peer database"
    );
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN;")?;
    let present = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='peer_message')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    Ok(present.then_some(db))
}

struct Incoming {
    sender: String,
    recipient: String,
    exchange: String,
    content: String,
    display_name: String,
}

fn incoming(row: &Row<'_>) -> rusqlite::Result<Incoming> {
    let raw: String = row.get("evidence_json")?;
    let evidence: Value = serde_json::from_str(&raw).unwrap_or_default();
    Ok(Incoming {
        sender: row.get("sender_peer_id")?,
        recipient: row.get("target_peer_id")?,
        exchange: row.get("exchange_id")?,
        content: row.get("content")?,
        display_name: evidence["sender_display_name"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    })
}

fn outgoing(row: &Row<'_>, owner: &str, run: &str) -> rusqlite::Result<Option<Value>> {
    let raw: String = row.get("evidence_json")?;
    let evidence: Value = serde_json::from_str(&raw).unwrap_or_default();
    let source = &evidence["sender_invocation"];
    if source["chat_id"] != owner || source["run_id"] != run {
        return Ok(None);
    }
    let mut invocation = json!({});
    for key in [
        "chat_id",
        "run_id",
        "outer_tool_call_id",
        "cell_execution_id",
        "nested_call_id",
    ] {
        if identifier(&source[key]).is_err() {
            return Ok(None);
        }
        invocation[key] = source[key].clone();
    }
    let kind = if row.as_ref().column_index("message_kind").is_ok() {
        row.get::<_, String>("message_kind")?
    } else {
        "request".into()
    };
    Ok(Some(json!({
        "sender_invocation":invocation,"message_kind":kind,
        "target_display_name":evidence["target_display_name"].as_str().unwrap_or_default(),
        "message_id":row.get::<_,String>("message_id")?,
        "sender_peer_id":row.get::<_,String>("sender_peer_id")?,
        "target_peer_id":row.get::<_,String>("target_peer_id")?,
        "content":row.get::<_,String>("content")?,
        "state":row.get::<_,String>("state")?
    })))
}

impl Snapshot<'_> {
    fn peer_db(&self) -> Result<Option<&Connection>> {
        self.peers
            .get_or_init(|| open(self.peer_path))
            .as_ref()
            .map(|optional| optional.as_ref())
            .map_err(|_| anyhow::anyhow!("peer history unavailable"))
    }

    fn incoming(&self, id: &str) -> Result<Option<Incoming>> {
        let Some(db) = self.peer_db()? else {
            return Ok(None);
        };
        let mut lookup = db.prepare_cached(
            "SELECT sender_peer_id,target_peer_id,exchange_id,content,evidence_json
            FROM peer_message WHERE message_id=?",
        )?;
        Ok(lookup.query_row([id], incoming).optional()?)
    }

    fn sender_name(&self, sender: &str) -> Option<String> {
        let name: String = if let Some(chat) = sender.strip_prefix("chat:") {
            self.db
                .query_row(
                    "SELECT c.title FROM conversation_branch b JOIN conversation c
                ON c.conversation_id=b.conversation_id WHERE b.runtime_chat_id=?
                AND b.tombstoned_at IS NULL AND c.tombstoned_at IS NULL",
                    [chat],
                    |row| row.get(0),
                )
                .ok()?
        } else {
            self.peer_db()
                .ok()??
                .query_row(
                    "SELECT display_name FROM peer_endpoint WHERE peer_id=?",
                    [sender],
                    |row| row.get(0),
                )
                .ok()?
        };
        (!name.is_empty()).then_some(name)
    }

    pub(super) fn received_display(&self, row: &Row<'_>) -> Option<Value> {
        let sender = row.get_ref("origin_peer").ok()?.as_str().ok()?;
        let id = row.get_ref("origin_message").ok()?.as_str().ok()?;
        let owner = row.get_ref("origin_owner").ok()?.as_str().ok()?;
        let msg = self.incoming(id).ok()??;
        let target = msg.recipient.strip_prefix("chat:")?;
        if owner.is_empty()
            || target.is_empty()
            || msg.sender != sender
            || (target != owner && msg.recipient != owner)
        {
            return None;
        }
        if target != owner
            && self
                .db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM conversation_branch WHERE runtime_chat_id=?)",
                    [target],
                    |r| r.get::<_, bool>(0),
                )
                .ok()?
        {
            return None;
        }
        if let Ok(content) = row.get_ref("origin_wire").ok()?.as_str() {
            verify_envelope(owner, sender, id, content, Some(&msg)).ok()?;
        }
        let name = if msg.display_name.is_empty() {
            self.sender_name(sender)
                .unwrap_or_else(|| sender.to_owned())
        } else {
            msg.display_name
        };
        Some(json!({"display_name":name,"content":msg.content}))
    }

    pub(super) fn verify_peer(&self, owner: &str, origin: &Value, content: &str) -> Result<()> {
        let sender = identifier(&origin["peer_id"])?;
        let message = identifier(&origin["message_id"])?;
        let saved = self.incoming(message)?;
        verify_envelope(owner, sender, message, content, saved.as_ref())
    }

    pub(super) fn attach_sent(&self, rows: &mut [Value], runs: HashMap<(String, String), usize>) {
        if runs.is_empty() {
            return;
        }
        let Ok(Some(db)) = self.peer_db() else { return };
        let Ok(mut query) = db.prepare_cached(
            "SELECT * FROM peer_message WHERE sender_peer_id=?
             AND json_extract(evidence_json,'$.sender_invocation.run_id')=?
             ORDER BY sequence LIMIT 201",
        ) else {
            return;
        };
        for ((owner, run), index) in runs {
            let Ok(result) = query.query_map([format!("chat:{owner}"), run.clone()], |row| {
                outgoing(row, &owner, &run)
            }) else {
                continue;
            };
            let mut sent: Vec<_> = result.filter_map(|row| row.ok().flatten()).collect();
            if !sent.is_empty() {
                let target = &mut rows[index];
                if sent.len() > 200 {
                    target["peer_sent_more"] = true.into();
                    sent.truncate(200);
                }
                target["peer_sent"] = sent.into();
            }
        }
    }
}

fn verify_envelope(
    owner: &str,
    sender: &str,
    message: &str,
    content: &str,
    saved: Option<&Incoming>,
) -> Result<()> {
    ensure!(!owner.is_empty(), "missing peer recipient");
    let recipient = format!("chat:{owner}");
    let (header, body) = content
        .split_once("\n\n")
        .context("unframed peer delivery")?;
    let mut lines = header.lines();
    ensure!(
        lines.next() == Some("[Peer message]")
            && lines
                .next()
                .is_some_and(|s| s.starts_with("Sender: ") && s.ends_with(&format!(" ({sender})")))
            && lines
                .next()
                .is_some_and(|s| s.starts_with("Recipient (your identity): ")
                    && s.ends_with(&format!(" ({recipient})")))
            && lines.next().and_then(|s| s.strip_prefix("Message ID: ")) == Some(message),
        "peer delivery identity mismatch"
    );
    let exchange = lines
        .next()
        .and_then(|s| s.strip_prefix("Exchange ID: "))
        .filter(|s| !s.trim().is_empty())
        .context("missing peer exchange")?;
    ensure!(lines.next().is_none(), "malformed peer envelope");
    let text = body
        .strip_suffix(HINT)
        .or_else(|| body.strip_suffix(LEGACY_HINT))
        .filter(|s| !s.is_empty())
        .context("unknown peer envelope")?;
    if let Some(saved) = saved {
        ensure!(
            saved.sender == sender
                && saved.recipient == recipient
                && saved.exchange == exchange
                && saved.content == text,
            "peer delivery disagrees with persisted message"
        );
    }
    Ok(())
}
