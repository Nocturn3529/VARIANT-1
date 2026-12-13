use super::compact;
use anyhow::{Context, Result};
use rusqlite::{params, Connection, Params};
use serde_json::{json, Value};

fn rows(db: &Connection, sql: &str, params: impl Params) -> Result<Vec<Value>> {
    let mut statement = db.prepare_cached(sql)?;
    let mut records = statement.query(params)?;
    let mut result = Vec::new();
    while let Some(row) = records.next()? {
        result.push(serde_json::from_str(row.get_ref(0)?.as_str()?)?);
    }
    Ok(result)
}

pub(super) fn objects(
    db: &Connection,
    scope: &Value,
    id: &str,
    kind: &str,
    tombstoned: bool,
    limit: i64,
) -> Result<Vec<Value>> {
    let mut records = rows(db,
        "SELECT json_object('schema','variant1.artifact-object.v1','artifact_id',artifact_id,
            'kind',kind,'title',name,'scope',json(scope_json),'current_revision',current_revision,
            'version',version,'created_at',created_at,'updated_at',updated_at,'tombstoned_at',tombstoned_at)
         FROM work_artifact_object
         WHERE (?1='' OR artifact_id=?1) AND (?2='' OR kind=?2) AND (?3 OR tombstoned_at IS NULL)
             AND json_type(scope_json)='object' AND NOT EXISTS (
                 SELECT 1 FROM json_each(scope_json) pinned
                 WHERE pinned.value NOT IN ('',0) AND NOT EXISTS (
                     SELECT 1 FROM json_each(?4) caller
                     WHERE caller.key=pinned.key AND caller.value=pinned.value
                 )
             )
         ORDER BY updated_at DESC,artifact_id LIMIT ?5",
        params![id,kind,tombstoned,scope.to_string(),limit])?;
    for record in &mut records {
        record["scope"] = compact(&record["scope"]);
    }
    Ok(records)
}

pub(super) fn revisions(
    db: &Connection,
    id: &str,
    revision: Option<i64>,
    limit: i64,
) -> Result<Vec<Value>> {
    rows(db,
        "SELECT json_object('schema','variant1.artifact-revision.v1','artifact_id',r.artifact_id,
            'revision',r.revision,'parent_revision',nullif(d.parent_revision,0),'content_ref',r.content_ref,
            'media_type',r.media_type,'source_ref',nullif(d.source_ref,''),'manifest_ref',nullif(d.manifest_ref,''),
            'metadata',json(r.metadata_json),'producer',json(coalesce(d.producer_json,'{}')),'created_at',r.created_at)
         FROM work_artifact_revision r LEFT JOIN work_artifact_revision_detail d
           ON r.artifact_id=d.artifact_id AND r.revision=d.revision
         WHERE r.artifact_id=?1 AND (?2 IS NULL OR r.revision=?2) ORDER BY r.revision DESC LIMIT ?3",
         params![id,revision,limit])
}

pub(super) fn revision(db: &Connection, id: &str, number: i64) -> Result<Value> {
    revisions(db, id, Some(number), 1)?
        .pop()
        .context("unknown artifact revision")
}

pub(super) fn snapshot(db: &Connection, artifact: &Value, id: &str, number: i64) -> Result<Value> {
    let revision = revision(db, id, number)?;
    let renders = rows(db,
        "SELECT json_object('schema','variant1.artifact-render.v1','render_id',render_id,'artifact_id',artifact_id,
            'revision',artifact_revision,'format',format,'renderer',renderer,'renderer_version',renderer_version,
            'output_ref',nullif(output_ref,''),'preview_refs',json(preview_refs_json),
            'diagnostics_ref',nullif(diagnostics_ref,''),'normalized_sha256',nullif(normalized_sha256,''),
            'status',status,'created_at',created_at)
         FROM work_artifact_render WHERE artifact_id=?1 AND artifact_revision=?2 ORDER BY created_at,render_id",
        params![id,number])?;
    let validations = rows(db,
        "SELECT json_object('schema','variant1.artifact-validation.v1','validation_id',validation_id,
            'render_id',nullif(render_id,''),'artifact_id',artifact_id,'revision',artifact_revision,
            'validator',validator,'validator_version',validator_version,'status',status,
            'findings',json(findings_json),'report_ref',nullif(report_ref,''),'created_at',created_at)
         FROM work_artifact_validation WHERE artifact_id=?1 AND artifact_revision=?2 ORDER BY created_at,validation_id",
        params![id,number])?;
    let aliases = rows(db,
        "SELECT json_object('schema','variant1.artifact-alias.v1','scope_key',scope_key,'alias',alias,
            'artifact_id',artifact_id,'revision',artifact_revision,'version',version,'updated_at',updated_at)
         FROM work_artifact_alias WHERE artifact_id=?1 ORDER BY scope_key,alias",
        [id])?;
    let links = rows(db,
        "SELECT json_object('link_id',link_id,'artifact_id',artifact_id,'artifact_revision',artifact_revision,
            'owner_kind',owner_kind,'owner_id',owner_id,'role',role,'created_at',created_at)
         FROM work_artifact_link WHERE artifact_id=?1 AND artifact_revision=?2 ORDER BY created_at,link_id",
        params![id,number])?;
    Ok(
        json!({"schema":"variant1.artifact-snapshot.v1","artifact":artifact,
        "revision":revision,"renders":renders,"validations":validations,"aliases":aliases,"links":links}),
    )
}
