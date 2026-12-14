use super::projection::{excerpt, expression, fold, terms, DISPLAY};
use super::{Snapshot, ANCESTRY};
use anyhow::Result;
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
    ) -> Result<Option<(String, String)>> {
        let turn: Option<String> = row.get("branch_id")?;
        let default: String = row.get("default_branch_id")?;
        let mut stmt = db.prepare_cached(
            "SELECT branch_id,runtime_chat_id,head_node_id FROM conversation_branch
             WHERE conversation_id=? AND tombstoned_at IS NULL
             ORDER BY branch_id=coalesce(?,'') DESC,branch_id=? DESC,branch_id",
        )?;
        let mut rows = stmt.query(params![cid, turn, default])?;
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
        let pattern = format!(
            "%{}%",
            query
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let words = terms(query);
        let matches = if self.fts && !words.is_empty() {
            match self.messages(query, &pattern, &words, cap, owner.as_ref()) {
                Err(err)
                    if matches!(err.downcast_ref::<Error>(),
                    Some(Error::SqliteFailure(e, _)) if e.code == ErrorCode::Unknown) =>
                {
                    self.messages(query, &pattern, &[], cap, owner.as_ref())?
                }
                result => result?,
            }
        } else {
            self.messages(query, &pattern, &[], cap, owner.as_ref())?
        };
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

    fn messages(
        &self,
        query: &str,
        pattern: &str,
        words: &[&str],
        cap: usize,
        owner: Option<&Owner>,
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
        let sql = if !words.is_empty() {
            if owner.is_some() {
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
                None => paths.resolve(self.db, row, &cid, &node)?,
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
