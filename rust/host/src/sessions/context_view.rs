use super::{
    attachments, context::Canonical, history, store::resolve, trimmed, SessionHead, SessionStore,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

const PAGE_BYTES: usize = 16 * 1024 * 1024;

fn key(value: &Value) -> Result<&str> {
    let key = value.as_str().context("missing context identity")?;
    ensure!(
        !key.is_empty()
            && key == trimmed(key)
            && key.chars().count() <= 512
            && !key.chars().any(char::is_control),
        "invalid context identity"
    );
    Ok(key)
}

fn extent(db: &Connection, owner: &SessionHead, ids: &[String], pin: &Value) -> Result<usize> {
    let count = pin["node_count"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n <= ids.len())
        .context("invalid context cursor length")?;
    let node = ids[..count].last().cloned().unwrap_or_default();
    ensure!(
        pin["head_node_id"] == node
            && pin["conversation_id"] == owner.conversation_id
            && pin["branch_id"] == owner.branch_id,
        "context cursor ownership changed"
    );
    let prefix = SessionHead {
        head_node_id: node,
        ..owner.clone()
    };
    // Revalidate an earlier head against its own ancestry, including fork edges.
    let canonical = if count == ids.len() {
        Canonical::read_ancestry(db, &prefix, &Value::Null, ids)?
    } else {
        Canonical::read(db, &prefix, &Value::Null)?
    };
    ensure!(canonical.cursor == *pin, "context prefix changed");
    Ok(count)
}

fn legacy_ids(
    db: &Connection,
    owner: &SessionHead,
    ids: &[String],
    req: &Value,
) -> Result<Vec<String>> {
    let pin = &req["head"];
    ensure!(
        matches!(req["action"].as_str(), Some("authorize" | "source"))
            && req["source_chat_id"] == owner.session_id
            && pin.as_object().is_some_and(|fields| fields.len() == 5)
            && pin["index_order"] == "stable causal prefix"
            && pin["conversation_id"] == owner.conversation_id
            && pin["branch_id"] == owner.branch_id
            && pin.get("prefix_sha256").is_none(),
        "invalid legacy context cursor"
    );
    let node = pin["head_node_id"]
        .as_str()
        .context("invalid captured head")?;
    ensure!(
        node.is_empty() || ids.iter().any(|id| id == node),
        "legacy context head is unreachable"
    );
    let captured = history::ancestry(db, &owner.conversation_id, node)?;
    ensure!(
        pin["node_count"].as_u64() == Some(captured.len() as u64)
            && captured.last().map(String::as_str).unwrap_or_default() == node,
        "legacy context coverage changed"
    );
    Ok(captured)
}

fn rows(db: &Connection, owner: &SessionHead, ids: &[String]) -> Result<Vec<Value>> {
    let mut query = db.prepare_cached(
        "SELECT n.node_id,n.role,n.content_json,n.turn_id,n.created_at,
         COALESCE(NULLIF(json_extract(n.metadata_json,'$.run_id'),''),t.run_id,'')
         FROM json_each(?1) wanted CROSS JOIN conversation_node n ON n.node_id=wanted.value
         LEFT JOIN conversation_turn t ON t.turn_id=n.turn_id AND t.conversation_id=n.conversation_id
         AND n.node_id IN (t.user_node_id,t.assistant_node_id)
         WHERE n.conversation_id=?2 ORDER BY wanted.key",
    )?;
    let mut selected = query.query(params![serde_json::to_string(ids)?, owner.conversation_id])?;
    let mut items = Vec::new();
    let mut size = 0;
    for id in ids {
        let row = selected.next()?.context("missing context record")?;
        let raw = row.get_ref(2)?.as_str()?;
        if size + raw.len() > PAGE_BYTES && !items.is_empty() {
            break;
        }
        ensure!(row.get_ref(0)?.as_str()? == id, "context identity changed");
        let stored: Value = serde_json::from_str(raw)?;
        let parts = stored.as_array().or_else(|| stored["content"].as_array());
        ensure!(
            !attachments::transient(&stored)
                && !parts.is_some_and(|items| items.iter().any(attachments::transient)),
            "transient media is not a context record"
        );
        size += raw.len();
        items.push(json!({"node_id":id,"role":row.get::<_,String>(1)?,"content_json":raw,
            "run_id":row.get::<_,String>(5)?,"turn_id":row.get::<_,String>(3)?,"created_at":row.get::<_,f64>(4)?}));
    }
    Ok(items)
}

impl SessionStore {
    pub fn capture_context(&self, sid: &str, req: &Value) -> Result<Value> {
        let action = req["action"].as_str().context("missing context action")?;
        let reader = key(&req["chat_id"])?;
        let child = match &req["child_id"] {
            Value::Null => "",
            Value::String(s) if s.is_empty() => "",
            id => key(id)?,
        };
        ensure!(
            matches!(action, "capture" | "source" | "authorize"),
            "unknown context action"
        );
        ensure!(
            ((reader == sid) == child.is_empty())
                && req.get("source_chat_id").is_none_or(|v| v == sid),
            "context owner mismatch"
        );
        let after = match req.get("after") {
            None => 0,
            Some(v) => v
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .context("invalid context offset")?,
        };
        let pin = &req["head"];
        ensure!(
            !pin.is_null() || (matches!(action, "capture" | "authorize") && after == 0),
            "context cursor required"
        );
        self.read(|snapshot| {
            let db = snapshot.db;
            let owner = resolve(db, sid)?;
            ensure!(
                owner.session_id == sid && !self.gateway_owned(db, &owner)?,
                "context session unavailable"
            );
            let mut ids = history::ancestry(db, &owner.conversation_id, &owner.head_node_id)?;
            // A legacy capture can select a shorter list. An authorization receipt
            // still describes the current complete branch, not that old prefix.
            let cursor = if pin.is_null() || action == "authorize" {
                Canonical::read_ancestry(db, &owner, &Value::Null, &ids)?.cursor
            } else {
                pin.clone()
            };
            let count = if pin.is_null() {
                ids.len()
            } else if pin.get("index_order").is_some() {
                ids = legacy_ids(db, &owner, &ids, req)?;
                ids.len()
            } else {
                extent(db, &owner, &ids, pin)?
            };
            let mut result =
                json!({"chat_id":reader,"source_chat_id":sid,"child_id":child,"cursor":cursor});
            match action {
                "authorize" => (),
                "source" => {
                    let id = key(&req["node_id"])?;
                    let selected = ids[..count]
                        .iter()
                        .find(|candidate| candidate.as_str() == id)
                        .context("context source outside captured prefix")?;
                    let mut item = rows(db, &owner, std::slice::from_ref(selected))?
                        .pop()
                        .context("context source unavailable")?;
                    result["node_id"] = id.into();
                    result["content_json"] = item["content_json"].take();
                }
                _ => {
                    ensure!(after <= count, "context offset outside captured prefix");
                    let limit = match req.get("limit") {
                        None => 100,
                        Some(v) => v
                            .as_u64()
                            .filter(|n| *n > 0)
                            .context("invalid context page limit")?
                            .min(100) as usize,
                    };
                    let items = rows(
                        db,
                        &owner,
                        &ids[after..count.min(after.saturating_add(limit))],
                    )?;
                    let next = after + items.len();
                    result["items"] = items.into();
                    result["has_more"] = (next < count).into();
                    result["next_cursor"] = next.into();
                }
            }
            Ok(result)
        })
    }
}

#[test]
#[ignore = "opt-in timing probe, use --ignored --nocapture"]
fn measure_context_prefix_and_writer_wait() -> Result<()> {
    use std::sync::mpsc::sync_channel;
    use std::time::Instant;

    let profile = tempfile::tempdir()?;
    let store = SessionStore::open(profile.path())?;
    let mut head = store.active()?;
    for i in 0..5 {
        let messages = (0..100)
            .map(
                |j| json!({"role":"user","text":"q".repeat(1024),"ticket_id":format!("q-{i}-{j}")}),
            )
            .collect::<Vec<_>>();
        head = store.append(&head, &messages)?;
        let mut samples = Vec::new();
        for _ in 0..5 {
            let (ready, start) = sync_channel(0);
            let writer = store.clone();
            let waiting = std::thread::spawn(move || -> Result<_> {
                start.recv()?;
                let timer = Instant::now();
                writer.read(|_| Ok(timer.elapsed()))
            });
            let (walk, hash) = store.read(|snapshot| {
                ready.send(())?;
                let timer = Instant::now();
                let ids =
                    history::ancestry(snapshot.db, &head.conversation_id, &head.head_node_id)?;
                let walk = timer.elapsed();
                let timer = Instant::now();
                let canonical = Canonical::read_ancestry(snapshot.db, &head, &Value::Null, &ids)?;
                assert_eq!(canonical.cursor["node_count"], (i + 1) * 100);
                Ok((walk, timer.elapsed()))
            })?;
            samples.push((walk, hash, waiting.join().unwrap()?));
        }
        eprintln!("{} records, ancestry / cursor hash and projection / shared writer lock wait {samples:?}", (i+1)*100);
    }
    Ok(())
}
