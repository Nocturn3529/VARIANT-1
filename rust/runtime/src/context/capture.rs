use super::*;

fn projection(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|part| {
                matches!(
                    part.get("type").and_then(Value::as_str),
                    Some("text" | "input_text" | "output_text")
                )
            })
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_)
            if matches!(
                value["type"].as_str(),
                Some("text" | "input_text" | "output_text")
            ) =>
        {
            value["text"].as_str().unwrap_or_default().to_owned()
        }
        Value::Object(_) => String::new(),
        other => other.to_string(),
    }
}

fn message(db: &Connection, view: &View, ordinal: usize, row: &Value) -> Result<()> {
    let node = id(row, "node_id")?;
    let content = row["content_json"]
        .as_str()
        .filter(|s| s.len() as u64 <= MAX_SOURCE)
        .context("invalid context message content")?;
    let descriptor = json!({
        "source_id":format!("message:{node}"),"kind":"message","source_chat_id":view.source,
        "role":id(row,"role")?,"node_id":node,"conversation_id":view.watermarks["canonical"]["conversation_id"],
        "run_id":row["run_id"],"turn_id":row["turn_id"],"timestamp":row["created_at"],
        "coverage":"captured canonical content, readable-text search only","sha256":digest(content)
    });
    store::insert(
        db,
        ordinal,
        &descriptor,
        &projection(&serde_json::from_str(content)?),
    )
}

impl Access<'_> {
    fn messages(&self, db: &Connection, view: &mut View) -> Result<()> {
        let mut after = 0usize;
        let mut reply = self.request("capture", view, after, "")?;
        view.source = id(&reply, "source_chat_id")?.to_owned();
        let cursor = reply
            .get("cursor")
            .context("missing context cursor")?
            .clone();
        view.watermarks["canonical"] = cursor.clone();
        let n = if cursor.is_null() {
            0
        } else {
            id(&cursor, "conversation_id")?;
            id(&cursor, "branch_id")?;
            ensure!(
                id(&cursor, "prefix_sha256")?.len() == 64
                    && cursor["prefix_sha256"]
                        .as_str()
                        .unwrap_or_default()
                        .bytes()
                        .all(|c| c.is_ascii_hexdigit()),
                "invalid context prefix digest"
            );
            cursor["node_count"]
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .context("invalid context prefix")?
        };
        loop {
            ensure!(reply["cursor"] == cursor, "context prefix changed");
            let rows = reply["items"]
                .as_array()
                .filter(|items| items.len() <= PAGE)
                .context("invalid context page")?;
            let next = after
                .checked_add(rows.len())
                .filter(|v| *v <= n)
                .context("context page out of bounds")?;
            let more = next < n;
            ensure!(
                reply["has_more"] == more
                    && reply["next_cursor"] == next
                    && (!more || after < next),
                "invalid context pagination"
            );
            for (index, row) in rows.iter().enumerate() {
                self.check()?;
                message(db, view, after + index, row)?;
            }
            if !more {
                if n > 0 {
                    ensure!(
                        rows.last()
                            .is_some_and(|last| last["node_id"] == cursor["head_node_id"]),
                        "wrong context head"
                    );
                }
                return Ok(());
            }
            after = next;
            reply = self.request("capture", view, after, "")?;
        }
    }

    pub(super) fn artifact(
        &self,
        source: &str,
        reference: &Value,
        expected: &Value,
    ) -> Result<String> {
        self.check()?;
        let reference = reference
            .as_str()
            .filter(|r| !r.is_empty())
            .ok_or(Unavailable)?;
        let bytes = self
            .service
            .artifacts
            .read_bytes_bounded(reference, source, MAX_SOURCE)
            .map_err(|err| {
                if err.downcast_ref::<std::io::Error>().is_some_and(|e| {
                    matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                    )
                }) {
                    anyhow::Error::new(Unavailable)
                } else {
                    err.context("context artifact integrity check failed")
                }
            })?;
        ensure!(
            expected.is_null() || expected == "" || expected == &digest(&bytes),
            "context artifact integrity check failed"
        );
        self.check()?;
        Ok(String::from_utf8(bytes)?)
    }

    fn cell(&self, db: &Connection, source: &str, ordinal: usize, mut cell: Value) -> Result<bool> {
        ensure!(
            cell["chat_id"] == source,
            "context ledger ownership changed"
        );
        cell["source_id"] = format!("cell:{}", id(&cell, "execution_id")?).into();
        cell["source_chat_id"] = source.into();
        cell["kind"] = "cell".into();
        cell["coverage"] = "Retained cell evidence. Expansion reports missing parts.".into();
        let mut missing = Vec::new();
        let mut fragments = Vec::new();
        match self.artifact(source, &cell["source_ref"], &cell["source_sha256"]) {
            Ok(code) => fragments.push(code),
            Err(_) => missing.push("source"),
        }
        let result = self
            .artifact(source, &cell["result_ref"], &cell["result_sha256"])
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .filter(Value::is_object);
        if let Some(result) = result {
            let output = result["text"]
                .as_str()
                .filter(|t| !t.is_empty())
                .or_else(|| result["error"].as_str())
                .unwrap_or_default();
            fragments.push(output.to_owned());
            cell["output_evidence"] = json!({});
            for key in ["ref", "sha256"] {
                if let Some(v) = result["output_evidence"].get(key).and_then(Value::as_str) {
                    cell["output_evidence"][key] = v.into();
                }
            }
        } else {
            missing.push("result");
        }
        self.check()?;
        let incomplete = !missing.is_empty();
        if incomplete {
            cell["search_incomplete"] = true.into();
            cell["missing_search_parts"] = json!(missing);
        }
        store::insert(db, ordinal, &cell, &fragments.join("\n"))?;
        Ok(incomplete)
    }

    fn cells(&self, db: &Connection, source: &str, upper: u64) -> Result<usize> {
        let mut after = 0;
        let mut ordinal = 0;
        let mut incomplete = 0;
        while after < upper {
            self.check()?;
            let mut page = self.service.manager.history_through(
                source,
                after,
                PAGE,
                None,
                false,
                Some(upper),
            )?;
            for item in page["items"]
                .as_array_mut()
                .filter(|items| !items.is_empty())
                .context("missing context cell page")?
            {
                after = item["sequence"]
                    .as_u64()
                    .filter(|s| *s > after && *s <= upper)
                    .context("invalid context cell order")?;
                incomplete += usize::from(self.cell(db, source, ordinal, item.take())?);
                ordinal += 1;
            }
        }
        Ok(incomplete)
    }

    pub(super) fn capture(&self, child: &str) -> Result<View> {
        self.check()?;
        let mut view = View {
            chat: self.chat().to_owned(),
            source: String::new(),
            child: child.to_owned(),
            id: new_execution_id("context")?,
            watermarks: json!({}),
        };
        let mut db = self.service.connection()?;
        store::prepare(&db)?;
        let staging = db.transaction()?;
        self.messages(&staging, &mut view)?;
        let upper = self.service.manager.history_head(&view.source)?;
        let incomplete = self.cells(&staging, &view.source, upper)?;
        let canonical = view.watermarks["canonical"].take();
        let mut gaps = Vec::new();
        if canonical.is_null() {
            gaps.push(
                "No canonical conversation owner. Only retained runtime evidence is available.",
            )
        }
        view.watermarks = json!({
            "canonical":canonical,"canonical_available":!canonical.is_null(),"ledger_through_sequence":upper,
            "cell_search_incomplete_count":incomplete,"atomic_across_owners":false,"source_chat_id":view.source,
            "source_gaps":gaps,"cell_search_coverage":"Per-source search_incomplete marks unavailable or invalid artifacts."
        });
        let metadata = snapshots::capture(&self.service.root, &view.source, &staging, self.cancel)?;
        for key in [
            "snapshot_heads",
            "snapshot_head_count",
            "snapshot_heads_complete",
            "native_commits",
        ] {
            view.watermarks[key] = metadata[key].clone();
        }
        staging.commit()?;
        self.request("authorize", &view, 0, "")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO context_view(view_id,chat_id,watermarks_json,created_at,source_chat_id,child_id) VALUES(?,?,?,?,?,?)",
            params![view.id,view.chat,serde_json::to_string(&view.watermarks)?,now()?,view.source,view.child])?;
        let identity = format!(
            "native:v1:{}",
            canonical["conversation_id"].as_str().unwrap_or_default()
        );
        store::publish(&tx, &view.id, &view.source, &identity)?;
        self.request("authorize", &view, 0, "")?;
        tx.commit()?;
        Ok(view)
    }
}
