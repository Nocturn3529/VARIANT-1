use super::*;

impl Journal {
    pub(super) fn history(&self, scope: &Scope, args: &Value) -> Result<Value> {
        self.query(scope, args, None)
    }

    pub(super) fn query(
        &self,
        scope: &Scope,
        args: &Value,
        document: Option<(&str, u64)>,
    ) -> Result<Value> {
        let events = match field(args, "kind") {
            "events" => true,
            "operations" | "downloads" | "traces" => false,
            _ => bail!("Choose events, operations, downloads or traces for browser history."),
        };
        let limit = args
            .get("limit")
            .map_or(Some(100), Value::as_u64)
            .context("Invalid browser history limit.")?
            .clamp(1, 1000);
        let after = args
            .get("after_sequence")
            .map_or(Some(0), Value::as_u64)
            .filter(|n| *n <= i64::MAX as u64)
            .context("Invalid browser history cursor.")?;
        let filter = args
            .get("operation_id")
            .map_or(Some(""), Value::as_str)
            .filter(|id| {
                id.is_empty()
                    || id
                        .strip_prefix("browserop_")
                        .is_some_and(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
            })
            .context("Invalid browser operation ID.")?;
        let traces = args["kind"] == "traces";
        let files = traces || args["kind"] == "downloads";
        let condition = if events {
            "e.audience=?1 AND e.seq>?2 AND (?3='' OR o.id=?3) ORDER BY e.seq LIMIT ?4"
        } else {
            "o.audience=?1 AND (?3='' OR o.id=?3) ORDER BY o.seq DESC LIMIT ?4"
        };
        let db = self.db()?;
        Self::check(&db, &scope.chat)?;
        let mut stmt = db.prepare(&format!("{ROWS} WHERE {condition}"))?;
        let sql_limit = if files { -1 } else { limit as i64 };
        let mut rows = stmt.query(params![scope.audience, after, filter, sql_limit])?;
        let mut values = Vec::new();
        while let Some(row) = rows.next()? {
            let record = self.record(row)?;
            ensure!(
                record.chat == scope.chat && record.audience == scope.audience,
                INVALID
            );
            if files {
                let reference = if traces {
                    record.trace
                } else {
                    record.downloads
                };
                let Some(manifest) = reference else {
                    continue;
                };
                ensure!(
                    record.state == State::Committed
                        && record.modifying
                        && (!traces || record.action == "stop_trace"),
                    INVALID
                );
                if document.is_some_and(|(target, epoch)| {
                    record.target != target || record.attachment_epoch != Some(epoch)
                }) {
                    continue;
                }
                values.push(
                    json!({"manifest":manifest,"operation_id":record.id,"target_id":record.target}),
                );
                if values.len() == limit as usize {
                    break;
                }
                continue;
            }
            let sequence = if events {
                Some(row.get::<_, u64>(6)?)
            } else {
                None
            };
            values.push(record.project(&scope.session, &scope.chat_id, sequence));
        }
        Ok(Value::Array(values))
    }
}

impl Request<'_> {
    pub(in crate::native::browser) async fn attachment_for(
        &self,
        operation: &Operation,
    ) -> Result<Value> {
        let journal = self.browser.journal.get().cloned().context(INVALID)?;
        let scope = self.journal_scope()?;
        let (target, epoch) = (operation.target().to_owned(), operation.record.epoch);
        ensure!(epoch > 0 && operation.record.action == "read", INVALID);
        let refs = spawn_blocking(move || {
            journal.query(
                &scope,
                &json!({"kind":"downloads","limit":1}),
                Some((&target, epoch)),
            )
        })
        .await??;
        self.read_downloads(refs, 8).await
    }
}
