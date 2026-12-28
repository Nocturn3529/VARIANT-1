use super::*;
use base64::{engine::general_purpose::URL_SAFE, Engine};

const MEMBERS:&str=" FROM context_view_span v JOIN context_stream s ON v.stream_id=s.stream_id
    JOIN context_member m ON m.stream_id=s.stream_id AND m.ordinal<v.count
    JOIN context_record r ON r.record_id=m.record_id AND r.source_chat_id=s.source_chat_id AND r.kind=s.kind
    JOIN context_text t ON t.text_key=r.text_key
    WHERE v.view_id=?1 AND s.source_chat_id=?2";

fn verified(raw: &str, version: &str, source: &str, key: &str, kind: &str) -> Result<Value> {
    ensure!(
        digest(raw) == version,
        "context descriptor integrity check failed"
    );
    let value: Value = serde_json::from_str(raw)?;
    ensure!(
        value["source_chat_id"] == source && value["source_id"] == key && value["kind"] == kind,
        "invalid context descriptor ownership"
    );
    Ok(value)
}

fn position(text: &str, folded_offset: usize) -> Result<usize> {
    let mut folded = 0;
    for (i, c) in text.chars().enumerate() {
        folded += std::iter::once(c).case_fold().count();
        if folded > folded_offset {
            return Ok(i);
        }
    }
    bail!("context search index inconsistent")
}

fn cap(args: &Value, name: &str, default: usize, maximum: usize) -> Result<usize> {
    let n = number(args, name, default)?;
    ensure!(n <= maximum, "context {name} exceeds limit");
    Ok(n.max(1))
}

// This connection belongs to one operation. A search with no matching rows
// can otherwise run to completion without reaching the per-row check.
fn interrupt_scan(db: &Connection, cancel: &Cancellation) {
    let signal = cancel.clone();
    db.progress_handler(256, Some(move || signal.is_cancelled()));
}

impl Access<'_> {
    pub(super) fn list(&self, child: &str, args: &Value) -> Result<Value> {
        let mut scope = View {
            chat: self.chat().to_owned(),
            source: String::new(),
            child: child.to_owned(),
            id: String::new(),
            watermarks: json!({}),
        };
        let owner = self.request("authorize", &scope, 0, "")?;
        scope.source = id(&owner, "source_chat_id")?.to_owned();
        let after = text(args, "after", 8192)?;
        let (stamp, key) = if after.is_empty() {
            (f64::MAX, String::new())
        } else {
            let token: Value = serde_json::from_slice(
                &URL_SAFE
                    .decode(after)
                    .context("invalid context view cursor")?,
            )?;
            ensure!(
                token.as_array().is_some_and(|a| a.len() == 4)
                    && token[0] == self.chat()
                    && token[1] == child,
                "invalid context cursor owner"
            );
            (
                token[2]
                    .as_f64()
                    .filter(|n| n.is_finite())
                    .context("invalid context cursor time")?,
                token[3]
                    .as_str()
                    .context("invalid context view key")?
                    .to_owned(),
            )
        };
        let limit = cap(args, "limit", 20, 100)?;
        let db = self.service.connection()?;
        let mut query=db.prepare("SELECT view_id,created_at FROM context_view WHERE chat_id=? AND child_id=?
          AND coalesce(nullif(source_chat_id,''),chat_id)=? AND (created_at,view_id)<(?,?) ORDER BY created_at DESC,view_id DESC LIMIT ?")?;
        let mut items=query.query_map(params![self.chat(),child,scope.source,stamp,key,limit+1],|row|{
            Ok(json!({"view_id":row.get::<_,String>(0)?,"created_at":row.get::<_,f64>(1)?,"source_chat_id":scope.source,"child_id":child}))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        let more = items.len() > limit;
        items.truncate(limit);
        let cursor = if more {
            let last = &items[limit - 1];
            Some(URL_SAFE.encode(serde_json::to_vec(&json!([
                self.chat(),
                child,
                last["created_at"],
                last["view_id"]
            ]))?))
        } else {
            None
        };
        self.request("authorize", &scope, 0, "")?;
        Ok(json!({"schema":SCHEMA,"items":items,"has_more":more,"next_cursor":cursor}))
    }

    pub(super) fn status(&self, view: &View) -> Result<Value> {
        let db = self.service.connection()?;
        let mut statement=db.prepare("SELECT s.kind,sum(v.count) FROM context_view_span v JOIN context_stream s ON s.stream_id=v.stream_id WHERE v.view_id=? AND s.source_chat_id=? GROUP BY s.kind")?;
        let mut counts = json!({});
        let mut rows = statement.query([&view.id, &view.source])?;
        while let Some(row) = rows.next()? {
            counts[row.get_ref(0)?.as_str()?] = row.get::<_, u64>(1)?.into();
        }
        self.request("authorize", view, 0, "")?;
        Ok(
            json!({"schema":SCHEMA,"view_id":view.id,"counts":counts,"watermarks":view.watermarks,
            "coverage":{"messages":"Captured canonical readable text","cells":"Retained source and result text. Output evidence expands separately.",
            "snapshots":"Searchable snapshot metadata. Expansion includes visible messages and calls.",
            "limits":"Discarded payloads cannot be reconstructed. Projections can repeat earlier evidence."},
            "ordering":"Stable canonical prefix, ledger sequence, then retained snapshot order",
            "guidance":"Use read and search for historical evidence. Refresh explicitly for later commits."}),
        )
    }

    fn descriptor(&self, db: &Connection, view: &View, key: &str) -> Result<(usize, Value)> {
        let mut statement=db.prepare(&format!("SELECT v.offset+m.ordinal,r.descriptor_json,r.version,r.kind {MEMBERS} AND r.source_id=?3 LIMIT 1"))?;
        let mut rows = statement.query([&view.id, &view.source, key])?;
        let row = rows
            .next()?
            .context("context source outside captured view")?;
        let value = verified(
            row.get_ref(1)?.as_str()?,
            row.get_ref(2)?.as_str()?,
            &view.source,
            key,
            row.get_ref(3)?.as_str()?,
        )?;
        Ok((row.get(0)?, value))
    }

    pub(super) fn page(&self, view: &View, args: &Value, search: bool) -> Result<Value> {
        ensure!(
            args.get("after").is_none() || args.get("cursor").is_none(),
            "use either after or cursor"
        );
        let mut after = number(
            args,
            if args.get("cursor").is_some() {
                "cursor"
            } else {
                "after"
            },
            0,
        )?;
        let limit = if search {
            cap(args, "limit", 20, 100)?
        } else {
            cap(args, "limit", 50, 200)?
        };
        let kind = text(args, "kind", 32)?;
        ensure!(
            matches!(kind, "" | "message" | "snapshot" | "cell"),
            "invalid context kind"
        );
        let db = self.service.connection()?;
        interrupt_scan(&db, self.cancel);
        let around = text(args, "around", 1024)?;
        if !around.is_empty() {
            ensure!(!search, "search cannot use an anchor");
            let before = number(args, "before", 2)?;
            ensure!(before <= 100, "context anchor range exceeded");
            after = self.descriptor(&db, view, around)?.0.saturating_sub(before);
        }
        let needle = if search {
            let query = text(args, "query", 1000)?.trim();
            ensure!(!query.is_empty(), "missing context query");
            query.case_fold().collect::<String>()
        } else {
            String::new()
        };
        let mut query=db.prepare(&format!(
            "SELECT v.offset+m.ordinal,r.descriptor_json,r.version,r.source_id,r.kind,
             CASE WHEN ?5='' THEN substr(t.search_text,1,600) ELSE t.search_text END,instr(t.search_folded,?5)
             {MEMBERS} AND v.offset+v.count>?3 AND m.ordinal>=?3-v.offset
             AND (?4='' OR s.kind=?4) AND (?5='' OR instr(t.search_folded,?5)>0)
             ORDER BY v.position,m.ordinal LIMIT ?6"))?;
        let mut rows = query.query(params![
            view.id,
            view.source,
            after,
            kind,
            needle,
            limit + 1
        ])?;
        let mut items = Vec::new();
        let mut next = None;
        let mut last = 0;
        loop {
            let row = rows.next();
            self.check()?;
            let Some(row) = row? else { break };
            if items.len() == limit {
                next = Some(last + 1);
                break;
            }
            let ordinal = row.get::<_, usize>(0)?;
            let mut item = verified(
                row.get_ref(1)?.as_str()?,
                row.get_ref(2)?.as_str()?,
                &view.source,
                row.get_ref(3)?.as_str()?,
                row.get_ref(4)?.as_str()?,
            )?;
            item["ordinal"] = ordinal.into();
            let value = row.get_ref(5)?.as_str()?;
            if search {
                let offset = position(
                    value,
                    row.get::<_, usize>(6)?
                        .checked_sub(1)
                        .context("missing match")?,
                )?;
                item["snippet"] = value
                    .chars()
                    .skip(offset.saturating_sub(150))
                    .take(600)
                    .collect::<String>()
                    .into();
                item["match_offset"] = offset.into();
                item["offset_unit"] = "Unicode characters".into();
                item["match_offset_scope"] = "indexed search projection".into();
            } else {
                item["preview"] = value.into();
            }
            last = ordinal;
            items.push(item);
        }
        let mut result = json!({"schema":SCHEMA,"view_id":view.id,"items":items,"has_more":next.is_some(),"next_cursor":next});
        if search {
            result["cell_search_incomplete_count"]=match view.watermarks["cell_search_incomplete_count"].as_u64(){
                Some(n)=>n.into(),
                None=>db.query_row(&format!("SELECT count(*) {MEMBERS} AND r.kind='cell' AND json_extract(r.descriptor_json,'$.search_incomplete')=1"),
                    [&view.id,&view.source],|row|row.get::<_,u64>(0))?.into(),
            };
            result["coverage"] =
                "Canonical text, retained cell source and result text, and snapshot metadata."
                    .into();
            result["search_backend"] = "literal-scan".into();
        }
        self.check()?;
        Ok(result)
    }

    pub(super) fn expand_text(&self, view: &View, record: &Value, part: &str) -> Result<String> {
        match record["kind"].as_str() {
            Some("message") => {
                let node = id(record, "node_id")?;
                ensure!(
                    record["conversation_id"] == view.watermarks["canonical"]["conversation_id"],
                    "context message ownership changed"
                );
                let reply = self.request("source", view, 0, node)?;
                ensure!(
                    reply.get("node_id").is_none_or(|v| v == node),
                    "context node changed"
                );
                let raw = reply["content_json"]
                    .as_str()
                    .filter(|s| s.len() as u64 <= MAX_SOURCE)
                    .context("context message missing")?;
                ensure!(
                    record["sha256"] == digest(raw),
                    "captured context source changed"
                );
                Ok(match serde_json::from_str::<Value>(raw)? {
                    Value::String(text) => text,
                    _ => raw.to_owned(),
                })
            }
            Some("cell") => {
                ensure!(
                    matches!(part, "source" | "result" | "text" | "output"),
                    "invalid cell expansion part"
                );
                if part == "source" {
                    return self.artifact(
                        &view.source,
                        &record["source_ref"],
                        &record["source_sha256"],
                    );
                }
                let raw = self.artifact(
                    &view.source,
                    &record["result_ref"],
                    &record["result_sha256"],
                )?;
                if part == "result" {
                    return Ok(raw);
                }
                let result: Value = serde_json::from_str(&raw)?;
                if part == "text" {
                    return Ok(result["text"]
                        .as_str()
                        .context("cell output text unavailable")?
                        .to_owned());
                }
                let evidence = &result["output_evidence"];
                ensure!(
                    record["output_evidence"]
                        .get("ref")
                        .is_none_or(|v| v == &evidence["ref"]),
                    "context output evidence changed"
                );
                self.artifact(&view.source, &evidence["ref"], &evidence["sha256"])
            }
            Some("snapshot") => snapshots::expand(&self.service.root, &view.source, record),
            _ => bail!("invalid context source kind"),
        }
    }

    fn expand(&self, view: &View, args: &Value) -> Result<Value> {
        let key = text(args, "source_id", 1024)?;
        ensure!(!key.is_empty(), "missing context source");
        let offset = number(args, "offset", 0)?;
        let default = if self.caller["surface"] == "websocket" {
            12000
        } else {
            8000
        };
        let limit = cap(args, "max_chars", default, 100000)?;
        let part = if args.get("part").is_none() {
            "result"
        } else {
            text(args, "part", 16)?
        };
        let (_, descriptor) = self.descriptor(&self.service.connection()?, view, key)?;
        let value = self.expand_text(view, &descriptor, part)?;
        let total = value.chars().count();
        let chunk = value.chars().skip(offset).take(limit).collect::<String>();
        let end = offset.saturating_add(limit);
        Ok(
            json!({"schema":SCHEMA,"view_id":view.id,"source":descriptor,"text":chunk,"offset":offset,
            "offset_unit":"Unicode characters","total_chars":total,"has_more":end<total,"next_offset":(end<total).then_some(end)}),
        )
    }

    pub(super) fn lookup(&self, view: &View, operation: &str, args: &Value) -> Result<Value> {
        let value = match operation {
            "status" => return self.status(view),
            "read" | "search" => self.page(view, args, operation == "search")?,
            "expand" => self.expand(view, args)?,
            _ => bail!("unsupported context operation"),
        };
        self.request("authorize", view, 0, "")?;
        Ok(value)
    }
}

#[test]
fn cancellation_interrupts_a_zero_hit_scan_without_affecting_other_connections() -> Result<()> {
    let db = Connection::open_in_memory()?;
    let other = Connection::open_in_memory()?;
    let cancel = Cancellation::default();
    interrupt_scan(&db, &cancel);
    let sql = "WITH RECURSIVE nums(n) AS
        (VALUES(1) UNION ALL SELECT n+1 FROM nums WHERE n<100000)
        SELECT n FROM nums WHERE instr(printf('%d', n),'absent')>0";
    let mut statement = db.prepare(sql)?;
    let mut rows = statement.query([])?;
    cancel.cancel();
    let started = std::time::Instant::now();
    let err = rows.next().unwrap_err();
    assert_eq!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::OperationInterrupted)
    );
    let interrupted = started.elapsed();
    let started = std::time::Instant::now();
    assert!(other.prepare(sql)?.query([])?.next()?.is_none());
    eprintln!(
        "100000-row empty search, cancelled {interrupted:?}, completed {:?}",
        started.elapsed()
    );
    Ok(())
}
