use super::{inspection::rows, legacy::table, Catalog};
use anyhow::{ensure, Context, Result};
use rusqlite::params;
use serde_json::{json, Value};

impl Catalog {
    pub fn release_status(&self, chat: &str, draft: &str, limit: usize) -> Result<Value> {
        let mut status = json!({
            "schema":"variant1.astb.foundry-status.v1","evidence":[],"releases":[],
            "pointers":[],"revocations":[],"live_catalog_pointer_mutable_from_foundry":false
        });
        let Some(mut db) = self.0.store.legacy()? else {
            return Ok(status);
        };
        let tx = db.transaction()?;
        let cap = limit.clamp(1, 100);
        if table(&tx, "catalog_release_evidence")? {
            let records = rows(
                &tx,
                "SELECT chat_id,draft_id,public_json,created_at FROM catalog_release_evidence
                 WHERE (?1='' OR chat_id=?1) AND (?2='' OR draft_id=?2)
                 ORDER BY created_at DESC LIMIT ?3",
                params![chat, draft, cap],
            )?;
            let mut evidence = Vec::with_capacity(records.len());
            for record in records {
                let body = &record["public"];
                ensure!(
                    body.is_object()
                        && body["chat_id"] == record["chat_id"]
                        && body["draft_id"] == record["draft_id"],
                    "invalid release evidence scope"
                );
                let mut item = json!({"created_at":record["created_at"]});
                for key in [
                    "schema",
                    "evidence_id",
                    "chat_id",
                    "draft_id",
                    "level",
                    "kind",
                    "evaluator_version",
                    "payload_sha256",
                    "public",
                    "provenance",
                    "privacy_class",
                ] {
                    if let Some(value) = body.get(key) {
                        item[key] = value.clone();
                    }
                }
                evidence.push(item);
            }
            status["evidence"] = evidence.into();
        }
        if table(&tx, "catalog_release_release")? {
            let mut releases=rows(&tx,"SELECT release_id,draft_id,base_catalog_release_id,content_sha256,artifact_ref,
                    compatibility_json AS compatibility_text,rollback_release_id,status,approved_by,created_at
                    FROM catalog_release_release ORDER BY created_at DESC LIMIT ?1",[cap])?;
            for release in &mut releases {
                let raw = release
                    .as_object_mut()
                    .unwrap()
                    .remove("compatibility_text")
                    .unwrap();
                release["compatibility"] =
                    serde_json::from_str(raw.as_str().context("missing compatibility document")?)?;
                release["compatibility_json"] = raw;
            }
            status["releases"] = releases.into();
        }
        if table(&tx, "catalog_release_pointer")? {
            status["pointers"]=rows(&tx,"SELECT channel,release_id,previous_release_id,revision,updated_at FROM catalog_release_pointer
                  WHERE channel IN ('candidate','canary') ORDER BY channel",[])?.into();
        }
        if table(&tx, "catalog_release_revocation")? {
            status["revocations"]=rows(&tx,"SELECT revocation_id,release_id,reason,actor,created_at FROM catalog_release_revocation
                       ORDER BY created_at DESC LIMIT ?1",[cap])?.into();
        }
        Ok(status)
    }
}
