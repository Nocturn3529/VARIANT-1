use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, Row, Statement};
use serde_json::{json, Value};
use std::cmp::Ordering;

fn added(row: &Row<'_>, old_nodes: &mut Option<Statement<'_>>) -> Result<()> {
    if let Some(nodes) = old_nodes {
        let target = row.get_ref("to_node_id")?.as_str()?;
        ensure!(!nodes.exists([target])?, "new parent for a saved message");
    }
    Ok(())
}

fn compare_keys(left: &Row<'_>, right: &Row<'_>, keys: &[&str]) -> Result<Ordering> {
    for &name in keys {
        let a = left.get_ref(name)?;
        let b = right.get_ref(name)?;
        let order = if name == "sequence" {
            a.as_i64()?.cmp(&b.as_i64()?)
        } else {
            a.as_str()?.cmp(b.as_str()?)
        };
        if order != Ordering::Equal {
            return Ok(order);
        }
    }
    Ok(Ordering::Equal)
}

pub(super) fn records(
    before: &Connection,
    after: &Connection,
    table: &str,
    keys: &[&str],
) -> Result<u64> {
    let order = keys.join(" COLLATE BINARY, ");
    let query = format!("SELECT * FROM {table} ORDER BY {order} COLLATE BINARY");
    let mut original = before.prepare(&query)?;
    let mut trial = after.prepare(&query)?;
    ensure!(
        original.column_names() == trial.column_names(),
        "changed layout"
    );
    let columns = original.column_count();
    let mut old_nodes = (table == "conversation_edge")
        .then(|| before.prepare("SELECT 1 FROM conversation_node WHERE node_id=?"))
        .transpose()?;
    let mut source = original.query([])?;
    let mut target = trial.query([])?;
    let mut count = 0;
    while let Some(row) = source.next()? {
        loop {
            let next = target.next()?.context("missing history record")?;
            let order = compare_keys(next, row, keys)?;
            if order == Ordering::Less {
                added(next, &mut old_nodes)?;
                continue;
            }
            ensure!(order == Ordering::Equal, "missing history record");
            for column in 0..columns {
                ensure!(
                    row.get_ref(column)? == next.get_ref(column)?,
                    "modified history record"
                );
            }
            count += 1;
            break;
        }
    }
    if old_nodes.is_some() {
        while let Some(next) = target.next()? {
            added(next, &mut old_nodes)?;
        }
    }
    Ok(count)
}

pub(super) fn additions(db: &Connection, table: &str, retained: u64) -> Result<u64> {
    let count: u64 = db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?;
    count.checked_sub(retained).context("missing trial rows")
}

pub(super) fn compare(before: &Connection, after: &Connection) -> Result<(Value, Value)> {
    let mut branches = before.prepare(
        "SELECT b.branch_id,b.conversation_id,b.runtime_chat_id,b.parent_branch_id,b.base_node_id,b.head_node_id
         FROM conversation_branch b JOIN conversation c USING(conversation_id)
         WHERE b.tombstoned_at IS NULL AND c.tombstoned_at IS NULL",
    )?;
    let mut target = after.prepare(
        "SELECT b.head_node_id FROM conversation_branch b JOIN conversation c USING(conversation_id)
         WHERE b.branch_id=? AND b.conversation_id=? AND b.runtime_chat_id=?
           AND b.parent_branch_id=? AND b.base_node_id=?
           AND b.tombstoned_at IS NULL AND c.tombstoned_at IS NULL",
    )?;
    let mut ancestor = after.prepare(
        "WITH RECURSIVE chain(node) AS (
            SELECT ?1 UNION
            SELECT e.from_node_id FROM chain CROSS JOIN conversation_edge e
            WHERE e.conversation_id=?2 AND e.to_node_id=chain.node AND e.from_node_id IS NOT NULL
         ) SELECT 1 FROM chain WHERE node=?3",
    )?;
    let mut rows = branches.query([])?;
    let (mut checked, mut extended) = (0_u64, 0_u64);
    while let Some(row) = rows.next()? {
        let owner = row.get_ref(1)?.as_str()?;
        let prior = row.get_ref(5)?.as_str()?;
        let current: String = target.query_row(
            params![
                row.get_ref(0)?.as_str()?,
                owner,
                row.get_ref(2)?.as_str()?,
                row.get_ref(3)?.as_str()?,
                row.get_ref(4)?.as_str()?
            ],
            |r| r.get(0),
        )?;
        if current != prior {
            ensure!(
                prior.is_empty() || ancestor.exists(params![current, owner, prior])?,
                "previous head is no longer reachable"
            );
            extended += 1;
        }
        checked += 1;
    }
    let live: u64 = after.query_row(
        "SELECT count(*) FROM conversation_branch b JOIN conversation c USING(conversation_id)
         WHERE b.tombstoned_at IS NULL AND c.tombstoned_at IS NULL",
        [],
        |row| row.get(0),
    )?;
    let mut retained = json!({"branches": checked, "extended_branches": extended});
    let mut extra = json!({"live_branches": live.checked_sub(checked).context("missing branch")?});
    for (name, table, key) in [
        ("nodes", "conversation_node", "node_id"),
        ("edges", "conversation_edge", "edge_id"),
        ("turns", "conversation_turn", "turn_id"),
    ] {
        let count = records(before, after, table, &[key])?;
        retained[name] = count.into();
        extra[name] = additions(after, table, count)?.into();
    }
    Ok((retained, extra))
}
