use super::projection::{excerpt, expression, fold, terms, DISPLAY};
use super::{project, store, trimmed, SessionReader, Snapshot, ANCESTRY};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, params_from_iter, Connection, Error, ErrorCode, OptionalExtension, Row};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const VISIBLE: &str = "c.tombstoned_at IS NULL AND c.archived=0";

struct Owner {
    branch: String,
    chat: String,
    conversation: String,
    head: String,
}

#[derive(Default)]
struct Paths {
    ancestors: HashMap<(String, String), HashSet<String>>,
}

impl Paths {
    fn resolve(
        &mut self,
        db: &Connection,
        row: &Row<'_>,
        cid: &str,
        node: &str,
        root: Option<&str>,
    ) -> Result<Option<(String, String)>> {
        let turn: Option<String> = row.get("branch_id")?;
        let default: String = row.get("default_branch_id")?;
        // Older snapshots support ordinary search without a session-state table.
        // Only the explicitly scoped request may depend on project bindings.
        let scope = if root.is_some() {
            "AND EXISTS (
                SELECT 1 FROM conversation_session_state s
                WHERE s.branch_id=b.branch_id AND s.runtime_chat_id=b.runtime_chat_id
                AND CASE WHEN json_valid(s.state_json) THEN s.state_json ->> '$.project.root' END = ?4)"
        } else {
            ""
        };
        let mut stmt = db.prepare_cached(&format!(
            "SELECT branch_id,runtime_chat_id,head_node_id FROM conversation_branch b
             WHERE conversation_id=?1 AND tombstoned_at IS NULL {scope}
             ORDER BY branch_id=coalesce(?2,'') DESC,branch_id=?3 DESC,branch_id"
        ))?;
        let mut rows = match root {
            Some(root) => stmt.query(params![cid, turn, default, root])?,
            None => stmt.query(params![cid, turn, default])?,
        };
        while let Some(branch) = rows.next()? {
            let head: String = branch.get(2)?;
            if node != head {
                let key = (cid.to_owned(), head);
                if !self.ancestors.contains_key(&key) {
                    if self.ancestors.len() >= 4 {
                        self.ancestors.clear();
                    }
                    let mut ancestry =
                        db.prepare_cached(&format!("{ANCESTRY} SELECT node_id FROM ancestry"))?;
                    let ids = ancestry
                        .query_map([key.1.as_str(), cid], |row| row.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    self.ancestors.insert(key.clone(), ids);
                }
                if !self.ancestors[&key].contains(node) {
                    continue;
                }
            }
            return Ok(Some((branch.get(0)?, branch.get(1)?)));
        }
        Ok(None)
    }
}

impl Snapshot<'_> {
    pub(super) fn search(
        &self,
        query: &str,
        cap: usize,
        pinned: Option<&str>,
    ) -> Result<Vec<Value>> {
        let owner = match pinned {
            None => None,
            Some(chat) => {
                let row = self.db.query_row(
                    "SELECT branch_id,runtime_chat_id,conversation_id,head_node_id FROM conversation_branch
                     WHERE runtime_chat_id=? AND runtime_chat_id<>'' AND branch_id<>'' AND tombstoned_at IS NULL",
                    [chat], |row| Ok(Owner {
                        branch: row.get(0)?,
                        chat: row.get(1)?,
                        conversation: row.get(2)?,
                        head: row.get(3)?,
                    }),
                ).optional()?;
                if row.is_none() {
                    return Ok(Vec::new());
                }
                row
            }
        };
        let matches = self.matching_messages(query, cap, owner.as_ref(), None)?;
        let pattern = literal_pattern(query);
        let mut stmt = self.db.prepare(&format!(
            "SELECT c.conversation_id,c.title,c.updated_at,b.branch_id,b.runtime_chat_id FROM conversation c
             JOIN conversation_branch b ON b.branch_id=coalesce(?,c.default_branch_id)
             AND b.conversation_id=c.conversation_id
             WHERE {VISIBLE} AND b.tombstoned_at IS NULL AND c.title LIKE ? ESCAPE '\\'
             ORDER BY c.updated_at DESC,c.conversation_id LIMIT ?"
        ))?;
        let mut titles = stmt.query(params![owner.as_ref().map(|o| &o.branch), pattern, cap])?;
        let mut items = Vec::new();
        while let Some(row) = titles.next()? {
            let cid: String = row.get(0)?;
            if !matches.iter().any(|(id, _)| *id == cid) {
                let title: String = row.get(1)?;
                items.push(
                    json!({"title":title, "snippet":title, "ts":row.get::<_,f64>(2)?,
                    "branch_id":row.get::<_,String>(3)?, "session_id":row.get::<_,String>(4)?,
                    "role":"", "score":0.0, "kind":"title"}),
                );
            }
        }
        items.extend(
            matches
                .into_iter()
                .map(|(_, item)| item)
                .take(cap - items.len()),
        );
        Ok(items)
    }

    fn matching_messages(
        &self,
        query: &str,
        cap: usize,
        owner: Option<&Owner>,
        root: Option<&str>,
    ) -> Result<Vec<(String, Value)>> {
        let pattern = literal_pattern(query);
        let words = terms(query);
        if self.fts && !words.is_empty() {
            match self.messages(query, &pattern, &words, cap, owner, root) {
                Err(err)
                    if matches!(err.downcast_ref::<Error>(),
                    Some(Error::SqliteFailure(e, _)) if e.code == ErrorCode::Unknown) => {}
                result => return result,
            }
        }
        self.messages(query, &pattern, &[], cap, owner, root)
    }

    fn messages(
        &self,
        query: &str,
        pattern: &str,
        words: &[&str],
        cap: usize,
        owner: Option<&Owner>,
        root: Option<&str>,
    ) -> Result<Vec<(String, Value)>> {
        let select = format!(
            "SELECT n.conversation_id,n.node_id,n.role,n.created_at,c.title,
            c.default_branch_id,t.branch_id,{DISPLAY},"
        );
        let joins = "JOIN conversation c ON c.conversation_id=n.conversation_id
                     LEFT JOIN conversation_turn t ON t.turn_id=n.turn_id";
        let mut filter = format!("{VISIBLE} AND n.role IN ('user','assistant')");
        let mut args = Vec::<&str>::new();
        let tokens = expression(words);
        args.push(if words.is_empty() { query } else { &tokens });
        let mut rank = "bm25(conversation_node_fts)";
        if let Some(owner) = owner {
            filter.push_str(&format!(
                " AND n.conversation_id=? AND n.node_id IN ({ANCESTRY} SELECT node_id FROM ancestry)"
            ));
            args.extend([
                owner.conversation.as_str(),
                &owner.head,
                &owner.conversation,
            ]);
            rank = "0.0";
        }
        if let Some(root) = root {
            // Restrict by the turn's branch before exposing any snippet. Paths::resolve
            // separately verifies that a live branch in this project can see the node.
            filter.push_str(" AND EXISTS (
                SELECT 1 FROM conversation_branch b JOIN conversation_session_state s
                ON s.branch_id=b.branch_id AND s.runtime_chat_id=b.runtime_chat_id
                WHERE b.conversation_id=c.conversation_id AND b.tombstoned_at IS NULL
                AND b.branch_id=coalesce(t.branch_id,c.default_branch_id)
                AND CASE WHEN json_valid(s.state_json) THEN s.state_json ->> '$.project.root' END = ?)");
            args.push(root);
            rank = "0.0";
        }
        let sql = if !words.is_empty() {
            if owner.is_some() || root.is_some() {
                filter.push_str(
                    " AND f.conversation_id=n.conversation_id AND f.role=n.role
                      AND f.content=n.content_text AND f.preview=n.preview",
                );
            }
            format!(
                "{select} substr(snippet(conversation_node_fts,3,'','','…',25),1,500) AS preview,
                {rank} AS rank FROM conversation_node_fts f
                JOIN conversation_node n ON n.node_id=f.node_id {joins}
                WHERE conversation_node_fts MATCH ? AND {filter}
                ORDER BY rank,n.created_at DESC,n.node_id"
            )
        } else {
            args.extend([pattern, pattern]);
            format!("{select} substr(n.content_text,max(1,instr(lower(n.content_text),lower(?))-80),320) AS preview,
                0 AS rank FROM conversation_node n {joins} WHERE {filter}
                AND (n.content_text LIKE ? ESCAPE '\\' OR n.preview LIKE ? ESCAPE '\\')
                ORDER BY n.created_at DESC,n.node_id")
        };
        let mut stmt = self.db.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(args))?;
        let literal = [query];
        let needles = if words.is_empty() {
            &literal[..]
        } else {
            words
        };
        let mut paths = Paths::default();
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let role: String = row.get("role")?;
            let snippet = if let Some((_, public)) = self.display(row, &role)? {
                let folded = fold(&public);
                if !needles.iter().all(|word| folded.contains(&fold(word))) {
                    continue;
                }
                excerpt(&public, query, 500, needles).0
            } else {
                row.get("preview")?
            };
            let cid: String = row.get("conversation_id")?;
            let node: String = row.get("node_id")?;
            let destination = match owner {
                Some(owner) => Some((owner.branch.clone(), owner.chat.clone())),
                None => paths.resolve(self.db, row, &cid, &node, root)?,
            };
            if let Some((branch, sid)) = destination {
                found.push((cid, json!({"session_id":sid,"branch_id":branch,"node_id":node,
                    "title":row.get::<_,String>("title")?, "ts":row.get::<_,f64>("created_at")?,
                    "role":role, "snippet":snippet, "score":-row.get::<_,f64>("rank")?, "kind":"message"})));
                if found.len() == cap {
                    break;
                }
            }
        }
        Ok(found)
    }
}

fn literal_pattern(query: &str) -> String {
    format!(
        "%{}%",
        query
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}

// Separate method and exact version so an older host cannot treat a scoped
// read as ordinary, unfiltered chat:search.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectSearch {
    #[serde(rename = "type")]
    kind: String,
    version: u8,
    request_id: String,
    session_id: String,
    expected_branch_id: String,
    project_revision: i64,
    query: String,
    limit: usize,
    #[serde(default)]
    offset: usize,
}

impl SessionReader {
    pub async fn project_search(&self, msg: &Value, viewed: &str) -> Result<Value> {
        let req: ProjectSearch = serde_json::from_value(msg.clone())?;
        let term = trimmed(&req.query);
        ensure!(
            req.kind == "chat:search:project"
                && req.version == 1
                && !viewed.is_empty()
                && req.session_id == viewed
                && !trimmed(&req.request_id).is_empty()
                && req.request_id.len() <= 512
                && !term.is_empty()
                && !term.contains('\0')
                && term.chars().count() <= 1000
                && (1..=30).contains(&req.limit)
                && req.offset < 500,
            "invalid project search"
        );
        let reader = self.clone();
        tokio::task::spawn_blocking(move || reader.read(|db| db.project_page(&req))).await?
    }
}

impl Snapshot<'_> {
    fn project_page(&self, req: &ProjectSearch) -> Result<Value> {
        let head = store::resolve(self.db, &req.session_id)?;
        let (binding, revision) = project::state(self.db, &head)?;
        ensure!(
            head.branch_id == req.expected_branch_id
                && revision == req.project_revision
                && !super::SessionStore::foreign_project_binding(&binding),
            "stale project"
        );
        let visible: bool = self.db.query_row(
            &format!("SELECT {VISIBLE} FROM conversation c WHERE c.conversation_id=?"),
            [&head.conversation_id],
            |row| row.get(0),
        )?;
        ensure!(visible, "archived chat");
        let project = project::stored(&binding);
        let root = project["root"].as_str().context("project required")?;
        let end = (req.offset + req.limit).min(500);
        let hits = self.matching_messages(trimmed(&req.query), end + 1, None, Some(root))?;
        let next = (end < 500 && hits.len() > end).then_some(end);
        let items = hits
            .into_iter()
            .take(end)
            .skip(req.offset)
            .map(|(_, item)| item)
            .collect::<Vec<_>>();
        Ok(json!({"type":"chat:search:project:results","version":1,
            "session_id":head.session_id,"branch_id":head.branch_id,
            "project_revision":revision, "request_id":req.request_id,"items":items,
            "next_offset":next}))
    }
}
