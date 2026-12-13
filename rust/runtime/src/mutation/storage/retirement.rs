use super::{now, Storage};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};

impl Storage {
    pub(crate) fn initialize_retirement(db: &Connection) -> Result<()> {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS catalog_retired_chat(
                chat_id TEXT PRIMARY KEY,retired_at REAL NOT NULL
             ) WITHOUT ROWID;
             CREATE TRIGGER IF NOT EXISTS retired_catalog_mount BEFORE INSERT ON mounts
             WHEN EXISTS(SELECT 1 FROM catalog_retired_chat WHERE chat_id=NEW.chat_id)
             BEGIN SELECT RAISE(ABORT, 'catalog chat retired'); END;",
        )?;
        if db.table_exists(None, "mutation_authority")? {
            db.execute_batch(
                "CREATE TRIGGER IF NOT EXISTS retired_catalog_authority BEFORE INSERT ON mutation_authority
                 WHEN EXISTS(SELECT 1 FROM catalog_retired_chat WHERE chat_id=NEW.chat_id)
                 BEGIN SELECT RAISE(ABORT, 'catalog chat retired'); END;"
            )?;
        }
        Ok(())
    }

    pub(crate) fn require_active(db: &Connection, chat: &str) -> Result<()> {
        let retired: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM catalog_retired_chat WHERE chat_id=?)",
            [chat],
            |r| r.get(0),
        )?;
        ensure!(!retired, "catalog chat retired");
        Ok(())
    }

    pub(crate) fn retire_state(db: &Connection, chat: &str) -> Result<usize> {
        ensure!(
            !chat.is_empty() && chat.trim() == chat && !chat.chars().any(char::is_control),
            "invalid catalog retirement scope"
        );
        db.execute(
            "INSERT OR IGNORE INTO catalog_retired_chat(chat_id,retired_at) VALUES(?,?)",
            params![chat, now()],
        )?;
        let mut removed = Self::discard_overlays(db, chat)?;
        if db.table_exists(None, "mutation_authority")? {
            removed += db.execute("DELETE FROM mutation_authority WHERE chat_id=?", [chat])?;
        }
        removed += db.execute("DELETE FROM mounts WHERE chat_id=?", [chat])?;
        Ok(removed)
    }

    pub(crate) fn discard_overlays(db: &Connection, chat: &str) -> Result<usize> {
        let mut removed = 0;
        let mut kind =
            db.prepare("SELECT type FROM pragma_table_list WHERE schema='main' AND name=?")?;
        for name in [
            "mutation_invocation",
            "mutation_probation",
            "mutation_failure",
            "mutation_activation",
            "mutation_version",
            "mutation_receipt",
            "mutation_draft",
        ] {
            let Some(ty) = kind
                .query_row([name], |r| r.get::<_, String>(0))
                .optional()?
            else {
                continue;
            };
            ensure!(ty == "table", "invalid catalog retirement table");
            removed += db.execute(&format!("DELETE FROM main.{name} WHERE chat_id=?"), [chat])?;
        }
        Ok(removed)
    }
}
