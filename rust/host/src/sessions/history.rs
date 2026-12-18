use super::projection::{excerpt, expression, terms, DISPLAY};
use super::{Snapshot, ANCESTRY};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

pub(super) struct Window {
    pub branch_id: String,
    pub messages: Vec<Value>,
    pub has_before: bool,
    pub has_after: bool,
}

#[derive(Default)]
struct Node {
    id: String,
    display: bool,
    incoming: usize,
    children: Vec<usize>,
}

pub(super) fn ordered(db: &rusqlite::Connection, cid: &str, head: &str) -> Result<Vec<String>> {
    order(db, cid, head, true)
}

pub(super) fn ancestry(db: &rusqlite::Connection, cid: &str, head: &str) -> Result<Vec<String>> {
    order(db, cid, head, false)
}

fn order(
    db: &rusqlite::Connection,
    cid: &str,
    head: &str,
    display_only: bool,
) -> Result<Vec<String>> {
    if head.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare(&format!(
            "{ANCESTRY} SELECT DISTINCT n.node_id,n.role,e.from_node_id,n.created_at
             FROM ancestry a CROSS JOIN conversation_node n ON n.node_id=a.node_id
             LEFT JOIN conversation_edge e ON e.to_node_id=n.node_id AND e.conversation_id=n.conversation_id
             WHERE n.conversation_id=? ORDER BY n.created_at,n.node_id"
        ))?;
    let mut rows = stmt.query([head, cid, cid])?;
    let mut nodes = Vec::<Node>::new();
    let mut indices = HashMap::new();
    let mut edges = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        if nodes.last().is_none_or(|last| last.id != id) {
            let role: String = row.get(1)?;
            indices.insert(id.clone(), nodes.len());
            nodes.push(Node {
                id,
                display: matches!(role.as_str(), "user" | "assistant"),
                ..Node::default()
            });
        }
        if let Some(parent) = row.get::<_, Option<String>>(2)? {
            edges.push((parent, nodes.len() - 1));
        }
    }
    ensure!(indices.contains_key(head), "missing conversation head");
    for (parent, child) in edges {
        let &index = indices
            .get(&parent)
            .context("missing conversation parent")?;
        nodes[index].children.push(child);
        nodes[child].incoming += 1;
    }
    let mut ready: BinaryHeap<_> = nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| node.incoming == 0)
        .map(|(i, _)| Reverse(i))
        .collect();
    let mut ordered = Vec::new();
    let mut visited = 0;
    while let Some(Reverse(i)) = ready.pop() {
        visited += 1;
        if !display_only || nodes[i].display {
            ordered.push(std::mem::take(&mut nodes[i].id));
        }
        for child in std::mem::take(&mut nodes[i].children) {
            nodes[child].incoming -= 1;
            if nodes[child].incoming == 0 {
                ready.push(Reverse(child));
            }
        }
    }
    ensure!(visited == nodes.len(), "cyclic conversation ancestry");
    Ok(ordered)
}

impl Snapshot<'_> {
    fn offset(&self, cid: &str, id: &str, query: &str) -> Result<i64> {
        if query.is_empty() {
            return Ok(0);
        }
        let tokens = terms(query);
        if self.fts && !tokens.is_empty() {
            let marker: String = self
                .db
                .query_row("SELECT hex(randomblob(16))", [], |row| row.get(0))?;
            let [begin, end, omitted] = ["B", "E", "O"].map(|tag| format!("[{marker}{tag}]"));
            let snippet = self.db.query_row(
                "SELECT snippet(conversation_node_fts,3,?,?,?,25) FROM conversation_node_fts
                 WHERE conversation_node_fts MATCH ? AND conversation_id=? AND node_id=?",
                params![begin, end, omitted, expression(&tokens), cid, id],
                |row| row.get::<_, String>(0),
            );
            if let Ok(text) = snippet {
                let text = text.strip_prefix(&omitted).unwrap_or(&text);
                let text = text.strip_suffix(&omitted).unwrap_or(text);
                if let Some((before, rest)) = text.split_once(&begin) {
                    let plain = format!("{before}{}", rest.replace(&begin, "").replace(&end, ""));
                    let pos: i64 = self.db.query_row(
                        "SELECT instr(content_text,?) FROM conversation_node WHERE conversation_id=? AND node_id=?",
                        [plain.as_str(), cid, id], |row| row.get(0),
                    )?;
                    if pos > 0 {
                        return Ok((pos - 161 + before.chars().count() as i64).max(0));
                    }
                }
            }
        }
        Ok(self.db.query_row(
            "SELECT max(0,instr(lower(content_text),lower(?))-161) FROM conversation_node
             WHERE conversation_id=? AND node_id=?",
            [query, cid, id],
            |row| row.get(0),
        )?)
    }

    pub(super) fn window(&self, sid: &str, node: &str, query: &str) -> Result<Option<Window>> {
        let owner = self
            .db
            .query_row(
                "SELECT b.branch_id,b.conversation_id,b.head_node_id FROM conversation_branch b
             JOIN conversation c ON c.conversation_id=b.conversation_id
             WHERE b.runtime_chat_id=? AND b.tombstoned_at IS NULL AND c.tombstoned_at IS NULL",
                [sid],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((branch_id, cid, head)) = owner else {
            return Ok(None);
        };
        let order = ordered(self.db, &cid, &head)?;
        let Some(index) = order.iter().position(|id| id == node) else {
            return Ok(None);
        };
        let start = index.saturating_sub(2);
        let end = (index + 3).min(order.len());
        let matched = self.offset(&cid, node, query)?;
        let mut stmt = self.db.prepare(&format!(
            "SELECT n.role,n.created_at,{DISPLAY},length(n.content_text) AS total,
                    substr(n.content_text,?+1,4096) AS text
             FROM conversation_node n WHERE n.conversation_id=? AND n.node_id=?"
        ))?;
        let mut messages = Vec::new();
        for id in &order[start..end] {
            let offset = if id == node { matched } else { 0 };
            let mut rows = stmt.query(params![offset, cid, id])?;
            let row = rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            let role: String = row.get(0)?;
            let mut message = json!({"node_id":id,"role":role,"ts":row.get::<_,f64>(1)?});
            if let Some((kind, public)) = self.display(row, &role)? {
                let selected = if id == node { query } else { "" };
                let words = if self.fts { terms(selected) } else { vec![] };
                let (text, offset) = excerpt(&public, selected, 4096, &words);
                message["display_kind"] = json!(kind);
                message["text"] = json!(text);
                message["text_offset"] = json!(offset);
                message["text_total_chars"] = json!(public.chars().count());
            } else {
                message["text"] = json!(row.get::<_, String>("text")?);
                message["text_offset"] = json!(offset);
                message["text_total_chars"] = json!(row.get::<_, i64>("total")?);
            }
            messages.push(message);
        }
        Ok(Some(Window {
            branch_id,
            messages,
            has_before: start > 0,
            has_after: end < order.len(),
        }))
    }
}
