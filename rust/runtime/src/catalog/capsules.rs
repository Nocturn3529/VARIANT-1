use super::{
    inspection::rows,
    operator::{digest, field, now, CatalogReleases, CAPSULES, PRIVATE},
    replay::compatibility,
};
use crate::mutation_worker::WORKER_PROTOCOL;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const SCHEMA: &str = "variant1.astb.capsule-release.v1";

fn capsule_id(hash: &str) -> Result<String> {
    let prefix = hash.get(..24).context("invalid release digest")?;
    Ok(format!("astb.capsule.{prefix}.v1"))
}

impl CatalogReleases {
    pub(super) fn prototype(draft: &Value) -> Value {
        json!({"schema":SCHEMA,"base_catalog_release_id":draft["catalog_release_id"],
            "slot_id":draft["slot_id"],"kind":draft["declared_kind"],"alias":draft["alias"],"purpose":draft["purpose"],
            "schema_document":draft["schema"],"source":draft["source"],"source_sha256":draft["source_sha256"],
            "dependencies":draft["dependencies"],"environment":WORKER_PROTOCOL,"live_catalog_pointer_changed":false})
    }

    pub fn publish_capsule(&self, chat: &str, id: &str, profile: &Value) -> Result<Value> {
        compatibility(profile)?;
        self.write(|db|{
            let candidate=self.candidate(db,chat,id)?;
            let approval=self.latest(db,chat,id,"E4").context("capsule publication requires E4 evidence")?;
            let checked=&approval["payload"];
            ensure!(approval["kind"]=="release_approval" && approval["provenance"]=="explicit_operator_approval"
                && checked["security_report"]["status"]=="passed" && checked["canary_report"]["status"]=="passed"
                && checked["candidate_sha256"]==candidate.fingerprint,"E4 candidate or report changed");
            ensure!(checked["approved_by"]==self.actor,"capsule publisher differs from the approved E4 actor");
            ensure!(&checked["compatibility"]==profile,"capsule compatibility differs from E4");
            let paired=self.paired(db,&candidate)?;
            ensure!(checked["replay_id"]==paired["public"]["replay_id"] && checked["replay_sha256"]==paired["payload_sha256"],
                "E4 approval does not match the latest replay");
            let evidence=Value::Array(rows(db,"SELECT evidence_id,level,payload_sha256 FROM catalog_release_evidence
                WHERE chat_id=? AND draft_id=? AND rowid<=(SELECT rowid FROM catalog_release_evidence WHERE evidence_id=?)
                ORDER BY rowid LIMIT 10001",params![chat,id,field(&approval,"evidence_id")?])?);
            ensure!(evidence.as_array().is_some_and(|v|!v.is_empty() && v.len()<=10000),"invalid capsule evidence history");
            let mut payload=Self::prototype(&candidate.draft);
            ensure!(checked["capsule_sha256"]==digest(&payload)?,"capsule differs from approved content");
            payload["evidence"]=evidence.clone();
            payload["compatibility"]=profile.clone();
            payload["approved_by"]=self.actor.clone().into();
            let (reference,sha)=self.put(&payload,"catalog_release_capsule_release",CAPSULES)?;
            let release=capsule_id(&sha)?;
            let previous=Self::pointer(db,"candidate")?.release;
            db.execute("INSERT INTO catalog_release_release(release_id,draft_id,base_catalog_release_id,content_sha256,
                artifact_ref,evidence_digest,compatibility_json,rollback_release_id,status,approved_by,created_at)
                VALUES(?,?,?,?,?,?,?,?,'approved_unselected',?,?) ON CONFLICT(release_id) DO NOTHING",
                params![release,id,self.catalog.release_id(),sha,reference,digest(&evidence)?,profile.to_string(),previous,self.actor,now()?])?;
            let record=self.available(db,&release)?;
            ensure!(record["content_sha256"]==sha && record["draft_id"]==id,"immutable release collision");
            Ok(json!({"release_id":release,"content_sha256":sha,"artifact_ref":reference,
                "status":record["status"],"live_catalog_pointer_changed":false,
                "rollback_release_id":record["rollback_release_id"].as_str().filter(|s|!s.is_empty())}))
        })
    }

    pub(super) fn available(&self, db: &Connection, id: &str) -> Result<Value> {
        let row=rows(db,"SELECT * FROM catalog_release_release
            WHERE release_id=?1 AND status IN ('approved_unselected','selected_candidate','selected_canary')
            AND NOT EXISTS (SELECT 1 FROM catalog_release_revocation WHERE release_id=?1)",[id])?
            .pop().context("catalog release is unavailable")?;
        let hash = field(&row, "content_sha256")?;
        ensure!(
            id == capsule_id(hash)? && row["base_catalog_release_id"] == self.catalog.release_id(),
            "incompatible capsule identity"
        );
        let mut body = self.read(field(&row, "artifact_ref")?, hash, CAPSULES)?;
        compatibility(&body["compatibility"])?;
        let source = body["source"].as_str().context("missing capsule source")?;
        ensure!(
            body["schema"] == SCHEMA
                && body["base_catalog_release_id"] == row["base_catalog_release_id"]
                && body["environment"] == WORKER_PROTOCOL
                && body["approved_by"] == row["approved_by"]
                && body["compatibility"] == row["compatibility"]
                && body["live_catalog_pointer_changed"] == false
                && body["source_sha256"] == format!("{:x}", Sha256::digest(source.as_bytes()))
                && row["evidence_digest"] == digest(&body["evidence"])?,
            "capsule integrity error"
        );
        let approval = body["evidence"]
            .as_array()
            .and_then(|v| v.last())
            .context("missing capsule approval")?;
        let approval_sha = field(approval, "payload_sha256")?;
        let checked = self.read(
            &format!("artifact://sha256/{approval_sha}"),
            approval_sha,
            PRIVATE,
        )?;
        ensure!(
            approval["level"] == "E4"
                && checked["level"] == "E4"
                && checked["evidence_id"] == approval["evidence_id"]
                && checked["draft_id"] == row["draft_id"]
                && checked["provenance"] == "explicit_operator_approval"
                && checked["payload"]["approved_by"] == body["approved_by"]
                && checked["payload"]["compatibility"] == body["compatibility"],
            "capsule approval mismatch"
        );
        for key in ["approved_by", "compatibility", "evidence"] {
            body.as_object_mut().unwrap().remove(key);
        }
        ensure!(
            checked["payload"]["capsule_sha256"] == digest(&body)?,
            "capsule differs from approved content"
        );
        Ok(row)
    }
}
