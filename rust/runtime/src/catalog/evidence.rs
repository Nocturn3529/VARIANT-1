use super::{
    inspection::rows,
    operator::{digest, field, now, CatalogReleases, PRIVATE},
    PROFILE,
};
use crate::execution_store::new_execution_id;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

const SCHEMA: &str = "variant1.astb.foundry-evidence.v1";

pub(super) struct Evidence<'a> {
    pub level: &'a str,
    pub kind: &'a str,
    pub evaluator: &'a str,
    pub provenance: &'a str,
    pub payload: Value,
    pub public: Value,
}

fn receipt(db: &Connection, draft: &Value, key: &str, kind: &str) -> Result<bool> {
    let mut report = draft[key].clone();
    if report.is_null() {
        return Ok(false);
    }
    let body = report.as_object_mut().context("invalid mutation receipt")?;
    let id = body
        .remove("receipt_id")
        .context("missing mutation receipt")?;
    let hash = body
        .remove("receipt_digest")
        .context("missing mutation digest")?;
    let (payload, stored):(String,String) = db.query_row(
        "SELECT payload_json,receipt_digest FROM mutation_receipt WHERE receipt_id=? AND chat_id=? AND draft_id=? AND kind=?",
        params![id.as_str(),draft["chat_id"].as_str(),draft["draft_id"].as_str(),kind],
        |r| Ok((r.get(0)?,r.get(1)?)))?;
    ensure!(
        hash == stored
            && stored == digest(&report)?
            && serde_json::from_str::<Value>(&payload)? == report
            && report["draft_id"] == draft["draft_id"]
            && report["source_sha256"] == draft["source_sha256"],
        "mutation evidence digest changed"
    );
    Ok(true)
}

impl CatalogReleases {
    pub(super) fn record(
        &self,
        db: &Connection,
        draft: &Value,
        item: Evidence<'_>,
    ) -> Result<Value> {
        let id = new_execution_id("evidence")?;
        let chat = field(draft, "chat_id")?;
        let draft = field(draft, "draft_id")?;
        let mut body = json!({"schema":SCHEMA,"evidence_id":id,"chat_id":chat,"draft_id":draft,
            "level":item.level,"kind":item.kind,"evaluator_version":item.evaluator,
            "payload":item.payload,"public":item.public,"provenance":item.provenance,"privacy_class":"private_local"});
        let (reference, sha) = self.put(&body, "catalog_release_private_evidence", PRIVATE)?;
        body.as_object_mut().unwrap().remove("payload");
        body["payload_sha256"] = sha.clone().into();
        db.execute("INSERT INTO catalog_release_evidence(evidence_id,chat_id,draft_id,level,kind,evaluator_version,
            payload_ref,payload_sha256,public_json,provenance,privacy_class,created_at)
            VALUES(?,?,?,?,?,?,?,?,?,?,'private_local',?)",
            params![id,chat,draft,item.level,item.kind,item.evaluator,reference,sha,body.to_string(),item.provenance,now()?])?;
        Ok(body)
    }

    pub(super) fn latest(
        &self,
        db: &Connection,
        chat: &str,
        draft: &str,
        level: &str,
    ) -> Result<Value> {
        let (id,reference,sha,public):(String,String,String,String)=db.query_row(
            "SELECT evidence_id,payload_ref,payload_sha256,public_json FROM catalog_release_evidence
            WHERE chat_id=? AND draft_id=? AND level=? ORDER BY rowid DESC LIMIT 1",
            params![chat,draft,level],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))
            .with_context(||format!("missing {level} release evidence"))?;
        let mut item = self.read(&reference, &sha, PRIVATE)?;
        ensure!(
            item["schema"] == SCHEMA
                && item["evidence_id"] == id
                && item["chat_id"] == chat
                && item["draft_id"] == draft
                && item["level"] == level,
            "invalid release evidence scope"
        );
        let payload = item
            .as_object_mut()
            .unwrap()
            .remove("payload")
            .context("missing private evidence")?;
        item["payload_sha256"] = sha.into();
        ensure!(
            serde_json::from_str::<Value>(&public)? == item,
            "release evidence changed"
        );
        item["payload"] = payload;
        Ok(item)
    }

    pub fn extract_episode(&self, chat: &str, id: &str) -> Result<Value> {
        self.write(|db|{
            let draft = self.draft(chat,id)?;
            let (count,successes):(u64,u64)=db.query_row(
                "SELECT COUNT(*),COUNT(*) FILTER(WHERE status='succeeded') FROM mutation_invocation WHERE chat_id=? AND draft_id=?",
                [chat,id],|r|Ok((r.get(0)?,r.get(1)?)))?;
            let mut invocations = rows(db,"SELECT status,observed_calls_json,result_sha256,
                json_extract(metadata_json,'$.duration_ms') AS duration_ms,created_at
                FROM mutation_invocation WHERE chat_id=? AND draft_id=? ORDER BY rowid DESC LIMIT 128",[chat,id])?;
            invocations.reverse();
            let probation = rows(db,"SELECT * FROM mutation_probation WHERE chat_id=? AND draft_id=?",[chat,id])?
                .pop().unwrap_or_default();
            let mut receipts = rows(db,"SELECT kind,receipt_digest,created_at FROM mutation_receipt
                WHERE chat_id=? AND draft_id=? ORDER BY rowid DESC LIMIT 129",[chat,id])?;
            let truncated = receipts.len()>128 || count>128;
            receipts.truncate(128);
            receipts.reverse();
            let dependencies = draft["dependencies"].as_array().context("invalid draft dependencies")?
                .iter().map(|row| &row["ref"]).collect::<Vec<_>>();
            let episode=json!({
                "schema":"variant1.astb.episode.v1","task_input_digest":"revision_unavailable",
                "provider":"revision_unavailable","model_id":"revision_unavailable",
                "provider_model_revision":"revision_unavailable","harness_profile":PROFILE,
                "graph_revision":"chat.ipython.v2","catalog_release_id":draft["catalog_release_id"],
                "slot_id":draft["slot_id"],"source_sha256":draft["source_sha256"],
                "schema_sha256":digest(&draft["schema"])?,"dependency_versions":dependencies,
                "bpe_views_exposed":"receipt_unavailable","invocations":invocations,"probation":probation,
                "mutation_receipts":receipts,"privacy_class":"private_local","oracle_content_included":false,
                "history_truncated":truncated,"invocation_count":count
            });
            let mut levels=vec!["E0"];
            if receipt(db,&draft,"validation","validated")? && receipt(db,&draft,"host_test","tested")?
                && draft["host_test"]["authority"]=="host" {
                levels.push("E1");
                if probation["status"]=="passed" && successes>=2 {
                    levels.push("E2");
                }
            }
            let public=json!({"slot_id":draft["slot_id"],"source_sha256":draft["source_sha256"],"invocation_count":count,
                "probation_status":probation["status"],"history_truncated":truncated,"oracle_content_included":false});
            let mut evidence=Vec::new();
            for level in &levels {
                evidence.push(self.record(db,&draft,Evidence{level,kind:"episode_extraction",
                    evaluator:"variant1.astb.episode-extractor.v1",provenance:"authoritative_mutation_repository",
                    payload:episode.clone(),public:public.clone()})?);
            }
            Ok(json!({"episode_sha256":digest(&episode)?,"levels":levels,"evidence":evidence}))
        })
    }
}
