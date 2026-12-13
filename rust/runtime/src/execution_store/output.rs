use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};

const FRAME_LIMIT: usize = 1024 * 1024;

fn bounds(db: &Connection, kind: Kind, id: &str) -> Result<(i64, i64)> {
    let (live, end) = db
        .query_row(
            &format!(
                "SELECT live_start_cursor,output_cursor FROM {} WHERE {}=?",
                kind.table(),
                kind.key()
            ),
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .with_context(|| kind.missing(id))?;
    ensure!(live >= 0 && live <= end, "invalid execution output cursor");
    Ok((live, end))
}

fn artifact_scope(kind: Kind, id: &str) -> String {
    format!("execution:{}:{id}", kind.name())
}

impl ExecutionStore {
    pub fn append_output(
        &self,
        kind: &str,
        id: &str,
        stream: &str,
        payload: &[u8],
    ) -> Result<(i64, i64)> {
        let kind = Kind::parse(kind)?;
        if payload.is_empty() {
            return self.read(|db| {
                let (_, end) = bounds(db, kind, id)?;
                Ok((end, end))
            });
        }
        ensure!(
            payload.len() <= FRAME_LIMIT,
            "one output frame cannot exceed 1 MiB"
        );
        let name: String = if stream.is_empty() {
            "output".into()
        } else {
            stream.chars().take(32).collect()
        };
        self.write(|db| {
            let (live, start) = bounds(db, kind, id)?;
            let end = start
                .checked_add(payload.len() as i64)
                .context("execution cursor exhausted")?;
            let at = now()?;
            db.execute(
                "INSERT INTO execution_output_chunk(entity_kind,entity_id,start_cursor,end_cursor,
                 stream,payload,created_at) VALUES(?,?,?,?,?,?,?)",
                params![kind.name(), id, start, end, name, payload, at],
            )?;
            let retained = if end - live > self.live_spool_bytes {
                self.compact(db, kind, id, live, end)?
            } else {
                live
            };
            db.execute(
                &format!(
                    "UPDATE {} SET output_cursor=?,live_start_cursor=?,updated_at=? WHERE {}=?",
                    kind.table(),
                    kind.key()
                ),
                params![end, retained, at, id],
            )?;
            Ok((start, end))
        })
    }

    fn compact(
        &self,
        db: &Connection,
        kind: Kind,
        id: &str,
        mut live: i64,
        end: i64,
    ) -> Result<i64> {
        let target = (self.live_spool_bytes * 3 / 4).max(32);
        let scope = artifact_scope(kind, id);
        let mut select = db.prepare_cached(
            "SELECT end_cursor,stream,payload,created_at FROM execution_output_chunk
             WHERE entity_kind=? AND entity_id=? AND start_cursor=?",
        )?;
        let mut archive = db.prepare_cached(
            "INSERT INTO execution_output_segment(entity_kind,entity_id,start_cursor,end_cursor,stream,
             artifact_ref,artifact_bytes,created_at) VALUES(?,?,?,?,?,?,?,?)",
        )?;
        let mut remove = db.prepare_cached("DELETE FROM execution_output_chunk WHERE entity_kind=? AND entity_id=? AND start_cursor=?")?;
        while end - live > target {
            let (next, stream, raw, created): (i64, String, Vec<u8>, f64) = select
                .query_row(params![kind.name(), id, live], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })
                .context("missing execution output chunk during compaction")?;
            ensure!(
                next > live && next <= end && raw.len() as i64 == next - live,
                "invalid execution output chunk length"
            );
            let reference = self.artifacts.put_bytes(
                &raw,
                "application/octet-stream",
                "execution_output_segment",
                &scope,
            )?;
            ensure!(
                !reference.is_empty(),
                "missing execution output artifact reference"
            );
            archive.execute(params![
                kind.name(),
                id,
                live,
                next,
                stream,
                reference,
                next - live,
                created
            ])?;
            ensure!(
                remove.execute(params![kind.name(), id, live])? == 1,
                "execution output compaction lost a chunk"
            );
            live = next;
        }
        Ok(live)
    }

    pub fn read_output(
        &self,
        kind: &str,
        id: &str,
        after: i64,
        max_bytes: usize,
        max_frames: usize,
        prefer_refs: bool,
    ) -> Result<Value> {
        let kind = Kind::parse(kind)?;
        ensure!(after >= 0, "after_cursor cannot be negative");
        let limit = max_frames.clamp(1, 1000);
        let mut remaining = max_bytes.clamp(1, FRAME_LIMIT);
        self.read(|db| {
            let (live, end) = bounds(db, kind, id)?;
            ensure!(after <= end, "after_cursor {after} exceeds output cursor {end}");
            let scope = artifact_scope(kind, id);
            let mut cursor = after;
            let mut frames = Vec::new();
            for (stop, archived, sql) in [
                (
                    live,
                    true,
                    "SELECT start_cursor,end_cursor,stream,artifact_ref,artifact_bytes
                    FROM execution_output_segment WHERE entity_kind=? AND entity_id=? AND end_cursor>?
                    ORDER BY start_cursor LIMIT ?",
                ),
                (
                    end,
                    false,
                    "SELECT start_cursor,end_cursor,stream,payload,NULL
                    FROM execution_output_chunk WHERE entity_kind=? AND entity_id=? AND end_cursor>?
                    ORDER BY start_cursor LIMIT ?",
                ),
            ] {
                if cursor >= stop || frames.len() >= limit || remaining == 0 {
                    continue;
                }
                let mut stmt = db.prepare(sql)?;
                let mut rows = stmt.query(params![kind.name(), id, cursor, limit - frames.len()])?;
                while cursor < stop && frames.len() < limit && remaining > 0 {
                    let row = rows.next()?.context("execution output cursor is missing its frame")?;
                    let start: i64 = row.get(0)?;
                    let next: i64 = row.get(1)?;
                    ensure!(
                        start >= 0 && start <= cursor && cursor < next && next <= stop && next - start <= FRAME_LIMIT as i64,
                        "invalid execution frame cursor range"
                    );
                    let offset = (cursor - start) as usize;
                    let mut frame = json!({"start_cursor":cursor,"stream":row.get::<_,String>(2)?});
                    let reference = if archived {
                        let reference: String = row.get(3)?;
                        ensure!(!reference.is_empty() && row.get::<_, i64>(4)? == next - start, "invalid execution output artifact");
                        Some(reference)
                    } else {
                        None
                    };
                    if let Some(reference) = reference.as_ref().filter(|_| prefer_refs) {
                        frame["artifact_ref"] = reference.clone().into();
                        frame["artifact_offset"] = offset.into();
                        frame["bytes"] = (next - cursor).into();
                        cursor = next;
                    } else {
                        let bytes = match reference {
                            Some(reference) => self.artifacts.read_bytes_scoped(&reference, &scope)?,
                            None => row.get::<_, Vec<u8>>(3)?,
                        };
                        ensure!(bytes.len() as i64 == next - start, "execution output length mismatch");
                        let take = remaining.min(bytes.len() - offset);
                        let data = &bytes[offset..offset + take];
                        frame["bytes"] = take.into();
                        frame["text"] = String::from_utf8_lossy(data).into_owned().into();
                        frame["data_base64"] = STANDARD.encode(data).into();
                        cursor += take as i64;
                        remaining -= take;
                    }
                    frame["end_cursor"] = cursor.into();
                    frames.push(frame);
                }
            }
            Ok(json!({
                "schema":"variant1.execution-output-page.v1","entity":{"kind":kind.name(),"id":id},
                "after_cursor":after,"next_cursor":cursor,"end_cursor":end,"more":cursor<end,"frames":frames
            }))
        })
    }
}
