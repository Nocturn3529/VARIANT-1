use super::*;
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};

struct Record {
    revision: u64,
    capsule: String,
    pointer: String,
    previous: String,
    tag: Vec<u8>,
}

fn authenticate(db: &Connection, document: &Value) -> Result<Hmac<Sha256>> {
    let secret: Vec<u8> = db.query_row(
        "SELECT secret FROM kernel_capsule_authority WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    ensure!(secret.len() == 32, "capsule_lineage_key_invalid");
    let mut mac = Hmac::<Sha256>::new_from_slice(&secret)
        .map_err(|_| anyhow::anyhow!("capsule_lineage_key_invalid"))?;
    mac.update(&canonical(document.clone())?);
    Ok(mac)
}

impl Record {
    fn mac(&self, db: &Connection, chat: &str) -> Result<Hmac<Sha256>> {
        authenticate(
            db,
            &json!([
                "variant1.kernel-capsule-lineage.v1",
                chat,
                self.revision,
                self.capsule,
                self.pointer,
                self.previous
            ]),
        )
    }
}

fn record(db: &Connection, chat: &str, first_use: Option<&str>) -> Result<Option<Record>> {
    let read = |row: &rusqlite::Row<'_>| {
        Ok(Record {
            revision: row.get(0)?,
            capsule: row.get(1)?,
            pointer: row.get(2)?,
            previous: row.get(3)?,
            tag: row.get(4)?,
        })
    };
    let found = if let Some(reference) = first_use {
        db.query_row(
            "SELECT revision,capsule_ref,pointer_ref,previous_pointer,mac
             FROM kernel_capsule_lineage WHERE chat_id=?1 AND capsule_ref=?2 ORDER BY revision LIMIT 1",
             params![chat,reference], read)
    } else {
        db.query_row(
            "SELECT revision,capsule_ref,pointer_ref,previous_pointer,mac
             FROM kernel_capsule_lineage WHERE chat_id=?1 ORDER BY revision DESC LIMIT 1",
            [chat], read)
    }.optional()?;
    if let Some(row) = &found {
        row.mac(db, chat)?
            .verify_slice(&row.tag)
            .map_err(|_| anyhow::anyhow!("capsule_lineage_invalid"))?;
        if row.revision > 1 {
            let predecessor: String = db.query_row(
                "SELECT pointer_ref FROM kernel_capsule_lineage WHERE chat_id=? AND revision=?",
                params![chat, row.revision - 1],
                |r| r.get(0),
            )?;
            ensure!(predecessor == row.previous, "capsule_lineage_invalid");
        }
    }
    Ok(found)
}

fn has_table(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
        [name],
        |row| row.get(0),
    )?)
}

fn generation(db: &Connection, ctx: &CapsuleContext) -> Result<()> {
    crate::kernel::tombstone::guard_capsule(db, &ctx.chat_id)?;
    if has_table(db, "kernel_generation_watermark")? {
        let current: Option<u64> = db
            .query_row(
                "SELECT generation FROM kernel_generation_watermark WHERE chat_id=?",
                [&ctx.chat_id],
                |row| row.get(0),
            )
            .optional()?;
        ensure!(
            current.is_none_or(|v| v == ctx.generation),
            "kernel_identity_stale"
        );
    }
    Ok(())
}

pub(super) fn cursor(db: &Connection, chat: &str) -> Result<Value> {
    if !has_table(db, "kernel_cell_ledger")? {
        return Ok(Value::Null);
    }
    let item=db.query_row(
        "SELECT sequence,execution_id FROM kernel_cell_ledger WHERE chat_id=? ORDER BY sequence DESC LIMIT 1",
        [chat],
        |row| {
            let sequence:u64=row.get(0)?;
            let execution_id:String=row.get(1)?;
            Ok(json!({"sequence":sequence,"execution_id":execution_id}))
        },
    ).optional()?;
    Ok(item.unwrap_or_default())
}

impl CapsuleStore<'_> {
    pub(super) fn initialize(&self) -> Result<()> {
        let db = self.connection()?;
        db.execute_batch(include_str!("lineage.sql"))?;
        let established: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM kernel_capsule_authority)",
            [],
            |r| r.get(0),
        )?;
        if !established {
            let rows: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM kernel_capsule_lineage)",
                [],
                |r| r.get(0),
            )?;
            ensure!(!rows, "capsule_lineage_key_missing");
            db.execute(
                "INSERT INTO kernel_capsule_authority(singleton,secret,established) VALUES (1,?,?)",
                params![random::<32>()?.as_slice(), now()?],
            )?;
        }
        Ok(())
    }

    pub(super) fn cursor(&self, ctx: &CapsuleContext) -> Result<Value> {
        let db = self.connection()?;
        generation(&db, ctx)?;
        cursor(&db, &ctx.chat_id)
    }

    pub(super) fn legacy_pointer(&self, db: &Connection, chat: &str) -> Result<Option<String>> {
        let established: f64 = db.query_row(
            "SELECT established FROM kernel_capsule_authority WHERE singleton=1",
            [],
            |row| row.get(0),
        )?;
        Ok(self
            .artifacts
            .list_scope(chat, 200, POINTER_ROLE)?
            .into_iter()
            .find(|item| item.created_at <= established)
            .map(|item| item.artifact_ref))
    }

    fn read_pointer(&self, chat: &str, pointer: &str, latest: Option<&Record>) -> Result<Value> {
        let mut data = self.read_json(chat, pointer, POINTER_ROLE, 64 * 1024)?;
        ensure!(
            data["schema"] == POINTER
                && data["runtime_chat_id"] == chat
                && data["recorded_at"]
                    .as_f64()
                    .is_some_and(|n| n.is_finite() && n > 0.0),
            "capsule_pointer_invalid"
        );
        if let Some(row) = latest {
            ensure!(
                data["capsule_ref"] == row.capsule,
                "capsule_lineage_invalid"
            );
            let signature = STANDARD.decode(required(&data, "hmac_sha256")?)?;
            data.as_object_mut()
                .context("capsule_pointer_invalid")?
                .remove("hmac_sha256");
            let db = self.connection()?;
            authenticate(&db, &data)?
                .verify_slice(&signature)
                .map_err(|_| anyhow::anyhow!("capsule_pointer_invalid"))?;
        } else {
            ensure!(data.get("hmac_sha256").is_none(), "capsule_lineage_missing");
        }
        Ok(data)
    }

    pub(super) fn native_capture(&self, chat: &str, manifest: &Value) -> Result<bool> {
        let reference = required(manifest, "artifact_ref")?;
        let Some(row) = record(&*self.connection()?, chat, Some(reference))? else {
            return Ok(false);
        };
        let pointer = self.read_pointer(chat, &row.pointer, Some(&row))?;
        Ok(
            pointer["origin_runtime_chat_id"] == manifest["runtime_chat_id"]
                && pointer["kernel_generation"] == manifest["kernel_generation"]
                && pointer["capsule_id"] == manifest["capsule_id"]
                && (pointer["reason"] == "capture"
                    || (pointer["reason"] == "restore" && manifest["runtime_chat_id"] != chat)),
        )
    }

    pub(super) fn head(&self, chat: &str) -> Result<Option<Head>> {
        scope(chat)?;
        let (latest, pointer) = {
            let db = self.connection()?;
            let latest = record(&db, chat, None)?;
            let pointer = if let Some(row) = &latest {
                row.pointer.clone()
            } else if let Some(item) = self.legacy_pointer(&db, chat)? {
                item
            } else {
                return Ok(None);
            };
            (latest, pointer)
        };
        let legacy = latest.is_none();
        let data = self.read_pointer(chat, &pointer, latest.as_ref())?;
        let saved = self.load(chat, required(&data, "capsule_ref")?, legacy)?;
        let manifest = &saved.manifest;
        ensure!(
            data["origin_runtime_chat_id"] == manifest["runtime_chat_id"]
                && data["capsule_id"] == manifest["capsule_id"]
                && data["kernel_generation"] == manifest["kernel_generation"],
            "capsule_pointer_invalid"
        );
        Ok(Some(Head { pointer, saved }))
    }

    pub(super) fn publish(
        &self,
        ctx: &CapsuleContext,
        manifest: &Value,
        reason: &str,
        previous: Option<&str>,
    ) -> Result<String> {
        let chat = &ctx.chat_id;
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        generation(&tx, ctx)?;
        if reason == "capture" {
            ensure!(
                cursor(&tx, chat)? == manifest["cell_cursor"],
                "capsule_capture_stale"
            );
        }
        let current = record(&tx, chat, None)?;
        let revision = if let Some(row) = current {
            ensure!(
                Some(row.pointer.as_str()) == previous,
                "capsule_lineage_stale"
            );
            row.revision
                .checked_add(1)
                .context("capsule_lineage_invalid")?
        } else {
            let actual = self.legacy_pointer(&tx, chat)?;
            ensure!(actual.as_deref() == previous, "capsule_lineage_stale");
            1
        };
        let mut pointer = json!({
            "schema":POINTER,"runtime_chat_id":chat,"origin_runtime_chat_id":manifest["runtime_chat_id"],
            "capsule_ref":manifest["artifact_ref"],"capsule_id":manifest["capsule_id"],
            "kernel_generation":manifest["kernel_generation"],"reason":reason,"recorded_at":now()?
        });
        pointer["hmac_sha256"] = STANDARD
            .encode(authenticate(&tx, &pointer)?.finalize().into_bytes())
            .into();
        ensure!(
            canonical(pointer.clone())?.len() <= 64 * 1024,
            "capsule_pointer_too_large"
        );
        let reference = self.artifacts.put_json(&pointer, POINTER_ROLE, chat)?;
        let row = Record {
            revision,
            capsule: required(manifest, "artifact_ref")?.to_owned(),
            pointer: reference,
            previous: previous.unwrap_or_default().to_owned(),
            tag: vec![],
        };
        let tag = row.mac(&tx, chat)?.finalize().into_bytes();
        tx.execute("INSERT INTO kernel_capsule_lineage(chat_id,revision,capsule_ref,pointer_ref,previous_pointer,mac) VALUES (?,?,?,?,?,?)",
            params![chat,revision,row.capsule,row.pointer,row.previous,&tag[..]])?;
        tx.commit()?;
        Ok(row.pointer)
    }
}
