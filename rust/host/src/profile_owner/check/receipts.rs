use super::history;
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};

#[derive(Default)]
pub(super) struct Ledgers {
    pub(super) sessions: Option<Connection>,
    pub(super) tools: Option<Connection>,
}

fn present(db: &Connection, table: &str, keys: &[&str]) -> Result<bool> {
    let mut query = db.prepare(
        "SELECT type FROM pragma_table_list WHERE schema='main' AND name=? COLLATE NOCASE",
    )?;
    let mut rows = query.query([table])?;
    match rows.next()? {
        None => Ok(false),
        Some(row) => {
            ensure!(row.get_ref(0)?.as_str()? == "table", "not a receipt table");
            let mut primary =
                db.prepare("SELECT name FROM pragma_table_info(?1,'main') WHERE pk>0 ORDER BY pk")?;
            let names = primary
                .query_map([table], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            ensure!(names == keys, "receipt identity changed");
            Ok(true)
        }
    }
}

fn verify(
    before: Option<&Connection>,
    after: Option<&Connection>,
    tables: &[(&str, &str, &[&str])],
    report: &mut Value,
) -> Result<()> {
    let Some(source) = before else {
        return Ok(());
    };
    for &(name, table, columns) in tables {
        if !present(source, table, columns)? {
            continue;
        }
        let target = after.context("missing receipt store")?;
        ensure!(present(target, table, columns)?, "missing receipt table");
        report[name] = history::records(source, target, table, columns)?.into();
    }
    Ok(())
}

pub(super) fn compare(before: &Ledgers, after: &Ledgers) -> Result<Value> {
    let mut report = json!({});
    verify(
        before.sessions.as_ref(),
        after.sessions.as_ref(),
        &[
            ("run_settlements", "astb_run_settlement", &["sequence"]),
            ("budget_events", "astb_budget_event", &["event_id"]),
            (
                "budget_charges",
                "astb_budget_charge",
                &["chat_id", "run_id"],
            ),
        ],
        &mut report,
    )?;
    verify(
        before.tools.as_ref(),
        after.tools.as_ref(),
        &[
            ("tool_admissions", "kernel_tool_admission", &["id"]),
            ("tool_outcomes", "kernel_tool_outcome", &["id"]),
        ],
        &mut report,
    )?;
    Ok(report)
}
