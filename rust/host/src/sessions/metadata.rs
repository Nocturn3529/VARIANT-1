use super::{
    append::normalized, now, project::stored, store::DEFAULT_TITLE, trimmed, SessionStore,
};
use anyhow::{ensure, Result};
use rusqlite::{params, params_from_iter};
use serde_json::{json, Value};

impl SessionStore {
    fn update_metadata(
        &self,
        sid: &str,
        title: Option<&str>,
        pinned: Option<bool>,
        archived: Option<bool>,
    ) -> Result<()> {
        self.mutate(sid, |tx, owner| {
            if title.is_none() && pinned.is_none() && archived.is_none() {
                return Ok(());
            }
            let changed = tx.execute(
                "UPDATE conversation SET title=coalesce(?,title),pinned=coalesce(?,pinned),
                     archived=coalesce(?,archived),version=version+1,updated_at=?
                 WHERE conversation_id=? AND tombstoned_at IS NULL",
                params![title, pinned, archived, now()?, owner.conversation_id],
            )?;
            ensure!(changed == 1, "conversation unavailable");
            Ok(())
        })
    }

    pub fn rename(&self, sid: &str, title: &str) -> Result<()> {
        let label = normalized(title, 80);
        let name = if label.is_empty() {
            DEFAULT_TITLE
        } else {
            trimmed(&label)
        };
        ensure!(!name.contains('\0'), "invalid title");
        self.update_metadata(sid, Some(name), None, None)
    }

    pub fn set_flag(&self, sid: &str, pinned: Option<bool>, archived: Option<bool>) -> Result<()> {
        self.update_metadata(sid, None, pinned, archived)
    }

    fn metadata(&self, sid: Option<&str>) -> Result<Vec<Value>> {
        self.read(|snapshot| {
            let mut query = String::from(
                "SELECT b.runtime_chat_id,c.title,c.archived,
                        CASE WHEN json_valid(s.state_json) THEN s.state_json -> '$.project' END
                 FROM conversation_branch b JOIN conversation c ON c.conversation_id=b.conversation_id
                 LEFT JOIN conversation_session_state s
                    ON s.runtime_chat_id=b.runtime_chat_id AND s.branch_id=b.branch_id
                 WHERE b.runtime_chat_id<>'' AND c.tombstoned_at IS NULL AND b.tombstoned_at IS NULL",
            );
            if sid.is_some() {
                query.push_str(" AND b.runtime_chat_id=?");
            }
            let mut stmt = snapshot.db.prepare_cached(&query)?;
            let mut rows = stmt.query(params_from_iter(sid))?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                let encoded: Option<String> = row.get(3)?;
                let project: Value = serde_json::from_str(encoded.as_deref().unwrap_or("null"))?;
                items.push(json!({
                    "id": row.get::<_, String>(0)?,
                    "title": row.get::<_, String>(1)?,
                    "archived": row.get::<_, bool>(2)?,
                    "project": stored(&project),
                }));
            }
            Ok(items)
        })
    }

    pub fn get_session_metadata(&self, sid: &str) -> Result<Option<Value>> {
        Ok(self.metadata(Some(trimmed(sid)))?.pop())
    }

    pub fn list_session_metadata(&self) -> Result<Vec<Value>> {
        self.metadata(None)
    }
}
