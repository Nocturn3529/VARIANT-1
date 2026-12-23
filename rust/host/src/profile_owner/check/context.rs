use super::{rehearsal::unchanged, stores::require, Check, Directory};
use anyhow::{ensure, Result};
use rusqlite::Connection;
use serde_json::{json, Value};

impl Check {
    pub(super) fn context_inventory(&mut self, data: &Directory) -> Result<()> {
        self.step = "check_context_store";
        let Some(db) = self.open_inventory(data, "session-context.sqlite3")? else {
            return Ok(());
        };
        require(&db, &["context_view", "context_text", "context_source"])?;
        let views: i64 = db.query_row("SELECT count(*) FROM context_view", [], |r| r.get(0))?;
        let legacy: i64 = db.query_row("SELECT count(*) FROM context_source", [], |r| r.get(0))?;
        if self.verify_upgrade {
            self.step = super::rehearsal::failure("context");
            super::rehearsal::verify(&db, "context")?;
        }
        self.stores.insert(
            "context".to_owned(),
            json!({"views": views, "legacy_sources": legacy}),
        );
        Ok(())
    }
}

pub(super) fn check_views(source: &Connection, copy: &Connection) -> Result<()> {
    let mut columns = "view_id,chat_id,watermarks_json,created_at".to_owned();
    for field in ["source_chat_id", "child_id"] {
        if source
            .prepare("SELECT 1 FROM pragma_table_info('context_view') WHERE name=?")?
            .exists([field])?
        {
            columns.push(',');
            columns.push_str(field);
        }
    }
    unchanged(
        source,
        copy,
        &format!("SELECT {columns} FROM context_view ORDER BY view_id"),
    )?;
    ensure!(
        !copy.prepare("SELECT 1 FROM context_source")?.exists([])?,
        "incomplete context migration"
    );
    if !source.prepare("SELECT 1 FROM context_source")?.exists([])? {
        for (table, order) in [
            ("context_record", "record_id"),
            ("context_member", "stream_id,ordinal"),
            ("context_stream", "stream_id"),
            ("context_view_span", "view_id,position"),
        ] {
            if source
                .prepare("SELECT 1 FROM sqlite_schema WHERE name=?")?
                .exists([table])?
            {
                unchanged(
                    source,
                    copy,
                    &format!("SELECT * FROM {table} ORDER BY {order}"),
                )?;
            }
        }
        return Ok(());
    }
    let mut legacy = source.prepare(
        "SELECT view_id,kind,source_id,text_key,descriptor_json,
        row_number() OVER (PARTITION BY view_id,kind ORDER BY ordinal) - 1 FROM context_source",
    )?;
    let mut rows = legacy.query([])?;
    let mut current = copy.prepare(
        "SELECT r.descriptor_json,coalesce(nullif(v.source_chat_id,''),v.chat_id)
        FROM context_view v JOIN context_view_span s ON s.view_id=v.view_id
        JOIN context_member m ON m.stream_id=s.stream_id AND m.ordinal<s.count
        JOIN context_record r ON r.record_id=m.record_id
        WHERE v.view_id=?1 AND r.kind=?2 AND r.source_id=?3 AND r.text_key=?4 AND m.ordinal=?5
          AND r.source_chat_id=coalesce(nullif(v.source_chat_id,''),v.chat_id)",
    )?;
    while let Some(row) = rows.next()? {
        let mut expected: Value = serde_json::from_str(row.get_ref(4)?.as_str()?)?;
        let (actual, owner): (String, String) = current.query_row(
            rusqlite::params![
                row.get_ref(0)?.as_str()?,
                row.get_ref(1)?.as_str()?,
                row.get_ref(2)?.as_str()?,
                row.get_ref(3)?.as_str()?,
                row.get::<_, i64>(5)?,
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        expected["source_chat_id"] = owner.into();
        ensure!(
            expected == serde_json::from_str::<Value>(&actual)?,
            "changed context record"
        );
    }
    Ok(())
}
