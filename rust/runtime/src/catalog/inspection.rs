use super::{legacy::table, Catalog};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, types::ValueRef, Connection, Params};
use serde_json::{json, Value};

pub(super) fn rows(db: &Connection, sql: &str, args: impl Params) -> Result<Vec<Value>> {
    collect_rows(db, sql, args, Ok)
}

pub(crate) fn collect_rows(
    db: &Connection,
    sql: &str,
    args: impl Params,
    mut project: impl FnMut(Value) -> Result<Value>,
) -> Result<Vec<Value>> {
    let mut query = db.prepare(sql)?;
    let names: Vec<String> = query
        .column_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut cursor = query.query(args)?;
    let mut result = Vec::new();
    while let Some(row) = cursor.next()? {
        let mut item = json!({});
        for (i, name) in names.iter().enumerate() {
            let value = match row.get_ref(i)? {
                ValueRef::Integer(n) => n.into(),
                ValueRef::Real(n) if n.is_finite() => n.into(),
                ValueRef::Null => Value::Null,
                ValueRef::Text(bytes) if bytes.len() <= 1_048_576 => {
                    std::str::from_utf8(bytes)?.into()
                }
                _ => bail!("invalid catalog record"),
            };
            if let Some(key) = name.strip_suffix("_json") {
                item[key] = serde_json::from_str(value.as_str().context("missing catalog JSON")?)?;
            } else {
                item[name] = value;
            }
        }
        result.push(project(item)?);
    }
    Ok(result)
}

const DESCENDANTS: &str = "WITH RECURSIVE descendants(child_id,child_chat_id) AS (
    SELECT child_id,child_chat_id FROM astb_child_handle WHERE parent_chat_id=?1
    UNION SELECT c.child_id,c.child_chat_id FROM astb_child_handle c
    JOIN descendants p ON c.parent_chat_id=p.child_chat_id AND p.child_chat_id<>''
) ";

impl Catalog {
    pub(crate) fn child_history(
        root: &std::path::Path,
        chat: &str,
        limit: usize,
    ) -> Result<Vec<Value>> {
        let rows = super::legacy::read_history(root, |db| {
            if !table(db, "astb_child_handle")? {
                return Ok(Vec::new());
            }
            let sql = "WITH RECURSIVE history(child_id,child_chat_id,parent_chat_id,depth,created_at) AS (
                SELECT child_id,child_chat_id,parent_chat_id,1,created_at FROM astb_child_handle
                WHERE parent_chat_id=?1 COLLATE BINARY AND deletion_state=''
                UNION ALL
                SELECT c.child_id,c.child_chat_id,c.parent_chat_id,h.depth+1,c.created_at
                FROM astb_child_handle c JOIN history h ON c.parent_chat_id=h.child_chat_id COLLATE BINARY
                WHERE h.child_chat_id<>'' AND c.deletion_state=''
                ORDER BY 4,5,1 LIMIT ?2
            ), owners AS (
                SELECT child_chat_id,count(*) count FROM astb_child_handle
                WHERE child_chat_id COLLATE BINARY IN (SELECT child_chat_id FROM history)
                GROUP BY child_chat_id COLLATE BINARY
            )
            SELECT h.child_id,h.child_chat_id,h.parent_chat_id,h.depth,h.created_at,c.run_generation,
                substr(c.name,1,256) name,substr(c.status,1,64) status,owners.count unique_owners,
                CASE WHEN length(c.usage_json)<=16384 AND json_valid(c.usage_json)
                     THEN c.usage_json ELSE '{}' END usage_json
            FROM history h JOIN astb_child_handle c ON c.child_id=h.child_id COLLATE BINARY
                AND c.child_chat_id=h.child_chat_id COLLATE BINARY
                AND c.parent_chat_id=h.parent_chat_id COLLATE BINARY
            JOIN owners ON owners.child_chat_id=h.child_chat_id COLLATE BINARY
            ORDER BY h.depth,h.created_at,h.child_id LIMIT ?2";
            collect_rows(db, sql, params![chat, limit], |row| {
                crate::children::inspection::project(row, false)
            })
        })?;
        Ok(rows.unwrap_or_default())
    }

    pub fn legacy_child_inspection(&self, chat: &str, child: &str, limit: usize) -> Result<Value> {
        self.legacy_children(chat, child, limit, None)
    }

    pub(crate) fn legacy_children(
        &self,
        chat: &str,
        child: &str,
        limit: usize,
        native: Option<&[Value]>,
    ) -> Result<Value> {
        ensure!(
            !chat.trim().is_empty() && !chat.contains('\0'),
            "invalid chat identifier"
        );
        let empty =
            json!({"revision":0,"total":0,"active":0,"blocked":0,"truncated":false,"children":[]});
        let Some(mut db) = self.0.store.legacy()? else {
            return Ok(empty);
        };
        let tx = db.transaction()?;
        if !table(&tx, "astb_child_handle")? {
            return Ok(empty);
        }
        if let Some(native) = native {
            let check = format!(
                "{DESCENDANTS} SELECT EXISTS(
                SELECT 1 FROM descendants d LEFT JOIN astb_child_handle other
                    ON d.child_chat_id=other.child_chat_id
                WHERE other.child_id IS NULL OR other.child_id<>d.child_id
                    OR d.child_chat_id NOT GLOB 'childchat_?*'
                    OR d.child_chat_id GLOB '*[^a-zA-Z0-9_.-]*'
                    OR length(d.child_chat_id)>240 OR d.child_chat_id=?1)"
            );
            ensure!(
                !tx.query_row(&check, [chat], |r| r.get::<_, bool>(0))?,
                "ambiguous legacy lineage"
            );
            if !native.is_empty() {
                let ids = native
                    .iter()
                    .map(|row| &row["child_chat_id"])
                    .collect::<Vec<_>>();
                let conflict: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM astb_child_handle
                    WHERE child_chat_id IN (SELECT value FROM json_each(?)))",
                    [serde_json::to_string(&ids)?],
                    |r| r.get(0),
                )?;
                ensure!(!conflict, "ambiguous child chat");
            }
        }
        let revision = if table(&tx, "astb_child_clock")? {
            tx.query_row(
                "SELECT revision FROM astb_child_clock WHERE id=1",
                [],
                |r| r.get::<_, u64>(0),
            )?
        } else {
            0
        };
        let totals=format!("{DESCENDANTS} SELECT COUNT(*),COUNT(*) FILTER(WHERE status IN ('queued','running')),
            COUNT(*) FILTER(WHERE json_extract(outcome_json,'$.status')='blocked') FROM astb_child_handle JOIN descendants USING(child_id)");
        let (total, active, blocked) = tx.query_row(&totals, [chat], |r| {
            Ok((
                r.get::<_, u64>(0)?,
                r.get::<_, u64>(1)?,
                r.get::<_, u64>(2)?,
            ))
        })?;
        let sql=format!("{DESCENDANTS} SELECT c.child_id,c.parent_chat_id,c.child_chat_id,c.name,c.status,c.created_at,c.started_at,
            c.completed_at,c.updated_at,c.run_generation,
            CASE WHEN c.parent_chat_id<>?1 THEN (SELECT child_id FROM descendants WHERE child_chat_id=c.parent_chat_id LIMIT 1) END parent_child_id,
            substr(c.task_text,1,2000) task,NULLIF(c.outcome_run_id,'') run_id,c.outcome_json,c.model_route_json,
            c.usage_rollup_state,c.usage_rollup_error,c.work_job_id,c.error,c.terminal_reason,
            CASE WHEN json_valid(c.usage_json) THEN c.usage_json ELSE '{{}}' END usage_json,
            c.deletion_state,c.deletion_error,NULL last_activity,
            CASE WHEN ?2<>'' THEN substr(c.result_text,1,20000) END result_text,
            CASE WHEN ?2<>'' THEN c.project_roots_json ELSE '[]' END project_roots_json
            FROM astb_child_handle c JOIN descendants d ON d.child_id=c.child_id
            WHERE ?2='' OR c.child_id=?2 ORDER BY c.created_at,c.child_id LIMIT ?3");
        let children = collect_rows(
            &tx,
            &sql,
            params![chat, child, limit.clamp(1, 500)],
            |mut entry| {
                let map = entry.as_object_mut().unwrap();
                let state = map.remove("deletion_state").unwrap();
                let error = map.remove("deletion_error").unwrap();
                let cleanup = if state == "" {
                    Value::Null
                } else {
                    json!({"status":state,"complete":false,"error":(error!="").then_some(error)})
                };
                map.insert("cleanup".into(), cleanup);
                let raw = map.remove("result_text").unwrap();
                if child.is_empty() {
                    map.remove("project_roots");
                } else {
                    let mut report = raw.as_str().unwrap_or_default();
                    if report.starts_with("[child ") {
                        if let Some((_, body)) = report.split_once("] ") {
                            report = body;
                        }
                        report = report
                            .strip_suffix(
                                "\n(Self-reported by the child; verify critical results.)",
                            )
                            .unwrap_or(report);
                    }
                    entry["report"] = report.into();
                    entry["report_truncated"] = (report.chars().nth(16000).is_some()).into();
                }
                crate::children::inspection::project(entry, !child.is_empty())
            },
        )?;
        Ok(
            json!({"revision":revision,"total":total,"active":active,"blocked":blocked,
             "truncated":child.is_empty() && total>children.len() as u64,"children":children}),
        )
    }
}
