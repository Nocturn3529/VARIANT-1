use super::{compact, random_id, records, scope_key, SPEC_MEDIA};
use crate::execution_store::normalize_scope;
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

fn text<'a>(row: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    row[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\0') && s.chars().count() <= max)
        .with_context(|| format!("invalid artifact {key}"))
}

struct Operation<'a> {
    db: &'a Connection,
    append: &'a dyn Fn(&Value) -> Result<Value>,
    request: &'a Value,
    scope: Value,
    id: &'a str,
    now: f64,
}

impl Operation<'_> {
    fn current(&self) -> Result<Option<Value>> {
        Ok(records::objects(self.db, &self.scope, self.id, "", true, 1)?.pop())
    }

    fn required(&self) -> Result<Value> {
        self.current()?
            .context("unknown artifact in this work scope")
    }

    fn event(
        &self,
        name: &str,
        scope: &Value,
        version: i64,
        payload: Value,
        key: &str,
    ) -> Result<Value> {
        let event = json!({
            "aggregate_kind":"artifact", "aggregate_id":self.id, "aggregate_version":version,
            "expected_aggregate_version":version-1, "event_type":name, "scope":scope,
            "actor":{"kind":"agent","id":"agent"}, "correlation_id":self.request["correlation_id"],
            "idempotency_key":key, "payload":payload,
        });
        let saved = (self.append)(&event)?;
        ensure!(
            saved["sequence"].as_i64().is_some_and(|n| n > 0),
            "missing artifact event cursor"
        );
        Ok(saved["sequence"].clone())
    }

    fn revision(&self, revision: i64) -> Result<()> {
        let source = &self.request["source"];
        let reference = text(source, "ref", 512)?;
        let manifest = text(source, "manifest_ref", 512)?;
        ensure!(
            source["metadata"].is_object() && source["producer"].is_object(),
            "invalid artifact source"
        );
        self.db.execute(
            "INSERT INTO work_artifact_revision(artifact_id,revision,content_ref,media_type,metadata_json,created_at)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![self.id,revision,reference,SPEC_MEDIA,source["metadata"].to_string(),self.now])?;
        self.db.execute(
            "INSERT INTO work_artifact_revision_detail(artifact_id,revision,parent_revision,source_ref,manifest_ref,producer_json)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![self.id,revision,revision-1,reference,manifest,source["producer"].to_string()])?;
        Ok(())
    }

    fn bump(&self, version: i64, revision: i64) -> Result<i64> {
        let next = version
            .checked_add(1)
            .context("artifact version overflow")?;
        let changed = self.db.execute(
            "UPDATE work_artifact_object SET current_revision=?1,version=?2,updated_at=?3
             WHERE artifact_id=?4 AND version=?5 AND tombstoned_at IS NULL",
            params![revision, next, self.now, self.id, version],
        )?;
        ensure!(changed == 1, "artifact version changed");
        Ok(next)
    }

    fn create(&self, args: &Value, key: &str) -> Result<Value> {
        let title = text(args, "title", 1000)?;
        let kind = if args.get("kind").is_some() {
            text(args, "kind", 120)?
        } else {
            "document"
        };
        let current = if let Some(record) = self.current()? {
            let initial = records::revision(self.db, self.id, 1)?;
            ensure!(
                !key.is_empty()
                    && record["tombstoned_at"].is_null()
                    && record["kind"] == kind
                    && record["title"] == title
                    && record["scope"] == compact(&self.scope)
                    && initial["content_ref"] == self.request["source"]["ref"],
                "artifact identity conflict"
            );
            record
        } else {
            self.db.execute(
                "INSERT INTO work_artifact_object(artifact_id,kind,name,scope_json,current_revision,version,created_at,updated_at)
                 VALUES (?1,?2,?3,?4,1,1,?5,?5)",
                params![self.id,kind,title,self.scope.to_string(),self.now])?;
            self.revision(1)?;
            self.event(
                "artifact.created",
                &self.scope,
                1,
                json!({"kind":kind,"title":title,"revision":1}),
                key,
            )?;
            self.required()?
        };
        if args["alias"].as_str().is_some_and(|s| !s.trim().is_empty()) {
            let alias_key = if key.is_empty() {
                String::new()
            } else {
                format!("{key}:alias")
            };
            self.alias(&current, args, 1, Some(&alias_key))?;
            return self.required();
        }
        Ok(current)
    }

    fn alias(
        &self,
        artifact: &Value,
        args: &Value,
        revision: i64,
        creation: Option<&str>,
    ) -> Result<Value> {
        records::revision(self.db, self.id, revision)?;
        let alias = text(args, "alias", 240)?;
        let scope = &artifact["scope"];
        let scope_key = scope_key(scope)?;
        let prior = self.db.query_row("SELECT artifact_id,version FROM work_artifact_alias WHERE scope_key=?1 AND alias=?2",
            params![scope_key,alias], |row| Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?))).optional()?;
        if creation.is_some() && prior.as_ref().is_some_and(|(owner, _)| owner == self.id) {
            return Ok(Value::Null);
        }
        let expected = args["expected_alias_version"].as_i64().unwrap_or(0);
        ensure!(
            expected >= 0 && prior.as_ref().map_or(0, |(_, v)| *v) == expected,
            "alias version changed"
        );
        let next = expected.checked_add(1).context("alias version overflow")?;
        self.db.execute(
            "INSERT INTO work_artifact_alias(scope_key,alias,artifact_id,artifact_revision,version,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6)
             ON CONFLICT(scope_key,alias) DO UPDATE SET artifact_id=excluded.artifact_id,
             artifact_revision=excluded.artifact_revision,version=excluded.version,updated_at=excluded.updated_at",
            params![scope_key,alias,self.id,revision,next,self.now])?;
        let version = self.bump(
            artifact["version"]
                .as_i64()
                .context("missing artifact version")?,
            artifact["current_revision"]
                .as_i64()
                .context("missing artifact revision")?,
        )?;
        let cursor = self.event(
            "artifact.alias_set",
            scope,
            version,
            json!({"scope_key":scope_key,"alias":alias,"revision":revision}),
            creation.unwrap_or(""),
        )?;
        Ok(
            json!({"schema":"variant1.artifact-alias.v1","scope_key":scope_key,"alias":alias,
            "artifact_id":self.id,"revision":revision,"version":next,"updated_at":self.now,"event_cursor":cursor}),
        )
    }

    fn link(
        &self,
        artifact: &Value,
        args: &Value,
        revision: i64,
        version: i64,
        current: i64,
    ) -> Result<Value> {
        let kind = text(args, "owner_kind", 120)?;
        let owner = text(args, "owner_id", 512)?;
        let role = text(args, "role", 120)?;
        records::revision(self.db, self.id, revision)?;
        let id = random_id("artifact_link")?;
        let next = self.bump(version, current)?;
        self.db.execute(
            "INSERT INTO work_artifact_link(link_id,artifact_id,artifact_revision,owner_kind,owner_id,role,created_at)
             VALUES (?,?,?,?,?,?,?)", params![id,self.id,revision,kind,owner,role,self.now]
        )?;
        let mut link = json!({"link_id":id,"revision":revision,"owner_kind":kind,"owner_id":owner,"role":role});
        let cursor = self.event(
            "artifact.linked",
            &artifact["scope"],
            next,
            link.clone(),
            "",
        )?;
        link["artifact_id"] = self.id.into();
        link["created_at"] = self.now.into();
        link["event_cursor"] = cursor;
        Ok(link)
    }

    fn tombstone(&self, mut artifact: Value, version: i64, current: i64) -> Result<Value> {
        if !artifact["tombstoned_at"].is_null() {
            artifact["event_cursor"] = 0.into();
            return Ok(artifact);
        }
        let next = version
            .checked_add(1)
            .context("artifact version overflow")?;
        let changed = self.db.execute(
            "UPDATE work_artifact_object SET version=?1,updated_at=?2,tombstoned_at=?2
             WHERE artifact_id=?3 AND version=?4 AND tombstoned_at IS NULL",
            params![next, self.now, self.id, version],
        )?;
        ensure!(changed == 1, "artifact version changed");
        let cursor = self.event(
            "artifact.tombstoned",
            &artifact["scope"],
            next,
            json!({"revision":current}),
            "",
        )?;
        let mut record = self.required()?;
        record["event_cursor"] = cursor;
        Ok(record)
    }

    fn execute(&self, action: &str, args: &Value) -> Result<Value> {
        let key = args["idempotency_key"].as_str().unwrap_or_default();
        if action == "create" {
            return self.create(args, key);
        }
        let artifact = self.required()?;
        if matches!(action, "get" | "refresh") {
            return Ok(artifact);
        }
        let current = artifact["current_revision"]
            .as_i64()
            .context("missing current revision")?;
        let selected = match &args["revision"] {
            Value::Null => current,
            revision => revision
                .as_i64()
                .filter(|v| *v > 0)
                .context("invalid artifact revision")?,
        };
        if action == "source" {
            return Ok(
                json!({"scope":artifact["scope"],"revision":records::revision(self.db, self.id, selected)?}),
            );
        }
        let version = artifact["version"]
            .as_i64()
            .context("missing artifact version")?;
        ensure!(
            self.request["expected_version"].as_i64() == Some(version),
            "stale artifacts.artifact handle, call refresh()"
        );
        if action == "tombstone" {
            return self.tombstone(artifact, version, current);
        }
        if !matches!(action, "inspect" | "history") {
            ensure!(
                artifact["tombstoned_at"].is_null(),
                "artifact is tombstoned"
            );
        }
        match action {
            "inspect" => records::snapshot(self.db, &artifact, self.id, selected),
            "history" => Ok(Value::Array(records::revisions(
                self.db,
                self.id,
                None,
                args["limit"].as_i64().unwrap_or(50).clamp(1, 200),
            )?)),
            "revise" => {
                let next = current
                    .checked_add(1)
                    .context("artifact revision overflow")?;
                let version = self.bump(version, next)?;
                self.revision(next)?;
                self.event(
                    "artifact.revised",
                    &artifact["scope"],
                    version,
                    json!({"revision":next,"parent_revision":current}),
                    key,
                )?;
                self.required()
            }
            "set_alias" => self.alias(&artifact, args, selected, None),
            "link" => self.link(&artifact, args, selected, version, current),
            "live" => Ok(artifact),
            _ => bail!("unsupported artifact action"),
        }
    }
}

pub fn apply(
    db: &Connection,
    request: &Value,
    append: &dyn Fn(&Value) -> Result<Value>,
) -> Result<Value> {
    ensure!(!db.is_autocommit(), "artifact work requires a transaction");
    ensure!(
        request["schema"] == "variant1.artifact-work.v1",
        "invalid artifact work request"
    );
    let scope = normalize_scope(&request["scope"])?;
    text(&scope, "chat_id", 512)?;
    let action = text(request, "action", 32)?;
    let args = &request["args"];
    ensure!(args.is_object(), "invalid artifact arguments");
    db.execute_batch(include_str!("schema.sql"))?;
    let has_render:bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('work_artifact_validation') WHERE name='render_id')",
        [],|row|row.get(0))?;
    if !has_render {
        db.execute(
            "ALTER TABLE work_artifact_validation ADD COLUMN render_id TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    if action == "resolve_alias" {
        let alias = text(args, "alias", 240)?;
        let (id, revision): (String, i64) = db
            .query_row(
                "SELECT a.artifact_id,a.artifact_revision FROM work_artifact_alias a
             JOIN work_artifact_object o USING(artifact_id)
             WHERE a.scope_key=?1 AND a.alias=?2 AND o.tombstoned_at IS NULL",
                params![scope_key(&scope)?, alias],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .context("unknown artifact alias")?;
        let record = records::objects(db, &scope, &id, "", false, 1)?
            .pop()
            .filter(|v| v["scope"] == compact(&scope))
            .context("unknown artifact alias")?;
        return records::snapshot(db, &record, &id, revision);
    }
    if action == "list" {
        let rows = records::objects(
            db,
            &scope,
            "",
            args["kind"].as_str().unwrap_or_default(),
            args["include_tombstoned"] == true,
            args["limit"].as_i64().unwrap_or(50).clamp(1, 200),
        )?;
        return Ok(Value::Array(rows));
    }
    Operation {
        db,
        append,
        request,
        scope,
        id: text(request, "artifact_id", 512)?,
        now: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64(),
    }
    .execute(action, args)
}

pub(in crate::artifact_tools) fn store_publication(
    db: &Connection,
    job: &Value,
    staged: &[Value],
    source: &str,
    promote: bool,
    append: &dyn Fn(&Value) -> Result<Value>,
) -> Result<Value> {
    let manifest = &job["input_manifest"];
    let id = text(manifest, "artifact_id", 512)?;
    let revision = manifest["revision"]
        .as_i64()
        .filter(|v| *v > 0)
        .context("missing publication revision")?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
    let request = json!({"correlation_id":job["job_id"]});
    let mut op = Operation {
        db,
        append,
        request: &request,
        scope: normalize_scope(&job["scope"])?,
        id,
        now,
    };
    let record = op.required()?;
    ensure!(
        record["tombstoned_at"].is_null() && normalize_scope(&record["scope"])? == op.scope,
        "artifact is no longer in this work scope"
    );
    let chosen = records::revision(db, id, revision)?;
    ensure!(
        chosen["source_ref"]
            .as_str()
            .or_else(|| chosen["content_ref"].as_str())
            == Some(source),
        "publication source revision changed"
    );
    let head = record["current_revision"]
        .as_i64()
        .context("missing artifact head")?;
    let mut version = record["version"]
        .as_i64()
        .context("missing artifact version")?;
    let mut renders = Vec::new();
    let mut validations = Vec::new();
    let key = text(job, "job_id", 512)?;
    for item in staged {
        op.now = op.now.next_up();
        let mut render = item.clone();
        let fields = render.as_object_mut().context("invalid render evidence")?;
        let check = fields.remove("validation");
        render["created_at"] = json!(op.now);
        let format = text(&render, "format", 80)?;
        let render_id = text(&render, "render_id", 200)?;
        db.execute("INSERT INTO work_artifact_render(render_id,artifact_id,artifact_revision,format,renderer,
            renderer_version,output_ref,preview_refs_json,diagnostics_ref,normalized_sha256,status,created_at)
            VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",params![render_id,id,revision,format,text(&render,"renderer",200)?,
                text(&render,"renderer_version",120)?,text(&render,"output_ref",512)?,render["preview_refs"].to_string(),
                render["diagnostics_ref"].as_str().unwrap_or(""),text(&render,"normalized_sha256",64)?,"succeeded",op.now])?;
        version = op.bump(version, head)?;
        op.event(
            "artifact.rendered",
            &record["scope"],
            version,
            json!({"render_id":render_id,"revision":revision,"format":format,"status":"succeeded"}),
            &format!("{key}:render:{format}"),
        )?;
        if let Some(mut check) = check {
            check["created_at"] = json!(op.now);
            let validation_id = text(&check, "validation_id", 200)?;
            let findings = check["findings"]
                .as_array()
                .context("missing validation findings")?;
            db.execute("INSERT INTO work_artifact_validation(validation_id,artifact_id,artifact_revision,validator,
                    validator_version,status,findings_json,report_ref,created_at,render_id)
                VALUES (?,?,?,?,?,?,?,?,?,?)",params![validation_id,id,revision,text(&check,"validator",120)?,text(&check,"validator_version",120)?,
                    text(&check,"status",64)?,check["findings"].to_string(),text(&check,"report_ref",512)?,op.now,render_id])?;
            version = op.bump(version, head)?;
            op.event(
                "artifact.validated",
                &record["scope"],
                version,
                json!({"validation_id":validation_id,"revision":revision,"status":check["status"],
                "findings":findings.len()}),
                &format!("{key}:validate:{format}"),
            )?;
            validations.push(check);
        }
        renders.push(render);
    }
    let mut alias = Value::Null;
    if promote && manifest["alias"].as_str().is_some_and(|v| !v.is_empty()) {
        let current = op.required()?;
        let name = text(manifest, "alias", 240)?;
        let scope_key = scope_key(&current["scope"])?;
        alias = if let Some(existing) = db.query_row(
            "SELECT version,updated_at FROM work_artifact_alias WHERE scope_key=? AND alias=? AND artifact_id=? AND artifact_revision=?",
            params![scope_key,name,id,revision],
            |r| Ok(json!({"schema":"variant1.artifact-alias.v1","alias":name,"scope_key":scope_key,
                "artifact_id":id,"revision":revision,"version":r.get::<_,i64>(0)?,"updated_at":r.get::<_,f64>(1)?})),
        ).optional()? {
            existing
        } else {
            op.alias(&current, manifest, revision, None)?
        };
        version = op.required()?["version"]
            .as_i64()
            .context("missing published version")?;
    }
    Ok(json!({"alias":alias,"version":version,"renders":renders,"validations":validations}))
}
