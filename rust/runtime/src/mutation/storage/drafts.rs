use super::{digest, guard, new_execution_id, now, receipt, required, stable, Lease, Storage};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) fn draft(db: &Connection, chat: &str, id: &str) -> Result<Value> {
    let mut statement =
        db.prepare("SELECT * FROM mutation_draft WHERE chat_id=? AND draft_id=?")?;
    let mut rows = statement.query([chat, id])?;
    let row = rows.next()?.context("unknown_draft")?;
    let mut value: Value = serde_json::from_str(&row.get::<_, String>("body_json")?)?;
    ensure!(value.is_object(), "invalid mutation draft");
    for key in ["chat_id", "draft_id", "slot_id", "status"] {
        value[key] = row.get::<_, String>(key)?.into();
    }
    for key in ["generation", "authority_revision", "epoch"] {
        value[key] = row.get::<_, u64>(key)?.into();
    }
    for key in ["created_at", "updated_at"] {
        value[key] = row.get::<_, f64>(key)?.into();
    }
    for key in ["validation", "host_test"] {
        value[key] = serde_json::from_str(&row.get::<_, String>(format!("{key}_json").as_str())?)?;
    }
    Ok(value)
}

pub(super) fn candidate(db: &Connection, lease: &Lease, id: &str) -> Result<Value> {
    let item = draft(db, &lease.chat_id, id)?;
    ensure!(
        item["generation"] == lease.generation,
        "stale_kernel_generation"
    );
    ensure!(
        item["epoch"] == lease.epoch && item["catalog_release_id"] == lease.catalog_release_id,
        "stale_catalog_release"
    );
    ensure!(
        item["authority_revision"] == lease.revision,
        "mutation_authority_changed"
    );
    for (field, kind) in [("validation", "validated"), ("host_test", "tested")] {
        let mut body = item[field].clone();
        if body.is_null() {
            continue;
        }
        let entry = body.as_object_mut().context("invalid mutation receipt")?;
        let receipt_id = entry
            .remove("receipt_id")
            .context("missing mutation receipt")?;
        let hash = entry
            .remove("receipt_digest")
            .context("missing mutation receipt digest")?;
        let stored: (String, String) = db
            .query_row(
                "SELECT receipt_digest,payload_json FROM mutation_receipt
             WHERE receipt_id=? AND chat_id=? AND draft_id=? AND kind=?",
                params![receipt_id.as_str(), lease.chat_id, id, kind],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .context("missing mutation receipt")?;
        ensure!(
            hash == stored.0
                && hash == digest(&body)?
                && stored.1 == stable(&body)?
                && body["draft_id"] == id
                && body["source_sha256"] == item["source_sha256"],
            "mutation receipt digest changed"
        );
    }
    Ok(item)
}

pub(super) fn failure(
    db: &Connection,
    item: &Value,
    stage: &str,
    code: &str,
    details: &Value,
) -> Result<()> {
    db.execute(
        "INSERT INTO mutation_failure VALUES(?,?,?,?,?,?,?,?)",
        params![
            new_execution_id("mfail")?,
            item["chat_id"].as_str(),
            item["draft_id"].as_str(),
            stage,
            item["proposal_fingerprint"].as_str(),
            code,
            stable(details)?,
            now()
        ],
    )?;
    Ok(())
}

pub(super) fn merge_dependencies(db: &Connection, item: &Value, extra: &Value) -> Result<()> {
    if extra.is_null() || extra.as_array().is_some_and(Vec::is_empty) {
        return Ok(());
    }
    let original = item["dependencies"]
        .as_array()
        .context("invalid draft dependencies")?;
    let mut merged = BTreeMap::new();
    for row in original
        .iter()
        .chain(extra.as_array().context("invalid observed dependencies")?)
    {
        merged.insert(required(row, "proxy")?, row);
    }
    let data = stable(&json!(merged.into_values().collect::<Vec<_>>()))?;
    db.execute("UPDATE mutation_draft SET body_json=json_set(body_json,'$.dependencies',json(?)),updated_at=? WHERE chat_id=? AND draft_id=?",
        params![data,now(),item["chat_id"].as_str(),item["draft_id"].as_str()])?;
    Ok(())
}

impl Storage {
    pub fn draft(&self, chat: &str, id: &str) -> Result<Value> {
        self.read(|db| draft(db, chat, id))
    }

    pub fn propose(&self, lease: &Lease, data: &Value) -> Result<Value> {
        let chat = &lease.chat_id;
        let category = required(data, "category_id")?;
        let position = data["position"]
            .as_u64()
            .context("invalid mutation position")?;
        let slot = required(data, "slot_id")?;
        ensure!(
            slot == format!("{}/{category}/{position}", lease.catalog_release_id)
                && !category.contains('/'),
            "stale_mutation_target"
        );
        ensure!(
            data.get("chat_id").is_none_or(|v| v == chat)
                && data
                    .get("catalog_release_id")
                    .is_none_or(|v| v == &lease.catalog_release_id),
            "stale_mutation_target"
        );
        let kind = required(data, "declared_kind")?;
        ensure!(
            matches!(kind, "create" | "revise" | "mutate" | "method"),
            "invalid_kind"
        );
        let alias = required(data, "alias")?;
        let purpose = required(data, "purpose")?;
        ensure!(purpose.chars().count() <= 2000, "invalid_purpose");
        let source_ref = required(data, "source_ref")?;
        let hash = required(data, "source_sha256")?;
        ensure!(
            hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid mutation source digest"
        );
        ensure!(
            data["schema"].is_object() && data["params"].is_object(),
            "invalid mutation schema"
        );
        let tests = data.get("tests").cloned().unwrap_or_else(|| json!([]));
        ensure!(
            tests.as_array().is_some_and(|v| v.len() <= 20) && stable(&tests)?.len() <= 64 * 1024,
            "test_quota"
        );
        let dependencies = data
            .get("dependencies")
            .cloned()
            .unwrap_or_else(|| json!([]));
        ensure!(dependencies.is_array(), "invalid mutation dependencies");
        let fingerprint = digest(
            &json!({"catalog_release_id":lease.catalog_release_id,"slot_id":slot,"kind":kind,
            "source_sha256":hash,"schema":data["schema"],"dependencies":dependencies}),
        )?;
        self.write(|db|{
            guard(db,lease,true)?;
            let parent=super::slots::head(db,lease,slot)?;
            let previous=parent.as_ref().and_then(|p|p["version"].as_u64()).unwrap_or(0);
            if let Some(version)=data.get("parent_slot_version").filter(|v|!v.is_null()){
                ensure!(version.as_u64()==Some(previous),"stale_mutation_target");
            }
            ensure!(data["parent_slot_id"].as_str().is_none_or(|p|p.is_empty()||p==slot),"parent_mismatch");
            if kind=="create"{ensure!(parent.is_none(),"slot_already_active");}
            if kind=="revise"{
                let parent=parent.as_ref().context("revision_parent_changed")?;
                ensure!(matches!(parent["declared_kind"].as_str(),Some("create"|"revise"))&&parent["alias"]==alias,"revision_parent_changed");
            }
            let body=json!({"catalog_release_id":lease.catalog_release_id,"category_id":category,"position":position,
                "declared_kind":kind,"parent_slot_id":slot,"parent_slot_version":previous,"alias":alias,"purpose":purpose,
                "schema":data["schema"],"params":data["params"],"source_ref":source_ref,"source_sha256":hash,
                "proposal_fingerprint":fingerprint,"parameter_order":data["parameter_order"],"dependencies":dependencies,"tests":tests});
            let id=new_execution_id("draft")?;
            let time=now();
            db.execute("INSERT INTO mutation_draft(draft_id,chat_id,epoch,generation,authority_revision,slot_id,status,body_json,created_at,updated_at)
                VALUES(?,?,?,?,?,?,'draft',?,?,?)",params![id,chat,lease.epoch,lease.generation,lease.revision,slot,stable(&body)?,time,time])?;
            let receipt=receipt(db,chat,&id,"proposed",json!({"draft_id":id,"slot_id":slot,"declared_kind":kind,
                "source_sha256":hash,"schema_sha256":digest(&data["schema"])?,"mount_revision":lease.mount_revision}))?;
            Ok(json!({"draft_id":id,"status":"draft","slot_id":slot,"kind":kind,"alias":alias,"source_sha256":hash,"receipt":receipt}))
        })
    }

    pub fn validated(&self, lease: &Lease, id: &str, report: &Value) -> Result<Value> {
        let ok = report["ok"]
            .as_bool()
            .context("invalid validation report")?;
        self.write(|db|{
            guard(db,lease,true)?;
            let item=candidate(db,lease,id)?;
            ensure!(item["status"]=="draft","draft_not_validatable");
            ensure!(report.get("source_sha256").is_none_or(|v|v==&item["source_sha256"]),"mutation source digest mismatch");
            let mut evidence=report.clone();
            evidence["draft_id"]=id.into();
            evidence["source_sha256"]=item["source_sha256"].clone();
            let receipt=receipt(db,&lease.chat_id,id,"validated",evidence)?;
            let status=if ok{"validated"}else{"rejected"};
            let updated=db.execute("UPDATE mutation_draft SET status=?,validation_json=?,updated_at=? WHERE chat_id=? AND draft_id=? AND status='draft'",
                params![status,stable(&receipt)?,now(),lease.chat_id,id])?;
            ensure!(updated==1,"draft_not_validatable");
            if !ok{
                failure(db,&item,"validation",report["error"]["code"].as_str().unwrap_or("validation_failed"),&report["error"])?;
            }
            Ok(receipt)
        })
    }

    pub fn tested(
        &self,
        lease: &Lease,
        id: &str,
        report: &Value,
        dependencies: &Value,
    ) -> Result<Value> {
        let ok = report["ok"].as_bool().context("invalid test report")?;
        let authority = report["authority"].as_str().unwrap_or("host");
        self.write(|db|{
            guard(db,lease,true)?;
            let item=candidate(db,lease,id)?;
            ensure!(matches!(item["status"].as_str(),Some("draft"|"validated"|"tested")),"draft_not_testable");
            let mut evidence=report.clone();
            evidence["draft_id"]=id.into();
            evidence["source_sha256"]=item["source_sha256"].clone();
            evidence["authority"]=authority.into();
            let receipt=receipt(db,&lease.chat_id,id,"tested",evidence)?;
            merge_dependencies(db,&item,dependencies)?;
            if authority=="host" {
                ensure!(item["validation"]["ok"]==true,"validation_failed");
                let updated=db.execute("UPDATE mutation_draft SET status='tested',host_test_json=?,updated_at=? WHERE chat_id=? AND draft_id=? AND status IN ('validated','tested')",
                    params![stable(&receipt)?,now(),lease.chat_id,id])?;
                ensure!(updated==1,"draft_not_testable");
                if !ok{failure(db,&item,"host_test","case_failure",&json!({"cases_sha256":report["cases_sha256"]}))?;}
            }
            Ok(receipt)
        })
    }
}
