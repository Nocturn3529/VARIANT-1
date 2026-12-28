use super::{
    catalog, digest,
    manifest::{permits, project, public_manifest, Manifest},
    sha,
    source::{check, Snapshot},
    Extensions,
};
use crate::artifacts::canonical;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use semver::Version;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub(super) fn stable(value: &Value) -> Result<String> {
    Ok(String::from_utf8(canonical(value.clone())?)?)
}

pub(super) fn event(
    db: &Connection,
    kind: &str,
    id: &str,
    hash: &str,
    payload: Value,
) -> Result<()> {
    db.execute("INSERT INTO extension_event_v2(event_type,package_id,package_digest,payload_json,created_at) VALUES(?,?,?,?,?)",
        params![kind,id,hash,stable(&payload)?,now()])?;
    Ok(())
}

fn contributions(db: &Connection, hash: &str) -> Result<Vec<Value>> {
    let mut stmt=db.prepare("SELECT kind,contribution_id,descriptor_json,descriptor_digest FROM extension_contribution_v2 WHERE package_digest=? ORDER BY kind,contribution_id")?;
    let mut cursor = stmt.query([hash])?;
    let mut result = Vec::new();
    while let Some(row) = cursor.next()? {
        let descriptor: Value = serde_json::from_str(&row.get::<_, String>(2)?)?;
        let stored = row.get::<_, String>(3)?;
        ensure!(
            digest(&descriptor)? == stored,
            "extension descriptor digest changed"
        );
        result.push(json!({"kind":row.get::<_,String>(0)?,"id":row.get::<_,String>(1)?,"descriptor":descriptor,"descriptor_digest":stored}));
    }
    project(&mut result);
    Ok(result)
}

fn public_worker(mut worker: Value) -> Value {
    if let Some(build) = worker.get_mut("build") {
        *build = match build["mode"].as_str() {
            Some("isolated_target") => {
                json!({"mode":"isolated_target","command":["python","-m","pip","install","--target","<isolated>"],"stdout":""})
            }
            Some("source_only") if build.get("command").is_some() => {
                json!({"mode":"source_only","command":[],"stdout":""})
            }
            Some("source_only") => json!({"mode":"source_only"}),
            _ => json!({}),
        };
    }
    worker
}

pub(super) fn revision(db: &Connection) -> Result<String> {
    let mut stmt = db.prepare(
        "SELECT package_digest,kind,contribution_id,descriptor_digest
        FROM extension_activation_v2 JOIN extension_contribution_v2 USING(package_digest)
        ORDER BY package_digest,kind,contribution_id",
    )?;
    let mut rows = stmt.query([])?;
    let mut owners = BTreeSet::new();
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let kind = row.get::<_, String>(1)?;
        let id = row.get::<_, String>(2)?;
        ensure!(
            owners.insert((kind.clone(), id.clone())),
            "active contribution collision: {kind}/{id}"
        );
        items.push(json!({"package_digest":row.get::<_,String>(0)?,"kind":kind,"id":id,"digest":row.get::<_,String>(3)?}));
    }
    let revision = digest(&Value::Array(items))?;
    db.execute(
        "INSERT INTO extension_catalog_pointer_v2 VALUES(1,?,?)
         ON CONFLICT(singleton) DO UPDATE SET catalog_revision=excluded.catalog_revision,updated_at=excluded.updated_at",
        params![revision, now()],
    )?;
    Ok(revision)
}

pub(super) fn deactivate(db: &Connection, id: &str, preserve_pins: bool) -> Result<bool> {
    let hash: Option<String> = db
        .query_row(
            "SELECT package_digest FROM extension_activation_v2 WHERE package_id=?",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    if !preserve_pins {
        db.execute("DELETE FROM extension_pin_v2 WHERE package_id=?", [id])?;
    }
    let Some(hash) = hash else { return Ok(false) };
    db.execute(
        "DELETE FROM extension_activation_v2 WHERE package_id=?",
        [id],
    )?;
    let revision = revision(db)?;
    event(
        db,
        "package.deactivated",
        id,
        &hash,
        json!({"catalog_revision":revision}),
    )?;
    Ok(true)
}

pub(super) fn activate(db: &Connection, id: &str, hash: &str) -> Result<String> {
    db.query_row("SELECT 1 FROM extension_package_v2 WHERE package_id=? AND package_digest=? AND status='ready'",params![id,hash],|_|Ok(()))
        .context("package revision is unavailable")?;
    db.execute("INSERT INTO extension_activation_v2 VALUES(?,?,'','',?)
        ON CONFLICT(package_id) DO UPDATE SET predecessor_digest=CASE WHEN package_digest!=excluded.package_digest THEN package_digest ELSE predecessor_digest END,
        package_digest=excluded.package_digest,activated_at=excluded.activated_at",params![id,hash,now()])?;
    validate_dependencies(db)?;
    let revision = revision(db)?;
    db.execute(
        "UPDATE extension_activation_v2 SET catalog_revision=? WHERE package_id=?",
        params![revision, id],
    )?;
    Ok(revision)
}

pub(super) fn validate_dependencies(db: &Connection) -> Result<()> {
    let mut stmt=db.prepare("SELECT package_id,version,manifest_json FROM extension_activation_v2 JOIN extension_package_v2 USING(package_id,package_digest)")?;
    let mut rows = stmt.query([])?;
    let mut versions = BTreeMap::new();
    let mut dependencies = Vec::new();
    while let Some(row) = rows.next()? {
        let package = row.get::<_, String>(0)?;
        versions.insert(package.clone(), Version::parse(&row.get::<_, String>(1)?)?);
        let manifest: Value = serde_json::from_str(&row.get::<_, String>(2)?)?;
        if let Some(deps) = manifest["dependencies"]["plugins"].as_object() {
            for (key, expr) in deps {
                dependencies.push((
                    package.clone(),
                    key.clone(),
                    expr.as_str()
                        .context("invalid dependency range")?
                        .to_owned(),
                ));
            }
        }
    }
    for (package, key, expr) in dependencies {
        ensure!(
            versions
                .get(&key)
                .map(|v| permits(v, &expr))
                .transpose()?
                .unwrap_or(false),
            "unsatisfied plugin dependency for {package}: {key} {expr}"
        );
    }
    Ok(())
}

impl Extensions {
    pub(super) fn transaction<T>(&self, write: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut db = catalog::connect(&self.root, true)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(revision) = &self.reviewed_revision else {
            let value = write(&tx)?;
            tx.commit()?;
            return Ok(value);
        };
        let mut expected = revision
            .lock()
            .map_err(|_| anyhow::anyhow!("plugin review unavailable"))?;
        ensure!(
            *expected == super::review::current_revision(&tx)?,
            "plugin catalog changed"
        );
        let value = write(&tx)?;
        // A rescan may install several packages. Advance its comparison only
        // to the snapshot produced by this write under the same SQLite lock.
        let next = super::review::current_revision(&tx)?;
        tx.commit()?;
        *expected = next;
        Ok(value)
    }

    pub fn inspect(&self, id: &str, version: &str, hash: &str) -> Result<Value> {
        let db = catalog::connect(&self.root, false)?;
        let mut stmt=db.prepare("SELECT p.package_id,p.name,p.version,p.package_digest,p.status,a.package_digest IS NOT NULL,
            coalesce((SELECT catalog_revision FROM extension_catalog_pointer_v2 WHERE singleton=1),''),
            p.manifest_json,p.source_path,p.environment_path,p.worker_json
            FROM extension_package_v2 p LEFT JOIN extension_activation_v2 a ON a.package_digest=p.package_digest
            WHERE p.package_id=?1 AND (?2='' OR p.package_digest=?2) AND (?2!='' OR ?3='' OR p.version=?3)
            ORDER BY (a.package_digest IS NOT NULL) DESC,p.installed_at DESC,p.version DESC LIMIT 1")?;
        let mut rows = stmt.query(params![id, hash, version])?;
        let row = rows.next()?.context("unknown extension package")?;
        let text = |i: usize| row.get::<_, String>(i);
        let hash = text(3)?;
        Ok(
            json!({"schema":"variant1.extension-package.v2","package_id":text(0)?,"name":text(1)?,
            "version":text(2)?,"package_digest":hash,"status":text(4)?,"active":row.get::<_,bool>(5)?,
            "catalog_revision":text(6)?,"manifest":public_manifest(serde_json::from_str(&text(7)?)?),
            "source_path":text(8)?,"environment_path":text(9)?,
            "worker":public_worker(serde_json::from_str(&text(10)?)?),"immutable":true,
            "contributions":contributions(&db,&hash)?}),
        )
    }

    pub fn activate(&self, id: &str, version: &str, hash: &str) -> Result<Value> {
        let selected=self.transaction(|db|{
            let selected:String=db.query_row("SELECT package_digest FROM extension_package_v2
              WHERE package_id=?1 AND status='ready' AND (?2='' OR package_digest=?2) AND (?2!='' OR ?3='' OR version=?3)
              ORDER BY installed_at DESC,version DESC LIMIT 1",params![id,hash,version],|r|r.get(0))
                .context("package revision is unavailable")?;
            let revision=activate(db,id,&selected)?;
            event(db,"package.activated",id,&selected,json!({"catalog_revision":revision}))?;
            Ok(selected)
        })?;
        self.inspect(id, "", &selected)
    }

    pub fn deactivate(&self, id: &str, preserve_pins: bool) -> Result<bool> {
        self.transaction(|db| deactivate(db, id, preserve_pins))
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<Value> {
        if enabled {
            Ok(json!({"package_id":id,"active":true,"detail":self.activate(id,"","")?}))
        } else {
            Ok(json!({"package_id":id,"active":false,"changed":self.deactivate(id,false)?}))
        }
    }

    fn target(db: &Connection, id: &str, version: &str, rollback: bool) -> Result<String> {
        let current:Option<(String,String)> = db.query_row(
            "SELECT package_digest,predecessor_digest FROM extension_activation_v2 WHERE package_id=?",
            [id], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        if rollback {
            ensure!(current.is_some(), "package is not active");
        }
        if !version.is_empty() {
            return db.query_row("SELECT package_digest FROM extension_package_v2 WHERE package_id=? AND version=? AND status='ready'",
                [id,version], |r|r.get(0)).context("package version is unavailable");
        }
        current
            .map(|(active, prior)| if rollback { prior } else { active })
            .filter(|v| !v.is_empty())
            .context("package revision unavailable")
    }

    pub fn target_identity(
        &self,
        id: &str,
        version: &str,
        rollback: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let db = catalog::connect(&self.root, false)?;
        let hash = Self::target(&db, id, version, rollback)?;
        self.verify_installed(&db, id, &hash, cancelled)?;
        let version: String = db.query_row(
            "SELECT version FROM extension_package_v2 WHERE package_id=? AND package_digest=?",
            [id, &hash],
            |r| r.get(0),
        )?;
        Ok(json!({"package_id":id, "version":version, "package_digest":hash}))
    }

    pub fn rollback(&self, id: &str, version: &str, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        self.rollback_checked(id, version, None, cancelled)
    }

    pub fn rollback_checked(
        &self,
        id: &str,
        version: &str,
        expected: Option<&str>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let hash = self.transaction(|db| {
            check(cancelled)?;
            let hash = Self::target(db, id, version, true)?;
            ensure!(
                expected.is_none_or(|digest| digest == hash),
                "rollback target changed since approval"
            );
            self.verify_installed(db, id, &hash, cancelled)?;
            let revision = activate(db, id, &hash)?;
            event(
                db,
                "package.rolled_back",
                id,
                &hash,
                json!({"catalog_revision":revision}),
            )?;
            check(cancelled)?;
            Ok(hash)
        })?;
        self.inspect(id, "", &hash)
    }

    pub fn pin(&self, chat: &str, id: &str, version: &str) -> Result<Value> {
        self.pin_checked(chat, id, version, None, &|| false)
    }

    pub fn pin_checked(
        &self,
        chat: &str,
        id: &str,
        version: &str,
        expected: Option<&str>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        ensure!(!chat.trim().is_empty(), "extension pin requires chat_id");
        self.transaction(|db|{
            catalog::check_chat(db, chat)?;
            let hash = Self::target(db, id, version, false)?;
            ensure!(expected.is_none_or(|digest| digest == hash), "pin target changed since approval");
            self.verify_installed(db, id, &hash, cancelled)?;
            let revision=sha(format!("{id}:{hash}").as_bytes());
            db.execute("INSERT OR REPLACE INTO extension_pin_v2 VALUES(?,?,?,?,?)",params![chat,id,hash,revision,now()])?;
            check(cancelled)?;
            Ok(json!({"chat_id":chat,"package_id":id,"package_digest":hash,"catalog_revision":revision}))
        })
    }

    pub(super) fn dev_path(&self, id: &str, chat: &str) -> Result<Option<(PathBuf, String)>> {
        if chat.is_empty() {
            return Ok(None);
        }
        let db = catalog::connect(&self.root, false)?;
        catalog::check_chat(&db, chat)?;
        Ok(db.query_row("SELECT source_path,source_digest FROM extension_dev_mount_v2 WHERE chat_id=? AND package_id=?",
            [chat,id], |r|Ok((PathBuf::from(r.get::<_,String>(0)?),r.get(1)?))).optional()?)
    }

    pub fn list_contributions(&self, id: &str, chat: &str) -> Result<Vec<Value>> {
        if let Some((root, hash)) = self.dev_path(id, chat)? {
            let snapshot = Snapshot::read(&root, &|| false)?;
            ensure!(
                snapshot.digest == hash,
                "developer mount changed; validate and mount it again"
            );
            let manifest = Manifest::read(&root, &snapshot)?;
            let mut rows = manifest.contributions;
            project(&mut rows);
            for row in &mut rows {
                row["package_digest"] = format!("dev:{hash}").into();
                row["development"] = true.into();
            }
            return Ok(rows);
        }
        let db = catalog::connect(&self.root, false)?;
        catalog::check_chat(&db, chat)?;
        let hash:Option<String>=db.query_row("SELECT COALESCE(
            (SELECT package_digest FROM extension_pin_v2 WHERE ?1<>'' AND chat_id=?1 AND package_id=?2),
            (SELECT package_digest FROM extension_activation_v2 WHERE package_id=?2))", [chat,id],|r|r.get(0))?;
        let Some(hash) = hash else {
            return Ok(Vec::new());
        };
        let mut rows = contributions(&db, &hash)?;
        for item in &mut rows {
            item["package_digest"] = hash.clone().into();
        }
        Ok(rows)
    }

    pub fn read_resource(
        &self,
        id: &str,
        contribution: &str,
        resource: &str,
        chat: &str,
    ) -> Result<Value> {
        let mut row = self
            .list_contributions(id, chat)?
            .into_iter()
            .find(|item| item["kind"] == "skills" && item["id"] == contribution)
            .context("unknown skill contribution")?;
        row["package_id"] = id.into();
        if row["development"] == true {
            let (source, hash) = self
                .dev_path(id, chat)?
                .context("developer mount is unavailable")?;
            ensure!(
                row["package_digest"] == format!("dev:{hash}"),
                "developer mount changed"
            );
            catalog::read_resource(&source, &row, resource)
        } else {
            catalog::resource(&self.root, &row, resource)
        }
    }
}
