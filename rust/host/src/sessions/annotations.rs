use super::{display, history, state, trimmed, SessionHead, SessionStore, ANCESTRY};
use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashSet;

fn assistant(db: &Connection, owner: &SessionHead, run: &str) -> Result<Option<String>> {
    if owner.head_node_id.is_empty() {
        return Ok(None);
    }
    let head_matches: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_node WHERE node_id=?1 AND conversation_id=?2
            AND role='assistant' AND (?3='' OR json_extract(metadata_json,'$.run_id')=?3))",
        params![owner.head_node_id, owner.conversation_id, run],
        |row| row.get(0),
    )?;
    if head_matches {
        return Ok(Some(owner.head_node_id.clone()));
    }
    let select =
        "SELECT node_id FROM conversation_node WHERE conversation_id=?1 AND role='assistant'";
    let sql = if run.is_empty() {
        select.to_owned()
    } else {
        format!("{select} AND json_extract(metadata_json,'$.run_id')=?2")
    };
    let mut stmt = db.prepare(&sql)?;
    let mut rows = if run.is_empty() {
        stmt.query([&owner.conversation_id])?
    } else {
        stmt.query(params![owner.conversation_id, run])?
    };
    let Some(first) = rows.next()? else {
        return Ok(None);
    };
    let first: String = first.get(0)?;
    let mut candidates = HashSet::new();
    while let Some(row) = rows.next()? {
        candidates.insert(row.get::<_, String>(0)?);
    }
    if candidates.is_empty() {
        let reachable: bool = db.query_row(
            &format!("{ANCESTRY} SELECT EXISTS(SELECT 1 FROM ancestry WHERE node_id=?)"),
            params![owner.head_node_id, owner.conversation_id, first],
            |row| row.get(0),
        )?;
        return Ok(reachable.then_some(first));
    }
    candidates.insert(first);
    Ok(
        history::ordered(db, &owner.conversation_id, &owner.head_node_id)?
            .into_iter()
            .rev()
            .find(|id| candidates.contains(id)),
    )
}

fn set(overlay: &mut Value, key: &str, value: Option<Value>) {
    let clear = format!("clear_{key}");
    if let Some(map) = overlay.as_object_mut() {
        if let Some(value) = value {
            map.insert(key.to_string(), value);
            map.remove(&clear);
        } else {
            map.remove(key);
            map.insert(clear, true.into());
        }
    }
}

impl SessionStore {
    pub fn save_last_assistant_annotation(
        &self,
        sid: &str,
        run_id: &str,
        steps: Option<&Value>,
        receipt: Option<&Value>,
    ) -> Result<bool> {
        let steps = steps
            .filter(|v| !v.is_null())
            .map(|rows| display::steps(rows, "steps"));
        let receipt = receipt.filter(|v| v.is_object()).map(display::receipt);
        self.mutate(sid, |tx, head| {
            if steps.is_none() && receipt.is_none() {
                return Ok(true);
            }
            let Some(node) = assistant(tx, head, trimmed(run_id))? else {
                return Ok(false);
            };
            let mut annotations =
                state::field(tx, head, "message_annotations")?.unwrap_or_default();
            if !annotations.is_object() {
                annotations = json!({});
            }
            let mut overlay = annotations[&node].clone();
            if !overlay.is_object() {
                overlay = json!({});
            }
            if let Some(rows) = steps {
                set(
                    &mut overlay,
                    "steps",
                    (!rows.is_empty()).then_some(Value::Array(rows)),
                );
            }
            if let Some(value) = receipt {
                set(&mut overlay, "receipt", value);
            }
            let entries = annotations
                .as_object_mut()
                .context("invalid annotation state")?;
            entries.remove(&node);
            let remove: Vec<_> = entries
                .keys()
                .take(entries.len().saturating_sub(999))
                .cloned()
                .collect();
            for id in remove {
                entries.remove(&id);
            }
            entries.insert(node, overlay);
            state::set(tx, head, "message_annotations", &annotations)?;
            Ok(true)
        })
    }
}
