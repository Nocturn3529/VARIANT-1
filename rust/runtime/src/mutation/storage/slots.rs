use super::{
    current, digest,
    drafts::{candidate, draft},
    guard, now, receipt, required, stable, Lease, Storage, RETAINED,
};
use crate::mutation::contract::valid_name;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

fn slots(db: &Connection, lease: &Lease) -> Result<Vec<String>> {
    let mut rows=db.prepare("SELECT slot_id FROM mutation_activation WHERE chat_id=? AND epoch=? AND active=1 ORDER BY slot_id")?;
    let ids = rows
        .query_map(params![lease.chat_id, lease.epoch], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ids)
}

fn published_draft(db: &Connection, lease: &Lease, slot: &str, id: &str) -> Result<Value> {
    let item = draft(db, &lease.chat_id, id)?;
    let category = required(&item, "category_id")?;
    let position = item["position"]
        .as_u64()
        .context("invalid mutation position")?;
    let source = required(&item, "source_sha256")?;
    ensure!(
        item["slot_id"] == slot
            && item["catalog_release_id"] == lease.catalog_release_id
            && item["epoch"] == lease.epoch
            && slot == format!("{}/{category}/{position}", lease.catalog_release_id)
            && valid_name(required(&item, "alias")?)
            && matches!(
                item["declared_kind"].as_str(),
                Some("create" | "revise" | "mutate" | "method")
            )
            && item["params"].is_object()
            && item["schema"].is_object()
            && item["validation"]["ok"] == true
            && item["host_test"]["authority"] == "host"
            && ["validation", "host_test"].iter().all(
                |field| item[field]["draft_id"] == id && item[field]["source_sha256"] == source
            ),
        "stale_mutation_ref"
    );
    Ok(item)
}

pub(super) fn head(db: &Connection, lease: &Lease, slot: &str) -> Result<Option<Value>> {
    let row=db.query_row("SELECT a.draft_id,a.version,a.mount_revision,v.previous_version,v.method_heads_json,v.content_sha256
        FROM mutation_activation a JOIN mutation_version v USING(chat_id,epoch,slot_id,version,draft_id)
        WHERE a.chat_id=? AND a.epoch=? AND a.slot_id=? AND a.active=1 AND v.status<>'garbage_collected'",
        params![lease.chat_id,lease.epoch,slot],|r|Ok((r.get::<_,String>(0)?,r.get::<_,u64>(1)?,r.get::<_,u64>(2)?,
            r.get::<_,u64>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?))).optional()?;
    let Some((id, version, mount, previous, heads, content)) = row else {
        return Ok(None);
    };
    ensure!(version > 0, "stale_mutation_ref");
    let mut item = published_draft(db, lease, slot, &id)?;
    let alias = required(&item, "alias")?;
    let kind = required(&item, "declared_kind")?;
    let heads: Value = serde_json::from_str(&heads)?;
    let entries = heads["methods"]
        .as_object()
        .context("invalid mutation method heads")?;
    ensure!(
        heads["base"] == (kind == "method")
            && match kind {
                "method" | "mutate" => heads["methods"][alias]["draft_id"] == id,
                _ => entries.is_empty(),
            },
        "invalid mutation method heads"
    );
    let mut methods = json!({});
    for (alias, entry) in entries {
        let method_id = required(entry, "draft_id")?;
        let method = if method_id == id {
            item.clone()
        } else {
            published_draft(db, lease, slot, method_id)?
        };
        ensure!(
            method["alias"] == *alias && method["declared_kind"] == kind,
            "stale_mutation_ref"
        );
        methods[alias] = method;
    }
    item["version"] = version.into();
    item["slot_version"] = version.into();
    item["active_version"] = version.into();
    item["mount_revision"] = mount.into();
    item["previous_version"] = previous.into();
    item["content_sha256"] = content.into();
    item["method_heads"] = heads;
    item["methods"] = methods;
    item["probation"] = super::history::probation(db, lease, slot)?.unwrap_or(Value::Null);
    Ok(Some(item))
}

fn projections(db: &Connection, lease: &Lease) -> Result<Vec<Value>> {
    let mut rows = slots(db, lease)?
        .into_iter()
        .map(|slot| head(db, lease, &slot)?.context("stale_mutation_ref"))
        .collect::<Result<Vec<_>>>()?;
    rows.sort_by(|left, right| {
        left["category_id"]
            .as_str()
            .cmp(&right["category_id"].as_str())
            .then(left["position"].as_u64().cmp(&right["position"].as_u64()))
    });
    Ok(rows)
}

pub(super) fn active(
    db: &Connection,
    lease: &Lease,
    slot: &str,
    version: u64,
    method: &str,
) -> Result<Value> {
    let mut item = head(db, lease, slot)?.context("stale_mutation_ref")?;
    ensure!(item["version"] == version, "stale_mutation_ref");
    if !method.is_empty() {
        let mut selected = item["methods"]
            .as_object_mut()
            .and_then(|v| v.remove(method))
            .context("stale_mutation_ref")?;
        selected["version"] = version.into();
        selected["slot_version"] = version.into();
        selected["mount_revision"] = item["mount_revision"].take();
        return Ok(selected);
    }
    Ok(item)
}

fn rank(effect: &str) -> u8 {
    match effect {
        "pure" => 0,
        "read" => 1,
        "write" => 2,
        "external_side_effect" | "external_effect" => 3,
        "interactive" => 4,
        _ => 99,
    }
}

fn method_heads(item: &Value, previous: Option<&Value>) -> Result<Value> {
    let kind = required(item, "declared_kind")?;
    let mut heads = json!({"base":kind=="method","methods":{}});
    if matches!(kind, "method" | "mutate") {
        let alias = required(item, "alias")?;
        let mut effect = "pure";
        if let Some(parent) = previous.filter(|_| kind == "method") {
            heads = parent["method_heads"].clone();
            let inherited = &parent["method_heads"]["methods"][alias];
            if !inherited.is_null() {
                effect = inherited["effect"].as_str().unwrap_or("pure");
                for dep in parent["methods"][alias]["dependencies"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let candidate = dep["effect_class"].as_str().unwrap_or("pure");
                    if rank(candidate) > rank(effect) {
                        effect = candidate;
                    }
                }
            }
        }
        heads["methods"][alias] = json!({"draft_id":item["draft_id"],"effect":effect});
    }
    Ok(heads)
}

fn retain(db: &Connection, lease: &Lease, slot: &str, previous: u64) -> Result<()> {
    let probation = super::history::probation(db, lease, slot)?.unwrap_or(Value::Null);
    let protected = [
        previous,
        probation["previous_version"].as_u64().unwrap_or_default(),
        probation["lkg_version"].as_u64().unwrap_or_default(),
    ];
    let versions=db.prepare("SELECT version FROM mutation_version WHERE chat_id=? AND slot_id=? AND epoch=? AND status<>'garbage_collected' ORDER BY version")?
        .query_map(params![lease.chat_id,slot,lease.epoch],|r|r.get::<_,u64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let count = (versions.len() + 1).saturating_sub(RETAINED as usize);
    for version in versions
        .into_iter()
        .filter(|v| !protected.contains(v))
        .take(count)
    {
        db.execute("UPDATE mutation_version SET status='garbage_collected' WHERE chat_id=? AND slot_id=? AND version=?",
            params![lease.chat_id,slot,version])?;
    }
    Ok(())
}

struct Change<'a> {
    slot: &'a str,
    id: &'a str,
    action: &'static str,
    previous: u64,
    target: u64,
    receipt: Value,
}

fn publish(db: &Connection, lease: &mut Lease, change: Change<'_>) -> Result<Value> {
    let Change {
        slot,
        id,
        action,
        previous,
        target,
        receipt,
    } = change;
    let chat = &lease.chat_id;
    let time = now();
    let revision = lease.mount_revision + 1;
    let overlay = lease.overlay_revision + 1;
    db.execute("UPDATE mutation_activation SET active=0 WHERE chat_id=? AND epoch=? AND slot_id=? AND active=1",params![chat,lease.epoch,slot])?;
    db.execute(
        "INSERT INTO mutation_activation VALUES(?,?,?,?,?,?,?,?,?,?)",
        params![
            chat,
            lease.epoch,
            slot,
            target,
            id,
            target != 0,
            action,
            revision,
            required(&receipt, "receipt_digest")?,
            time
        ],
    )?;
    if action == "activate" {
        db.execute("INSERT INTO mutation_probation VALUES(?,?,?,?,?,?,?,'probation',0,0,0,0,?)
            ON CONFLICT(chat_id,epoch,slot_id) DO UPDATE SET version=excluded.version,draft_id=excluded.draft_id,
            previous_version=excluded.previous_version,status='probation',calls=0,successful_calls=0,semantic_errors=0,mechanical_errors=0,updated_at=excluded.updated_at",
            params![chat,lease.epoch,slot,target,id,previous,previous,time])?;
        db.execute("UPDATE mutation_draft SET status='probation',updated_at=? WHERE chat_id=? AND draft_id=?",params![time,chat,id])?;
    } else {
        db.execute(
            "DELETE FROM mutation_probation WHERE chat_id=? AND epoch=? AND slot_id=?",
            params![chat, lease.epoch, slot],
        )?;
    }
    db.execute(
        "INSERT INTO mounts VALUES(?,?,?,?,?,?,?)",
        params![
            chat,
            revision,
            lease.epoch,
            lease.catalog_release_id,
            lease.category_id,
            format!("mutation_{action}"),
            time
        ],
    )?;
    let changed=db.execute("UPDATE mutation_authority SET overlay_revision=? WHERE chat_id=? AND overlay_revision=? AND generation=? AND authority_revision=?",
        params![overlay,chat,lease.overlay_revision,lease.generation,lease.revision])?;
    ensure!(changed == 1, "mutation_authority_changed");
    lease.mount_revision = revision;
    lease.overlay_revision = overlay;
    let mut result = json!({"ok":true,"slot_id":slot,"slot_version":target,"previous_slot_version":previous,
        "mount_revision":revision,"overlay_revision":overlay,"receipt":receipt});
    if action == "activate" {
        result["already_active"] = false.into();
        result["draft_id"] = id.into();
        result["probation"] = true.into();
    }
    Ok(result)
}

fn transition(
    db: &Connection,
    lease: &mut Lease,
    slot: &str,
    action: &'static str,
    target: Option<u64>,
) -> Result<Value> {
    let item = head(db, lease, slot)?;
    if action == "rollback" {
        ensure!(item.is_some(), "not_mutated");
    }
    let previous = item
        .as_ref()
        .and_then(|v| v["version"].as_u64())
        .unwrap_or_default();
    let target = target.unwrap_or_else(|| {
        item.as_ref()
            .and_then(|v| v["previous_version"].as_u64())
            .unwrap_or_default()
    });
    if previous == target {
        return Ok(
            json!({"ok":true,"already_selected":true,"slot_id":slot,"slot_version":target,"mount_revision":lease.mount_revision}),
        );
    }
    let id = if target == 0 {
        String::new()
    } else {
        db.query_row("SELECT draft_id FROM mutation_version WHERE chat_id=? AND epoch=? AND slot_id=? AND version=? AND status<>'garbage_collected'",
            params![lease.chat_id,lease.epoch,slot,target],|r|r.get(0)).context("unknown_version")?
    };
    let receipt = receipt(
        db,
        &lease.chat_id,
        &id,
        action,
        json!({"slot_id":slot,"from_version":previous,"to_version":target,
        "to_mount_revision":lease.mount_revision+1}),
    )?;
    publish(
        db,
        lease,
        Change {
            slot,
            id: &id,
            action,
            previous,
            target,
            receipt,
        },
    )
}

impl Storage {
    pub(crate) fn checked_overlays(db: &Connection, chat: &str) -> Result<Option<Vec<Value>>> {
        if !db.table_exists(None, "mutation_activation")? {
            return Ok(Some(Vec::new()));
        }
        let mounted = db
            .query_row(
                "SELECT m.epoch,m.mount_revision,COALESCE(a.overlay_revision,0) FROM mounts m
             LEFT JOIN mutation_authority a USING(chat_id) WHERE m.chat_id=?
             ORDER BY m.mount_revision DESC LIMIT 1",
                [chat],
                |row| {
                    Ok((
                        row.get::<_, u64>(0)?,
                        row.get::<_, u64>(1)?,
                        row.get::<_, u64>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((epoch, revision, overlay)) = mounted else {
            return Ok(Some(Vec::new()));
        };
        let (count, active, latest, invalid): (u64, u64, u64, bool) = db.query_row(
            "WITH heads AS (
                SELECT count(*) AS total,sum(active) AS enabled,max(mount_revision) AS latest
                FROM mutation_activation WHERE chat_id=?1 AND epoch=?2 GROUP BY slot_id)
             SELECT COALESCE(sum(total),0),COALESCE(sum(enabled),0),COALESCE(max(latest),0),
                    count(*) FILTER(WHERE enabled<>a.active OR a.active<>(a.version>0))>0
             FROM heads JOIN mutation_activation a ON a.chat_id=?1 AND a.mount_revision=heads.latest",
            params![chat, epoch],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        if invalid || count != overlay || latest > revision {
            return Ok(None);
        }
        if active == 0 {
            return Ok(Some(Vec::new()));
        }
        let lease = current(db, chat, false)?;
        match projections(db, &lease) {
            Ok(rows) => Ok(Some(rows)),
            Err(error) => match error.downcast_ref::<rusqlite::Error>() {
                None
                | Some(
                    rusqlite::Error::InvalidColumnType(..)
                    | rusqlite::Error::IntegralValueOutOfRange(..)
                    | rusqlite::Error::FromSqlConversionFailure(..),
                ) => Ok(None),
                Some(_) => Err(error),
            },
        }
    }

    pub(crate) fn require_valid_overlays(db: &Connection, chat: &str) -> Result<()> {
        ensure!(
            Self::checked_overlays(db, chat)?.is_some(),
            "stale_mutation_overlay: explicit structural rebase required"
        );
        Ok(())
    }

    pub fn overlays(&self, chat: &str, expected_mount: Option<u64>) -> Result<Vec<Value>> {
        self.read(|db| {
            let lease = current(db, chat, false)?;
            ensure!(
                expected_mount.is_none_or(|v| v == lease.mount_revision),
                "mount_conflict: stale category mount"
            );
            projections(db, &lease)
        })
    }

    pub fn active(&self, chat: &str, slot: &str, version: u64, method: &str) -> Result<Value> {
        self.read(|db| {
            super::require_grant(db, chat)?;
            active(db, &current(db, chat, false)?, slot, version, method)
        })
    }

    pub fn active_for(
        &self,
        lease: &Lease,
        slot: &str,
        version: u64,
        method: &str,
    ) -> Result<Value> {
        self.read(|db| {
            guard(db, lease, false)?;
            active(db, lease, slot, version, method)
        })
    }

    pub fn activate(
        &self,
        lease: &Lease,
        id: &str,
        check: impl FnOnce(&[Value]) -> Result<()>,
    ) -> Result<Value> {
        self.write(|db|{
            guard(db,lease,true)?;
            let item=candidate(db,lease,id)?;
            ensure!(item["status"]=="tested","draft_not_activatable");
            ensure!(item["validation"]["ok"]==true&&item["host_test"]["authority"]=="host","validation_failed");
            let slot=required(&item,"slot_id")?;
            let chat=&lease.chat_id;
            let parent=head(db,lease,slot)?;
            let previous=parent.as_ref().and_then(|v|v["version"].as_u64()).unwrap_or_default();
            ensure!(item["parent_slot_id"]==slot && item["parent_slot_version"]==previous,"stale_mutation_target");
            match item["declared_kind"].as_str(){
                Some("create")=>ensure!(parent.is_none(),"slot_already_active"),
                Some("revise")=>{
                    let parent=parent.as_ref().context("revision_parent_changed")?;
                    ensure!(matches!(parent["declared_kind"].as_str(),Some("create"|"revise"))&&item["alias"]==parent["alias"],"revision_parent_changed");
                }
                _=>{}
            }
            retain(db,lease,slot,previous)?;
            let version:u64=db.query_row("SELECT max(
                COALESCE((SELECT max(version) FROM mutation_version WHERE chat_id=?1 AND slot_id=?2),0),
                COALESCE((SELECT max(version) FROM mutation_activation WHERE chat_id=?1 AND slot_id=?2),0))+1",
                [chat,slot],|r|r.get(0))?;
            let heads=method_heads(&item,parent.as_ref())?;
            let content=digest(&json!({"source":item["source_sha256"],"schema":item["schema"],"dependencies":item["dependencies"]}))?;
            db.execute("INSERT INTO mutation_version VALUES(?,?,?,?,?,?,?,?,'probation',?)",
                params![chat,lease.epoch,slot,version,id,previous,content,stable(&heads)?,now()])?;
            let receipt=receipt(db,chat,id,"activated",json!({"draft_id":id,"slot_id":slot,"slot_version":version,
                "previous_slot_version":previous,"from_mount_revision":lease.mount_revision,"to_mount_revision":lease.mount_revision+1,
                "validation_receipt_digest":required(&item["validation"],"receipt_digest")?,
                "host_test_receipt_digest":required(&item["host_test"],"receipt_digest")?}))?;
            let result=publish(db,&mut lease.clone(),Change{slot,id,action:"activate",previous,target:version,receipt})?;
            check(&projections(db,lease)?)?;
            Ok(result)
        })
    }

    pub fn rollback(
        &self,
        lease: &Lease,
        slot: &str,
        target: Option<u64>,
        check: impl FnOnce(&[Value]) -> Result<()>,
    ) -> Result<Value> {
        self.write(|db| {
            guard(db, lease, false)?;
            let result = transition(db, &mut lease.clone(), slot, "rollback", target)?;
            check(&projections(db, lease)?)?;
            Ok(result)
        })
    }

    fn reset_all(db: &Connection, runtime: &mut Lease) -> Result<Value> {
        let mut rows = Vec::new();
        for slot in slots(db, runtime)? {
            rows.push(transition(db, runtime, &slot, "reset", Some(0))?);
        }
        Ok(
            json!({"ok":true,"reset_slots":rows.len(),"results":rows,"mount_revision":runtime.mount_revision,"overlay_revision":runtime.overlay_revision}),
        )
    }

    pub(crate) fn reset_chat(db: &Connection, chat: &str, generation: u64) -> Result<Value> {
        ensure!(!db.is_autocommit(), "mutation reset requires a transaction");
        let mut runtime = current(db, chat, false)?;
        ensure!(
            generation != 0 && runtime.generation <= generation,
            "stale_kernel_generation"
        );
        if runtime.generation != generation {
            db.execute(
                "INSERT INTO mutation_authority(chat_id,generation) VALUES(?1,?2)
                ON CONFLICT(chat_id) DO UPDATE SET generation=excluded.generation",
                params![chat, generation],
            )?;
            runtime.generation = generation;
        }
        let auth = super::authority(db, chat)?;
        if auth["effective_write_enabled"] != true {
            return Ok(
                json!({"ok":true,"preserved":true,"reset_slots":0,"reason":if auth["write_enabled"]==true{"frozen_by_host"}else{"disabled_by_chat"}}),
            );
        }
        Self::reset_all(db, &mut runtime)
    }

    pub fn reset(
        &self,
        lease: &Lease,
        slot: Option<&str>,
        check: impl FnOnce(&[Value]) -> Result<()>,
    ) -> Result<Value> {
        self.write(|db| {
            guard(db, lease, false)?;
            let mut runtime = lease.clone();
            let result = if let Some(slot) = slot {
                transition(db, &mut runtime, slot, "reset", Some(0))?
            } else {
                Self::reset_all(db, &mut runtime)?
            };
            check(&projections(db, &runtime)?)?;
            Ok(result)
        })
    }
}
