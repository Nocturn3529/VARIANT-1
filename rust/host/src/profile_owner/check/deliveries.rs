use super::{rehearsal, stores::require, Check, Directory};
use anyhow::{ensure, Result};
use rusqlite::Connection;
use serde_json::{json, Value};

fn has_table(db: &Connection, table: &str) -> Result<bool> {
    let exists = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=? COLLATE NOCASE)",
        [table], |r| r.get::<_, bool>(0)
    )?;
    if exists {
        require(db, &[table])?;
    }
    Ok(exists)
}

fn counts(
    db: &Connection,
    table: &str,
    pending: &[&str],
    unresolved: &[&str],
    finished: &[&str],
) -> Result<(u64, u64)> {
    let mut query = db.prepare(&format!(
        "SELECT status,count(*) FROM {table} GROUP BY status COLLATE BINARY"
    ))?;
    let mut rows = query.query([])?;
    let (mut first, mut second) = (0u64, 0u64);
    while let Some(row) = rows.next()? {
        let status = row.get_ref(0)?.as_str()?;
        let amount: u64 = row.get(1)?;
        if pending.contains(&status) {
            first += amount;
        } else if unresolved.contains(&status) {
            second += amount;
        } else {
            ensure!(finished.contains(&status), "unknown delivery state");
        }
    }
    Ok((first, second))
}

pub(super) fn work(db: &Connection, report: &mut Value) -> Result<()> {
    if has_table(db, "work_outbox")? {
        let (pending, failed) = counts(
            db,
            "work_outbox",
            &["pending", "leased"],
            &["dead"],
            &["delivered"],
        )?;
        if pending > 0 {
            report["pending_notifications"] = pending.into();
        }
        if failed > 0 {
            report["failed_notifications"] = failed.into();
        }
    }
    if has_table(db, "work_operation")? {
        let (active, unknown) = counts(
            db,
            "work_operation",
            &["planned", "running"],
            &["unknown_effect"],
            &["succeeded", "failed", "cancelled"],
        )?;
        if active > 0 {
            report["unfinished_operations"] = active.into();
        }
        if unknown > 0 {
            report["unconfirmed_operations"] = unknown.into();
        }
    }
    Ok(())
}

pub(super) fn check_replies(source: &Connection, copy: &Connection) -> Result<()> {
    let mut columns = String::from(
        "adapter,conversation_id,message_id,reply,status,attempts,last_error,created_at,updated_at",
    );
    for field in ["confirmed_chars", "available_at"] {
        if source.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('messaging_outbox') WHERE name=?)",
            [field],
            |r| r.get::<_, bool>(0),
        )? {
            columns.push(',');
            columns.push_str(field);
        }
    }
    rehearsal::unchanged(
        source,
        copy,
        &format!(
            "SELECT {columns} FROM messaging_outbox ORDER BY adapter,conversation_id,message_id"
        ),
    )
}

impl Check {
    pub(super) fn messaging_inventory(&mut self, dir: &Directory) -> Result<()> {
        self.step = "check_messaging_store";
        let Some(db) = self.open_inventory(dir, "messaging.sqlite3")? else {
            return Ok(());
        };
        require(&db, &["messaging_ingress", "messaging_outbox"])?;
        let (inbound, routing) = counts(
            &db,
            "messaging_ingress",
            &["admitted"],
            &["routing", "reconciling", "unknown"],
            &["routed", "rejected"],
        )?;
        let (replies, uncertain) = counts(
            &db,
            "messaging_outbox",
            &["pending"],
            &["unknown_effect"],
            &["delivered"],
        )?;
        let mut report = json!({"queued_inbound":inbound, "unconfirmed_inbound":routing,
            "pending_replies":replies,"unconfirmed_replies":uncertain});
        let awaiting = if has_table(&db, "messaging_native_delivery")? {
            counts(
                &db,
                "messaging_native_delivery",
                &[],
                &["awaiting_proof"],
                &["confirmed", "not_sent"],
            )?
            .1
        } else {
            0
        };
        if awaiting != 0 {
            report["unconfirmed_chunks"] = awaiting.into();
        }
        if inbound > 0 || replies > 0 {
            self.warnings.push("pending_messages");
        }
        if routing > 0 || uncertain > 0 || awaiting > 0 {
            self.warnings.push("uncertain_effects");
        }
        if self.verify_upgrade {
            self.step = rehearsal::failure("messaging");
            rehearsal::verify(&db, "messaging")?;
        }
        self.stores.insert("messaging".into(), report);
        Ok(())
    }
}
