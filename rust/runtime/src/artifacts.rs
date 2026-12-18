use crate::execution_store::ExecutionArtifacts;
use anyhow::{anyhow, ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use variant1_kernel_supervisor::bridge::canonicalize;

pub mod files;
#[cfg(test)]
mod retirement_tests;
use files::{regular_or_missing, Directory, Stage};

const PREFIX: &str = "artifact://sha256/";
const DATABASE: &str = "artifact-grants.sqlite3";
const DEFAULT_MEDIA: &str = "application/octet-stream";
const DEFAULT_KIND: &str = "capability_payload";
pub const MANIFEST_SCHEMA: &str = "variant1.artifact-manifest.v1";

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ArtifactMetadata {
    #[serde(rename = "ref")]
    pub artifact_ref: String,
    pub sha256: String,
    pub bytes: u64,
    pub media_type: String,
    pub kind: String,
    pub created_at: f64,
    pub scope: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ArtifactManifest {
    pub schema: &'static str,
    pub scope: String,
    pub items: Vec<ArtifactMetadata>,
    pub count: usize,
    pub has_more: bool,
    pub next_after_ref: String,
    pub total_bytes: u64,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ArtifactExport {
    #[serde(rename = "ref")]
    pub artifact_ref: String,
    pub sha256: String,
    pub bytes: u64,
    pub destination: PathBuf,
    pub verified: bool,
}

#[derive(Default)]
pub struct ExportCancellation(Mutex<bool>);

impl ExportCancellation {
    pub fn cancel(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
    }

    fn publication_guard(&self) -> Result<MutexGuard<'_, bool>> {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(!*guard, "artifact export was cancelled");
        Ok(guard)
    }
}

fn digest_of(artifact_ref: &str) -> Result<&str> {
    artifact_ref
        .strip_prefix(PREFIX)
        .filter(|digest| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
        .context("invalid artifact reference")
}

fn clean_scope(scope: &str) -> Result<&str> {
    let scope = scope.trim();
    if scope.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "artifact scope is required",
        )
        .into());
    }
    Ok(scope)
}

pub(crate) fn canonical(mut value: Value) -> Result<Vec<u8>> {
    canonicalize(&mut value)?;
    Ok(serde_json::to_vec(&value)?)
}

fn transfer(
    mut reader: impl Read,
    mut writer: impl Write,
    limit: u64,
    check: Option<&dyn Fn() -> Result<()>>,
) -> Result<(String, u64)> {
    let mut digest = Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = [0; 64 * 1024];
    loop {
        if let Some(check) = check {
            check()?;
        }
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        ensure!(
            count as u64 <= limit - bytes,
            "artifact exceeds {limit} bytes"
        );
        bytes += count as u64;
        digest.update(&buffer[..count]);
        writer.write_all(&buffer[..count])?;
    }
    Ok((format!("{:x}", digest.finalize()), bytes))
}

impl ArtifactMetadata {
    fn row(row: &Row<'_>, scope: &str) -> rusqlite::Result<Self> {
        Ok(Self {
            artifact_ref: row.get(0)?,
            sha256: row.get(1)?,
            bytes: row.get(2)?,
            media_type: row.get(3)?,
            kind: row.get(4)?,
            created_at: row.get(5)?,
            scope: scope.to_owned(),
        })
    }

    fn check(&self) -> Result<()> {
        ensure!(
            digest_of(&self.artifact_ref)? == self.sha256,
            "artifact metadata digest does not match its reference"
        );
        ensure!(self.created_at.is_finite(), "invalid artifact timestamp");
        Ok(())
    }

    fn require_grant(&self, db: &Connection) -> Result<()> {
        if !self.scope.is_empty()
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM artifact_semantic_grant
             WHERE scope=? AND ref=? AND sha256=? AND bytes=? AND media_type=? AND kind=?)",
                params![
                    self.scope,
                    self.artifact_ref,
                    self.sha256,
                    self.bytes,
                    self.media_type,
                    self.kind
                ],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "artifact grant is no longer active",
            )
            .into());
        }
        Ok(())
    }

    fn verify_to(
        &self,
        file: File,
        writer: impl Write,
        check: Option<&dyn Fn() -> Result<()>>,
    ) -> Result<()> {
        let (digest, bytes) = transfer(file, writer, self.bytes, check)?;
        ensure!(
            bytes == self.bytes && digest == self.sha256,
            "artifact bytes do not match their content-addressed identity"
        );
        Ok(())
    }
}

pub struct ArtifactStore {
    root: Directory,
    db: Mutex<Connection>,
}

impl ArtifactStore {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = Directory::open(root.as_ref(), true)?;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let path = root.path.join(format!("{DATABASE}{suffix}"));
            if regular_or_missing(&path)? {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(
                        path.symlink_metadata()?.nlink() == 1,
                        "shared artifact grant database"
                    );
                }
            }
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let mut db = Connection::open_with_flags(root.path.join(DATABASE), flags)?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;",
        )?;
        Self::migrate_schema(&mut db)?;
        Ok(Self {
            root,
            db: Mutex::new(db),
        })
    }

    fn migrate_schema(db: &mut Connection) -> Result<()> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(include_str!("artifacts/schema.sql"))?;
        tx.commit()?;
        Ok(())
    }

    pub fn verify_upgrade(copy: &mut Connection) -> Result<()> {
        Self::migrate_schema(copy)?;
        ensure!(
            !copy.prepare(
                "SELECT 1 FROM artifact_grant g WHERE NOT EXISTS (
                    SELECT 1 FROM artifact_semantic_grant s
                    WHERE s.scope=g.scope AND s.ref=g.ref AND s.kind=g.kind AND s.media_type=g.media_type
                      AND s.sha256=g.sha256 AND s.bytes=g.bytes)
                 UNION ALL
                 SELECT 1 FROM artifact_semantic_grant s WHERE
                    EXISTS (SELECT 1 FROM artifact_retired_scope r WHERE r.scope=s.scope) OR NOT EXISTS (
                        SELECT 1 FROM artifact_object o
                        WHERE o.ref=s.ref AND o.sha256=s.sha256 AND o.bytes=s.bytes)
                 LIMIT 1"
            )?.exists([])?,
            "inconsistent artifact grants"
        );
        Ok(())
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.db
            .lock()
            .map_err(|_| anyhow!("artifact grants database lock poisoned"))
    }

    pub fn retire_scope(&self, scope: &str) -> Result<usize> {
        ensure!(
            !scope.is_empty() && scope == scope.trim() && !scope.chars().any(char::is_control),
            "invalid artifact retirement scope"
        );
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO artifact_retired_scope(scope,retired_at) VALUES(?,?)",
            params![
                scope,
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64()
            ],
        )?;
        let grants = tx.execute("DELETE FROM artifact_semantic_grant WHERE scope=?", [scope])?;
        tx.execute("DELETE FROM artifact_grant WHERE scope=?", [scope])?;
        tx.commit()?;
        Ok(grants)
    }

    fn check_target(&self, scope: &str) -> Result<()> {
        let scope = scope.trim();
        if !scope.is_empty()
            && self.connection()?.query_row(
                "SELECT EXISTS(SELECT 1 FROM artifact_retired_scope WHERE scope=?)",
                [scope],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Err(
                io::Error::new(io::ErrorKind::PermissionDenied, "artifact scope retired").into(),
            );
        }
        Ok(())
    }

    fn shard(&self, digest: &str, create: bool) -> Result<Directory> {
        self.root
            .child(&digest[..2], create)?
            .child(&digest[2..4], create)
    }

    fn object(&self, metadata: &ArtifactMetadata) -> Result<File> {
        metadata.check()?;
        let file = self
            .shard(&metadata.sha256, false)?
            .read(&metadata.sha256)?;
        ensure!(
            file.metadata()?.len() == metadata.bytes,
            "artifact byte count does not match its metadata"
        );
        Ok(file)
    }

    fn valid_blob(dir: &Directory, digest: &str, bytes: u64) -> Result<bool> {
        let file = match dir.read(digest) {
            Ok(file) => file,
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(false)
            }
            Err(e) => return Err(e),
        };
        if file.metadata()?.len() != bytes {
            return Ok(false);
        }
        let (actual, length) = transfer(file, io::sink(), bytes, None)?;
        Ok(length == bytes && actual == digest)
    }

    fn record(
        &self,
        digest: &str,
        bytes: u64,
        media_type: &str,
        kind: &str,
        scope: &str,
        before_commit: impl FnOnce(&Connection) -> Result<()>,
    ) -> Result<String> {
        let artifact_ref = format!("{PREFIX}{digest}");
        let media_type = if media_type.is_empty() {
            DEFAULT_MEDIA
        } else {
            media_type
        };
        let kind = if kind.is_empty() { DEFAULT_KIND } else { kind };
        let scope = scope.trim();
        let created = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO artifact_object (ref,sha256,bytes,media_type,kind,created_at)
             VALUES (?,?,?,?,?,?)",
            params![artifact_ref, digest, bytes, media_type, kind, created],
        )?;
        let valid: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM artifact_object WHERE ref=? AND sha256=? AND bytes=?)",
            params![artifact_ref, digest, bytes],
            |row| row.get(0),
        )?;
        ensure!(valid, "artifact object metadata conflict");
        if !scope.is_empty() {
            let values = params![
                scope,
                artifact_ref,
                digest,
                bytes,
                media_type,
                kind,
                created
            ];
            tx.execute(
                "INSERT OR IGNORE INTO artifact_grant (scope,ref,sha256,bytes,media_type,kind,created_at)
                 VALUES (?,?,?,?,?,?,?)", values,
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO artifact_semantic_grant (scope,ref,sha256,bytes,media_type,kind,created_at)
                 VALUES (?,?,?,?,?,?,?)", values,
            )?;
            let matches: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM artifact_semantic_grant
                    WHERE scope=? AND ref=? AND sha256=? AND bytes=? AND media_type=? AND kind=?)",
                params![scope, artifact_ref, digest, bytes, media_type, kind],
                |row| row.get(0),
            )?;
            ensure!(matches, "artifact grant metadata conflict");
        }
        before_commit(&tx)?;
        tx.commit()?;
        Ok(artifact_ref)
    }

    pub fn put_bytes(
        &self,
        data: &[u8],
        media_type: &str,
        kind: &str,
        scope: &str,
    ) -> Result<String> {
        self.check_target(scope)?;
        let digest = format!("{:x}", Sha256::digest(data));
        let bytes = data.len() as u64;
        let dir = self.shard(&digest, true)?;
        let pending = if Self::valid_blob(&dir, &digest, bytes)? {
            None
        } else {
            let mut stage = Stage::new(&dir)?;
            stage.writer().write_all(data)?;
            Some(stage)
        };
        self.record(&digest, bytes, media_type, kind, scope, |_| {
            if let Some(stage) = pending {
                stage.publish(&dir, digest.as_ref(), true)?;
            }
            Ok(())
        })
    }

    pub fn put_file(
        &self,
        path: impl AsRef<Path>,
        media_type: &str,
        kind: &str,
        scope: &str,
        max_bytes: u64,
    ) -> Result<String> {
        self.check_target(scope)?;
        let source = std::path::absolute(path)?;
        let parent = Directory::open(
            source
                .parent()
                .context("missing artifact parent directory")?,
            false,
        )?;
        let file = parent.read(source.file_name().context("missing artifact filename")?)?;
        self.put_open_file(file, media_type, kind, scope, max_bytes)
    }

    pub(crate) fn put_open_file(
        &self,
        file: File,
        media_type: &str,
        kind: &str,
        scope: &str,
        max_bytes: u64,
    ) -> Result<String> {
        self.put_checked_file(file, media_type, kind, scope, max_bytes, None)
    }

    pub(crate) fn put_checked_file(
        &self,
        file: File,
        media_type: &str,
        kind: &str,
        scope: &str,
        max_bytes: u64,
        expected: Option<(&str, u64)>,
    ) -> Result<String> {
        self.check_target(scope)?;
        ensure!(
            file.metadata()?.len() <= max_bytes,
            "artifact file exceeds {max_bytes} bytes"
        );
        let staging = self.root.child(".ingest", true)?;
        let mut stage = Stage::new(&staging)?;
        let (digest, bytes) = transfer(file, stage.writer(), max_bytes, None)?;
        if let Some((sha256, len)) = expected {
            ensure!(
                digest == sha256 && bytes == len,
                "artifact does not match approval"
            );
        }
        let dir = self.shard(&digest, true)?;
        let publish = !Self::valid_blob(&dir, &digest, bytes)?;
        self.record(&digest, bytes, media_type, kind, scope, |_| {
            if publish {
                stage.publish(&dir, digest.as_ref(), true)?;
            }
            Ok(())
        })
    }

    pub fn put_text(&self, value: &str, kind: &str, scope: &str) -> Result<String> {
        self.put_bytes(value.as_bytes(), "text/plain; charset=utf-8", kind, scope)
    }

    pub fn put_json(&self, value: &Value, kind: &str, scope: &str) -> Result<String> {
        self.put_bytes(&canonical(value.clone())?, "application/json", kind, scope)
    }

    fn lookup(
        &self,
        artifact_ref: &str,
        scope: Option<&str>,
        semantic: Option<(&str, &str)>,
    ) -> Result<ArtifactMetadata> {
        let digest = digest_of(artifact_ref)?;
        let item = if let Some(scope) = scope {
            let scope = clean_scope(scope)?;
            let (media, kind) = semantic.unzip();
            self.connection()?.query_row(
                "SELECT ref,sha256,bytes,media_type,kind,created_at FROM artifact_semantic_grant
                 WHERE scope=?1 AND ref=?2 AND (?3 IS NULL OR media_type=?3) AND (?4 IS NULL OR kind=?4)
                 ORDER BY created_at DESC,kind DESC,media_type DESC LIMIT 1",
                params![scope,artifact_ref,media,kind], |row| ArtifactMetadata::row(row, scope),
            ).optional()?.ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "artifact is outside this scope's grant"))?
        } else {
            let object = self.connection()?.query_row(
                "SELECT ref,sha256,bytes,media_type,kind,created_at FROM artifact_object WHERE ref=?",
                [artifact_ref], |row| ArtifactMetadata::row(row, ""),
            ).optional()?;
            if let Some(item) = object {
                item
            } else {
                let file = self.shard(digest, false)?.read(digest)?;
                let meta = file.metadata()?;
                let bytes = meta.len();
                let (actual, length) = transfer(file, io::sink(), bytes, None)?;
                ensure!(
                    actual == digest && length == bytes,
                    "artifact identity mismatch"
                );
                self.record(digest, bytes, DEFAULT_MEDIA, DEFAULT_KIND, "", |_| Ok(()))?;
                ArtifactMetadata {
                    artifact_ref: artifact_ref.to_owned(),
                    sha256: digest.to_owned(),
                    bytes,
                    media_type: DEFAULT_MEDIA.to_owned(),
                    kind: DEFAULT_KIND.to_owned(),
                    created_at: meta.modified()?.duration_since(UNIX_EPOCH)?.as_secs_f64(),
                    scope: String::new(),
                }
            }
        };
        item.check()?;
        Ok(item)
    }

    pub fn stat(
        &self,
        artifact_ref: &str,
        scope: Option<&str>,
        verify: bool,
    ) -> Result<ArtifactMetadata> {
        let item = self.lookup(artifact_ref, scope, None)?;
        let file = self.object(&item)?;
        if verify {
            item.verify_to(file, io::sink(), None)?;
        }
        Ok(item)
    }

    pub fn stat_semantic(
        &self,
        artifact_ref: &str,
        scope: &str,
        media_type: &str,
        kind: &str,
    ) -> Result<ArtifactMetadata> {
        let item = self.lookup(artifact_ref, Some(scope), Some((media_type, kind)))?;
        item.verify_to(self.object(&item)?, io::sink(), None)?;
        Ok(item)
    }

    pub fn read_bytes_scoped(&self, artifact_ref: &str, scope: &str) -> Result<Vec<u8>> {
        self.read_bytes_bounded(artifact_ref, scope, u64::MAX)
    }

    pub fn read_bytes_bounded(
        &self,
        artifact_ref: &str,
        scope: &str,
        max_bytes: u64,
    ) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        self.copy_verified(artifact_ref, scope, max_bytes, &mut data, &|| Ok(()))?;
        Ok(data)
    }

    pub(crate) fn copy_verified(
        &self,
        artifact_ref: &str,
        scope: &str,
        max_bytes: u64,
        writer: impl Write,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<ArtifactMetadata> {
        let item = self.lookup(artifact_ref, Some(scope), None)?;
        ensure!(
            item.bytes <= max_bytes,
            "artifact exceeds {max_bytes} bytes"
        );
        item.verify_to(self.object(&item)?, writer, Some(check))?;
        item.require_grant(&*self.connection()?)?;
        Ok(item)
    }

    pub fn grant(
        &self,
        artifact_ref: &str,
        target_scope: &str,
        source_scope: Option<&str>,
    ) -> Result<ArtifactMetadata> {
        let target = clean_scope(target_scope)?;
        self.check_target(target)?;
        let item = self.stat(artifact_ref, source_scope, true)?;
        self.grant_verified(&item, target)
    }

    fn grant_verified(&self, item: &ArtifactMetadata, target: &str) -> Result<ArtifactMetadata> {
        self.record(
            &item.sha256,
            item.bytes,
            &item.media_type,
            &item.kind,
            target,
            |tx| item.require_grant(tx),
        )?;
        self.lookup(
            &item.artifact_ref,
            Some(target),
            Some((&item.media_type, &item.kind)),
        )
    }

    pub fn list_scope(
        &self,
        scope: &str,
        limit: usize,
        kind: &str,
    ) -> Result<Vec<ArtifactMetadata>> {
        let scope = scope.trim();
        if scope.is_empty() {
            return Ok(Vec::new());
        }
        let db = self.connection()?;
        let mut statement = db.prepare(
            "SELECT ref,sha256,bytes,media_type,kind,created_at FROM artifact_semantic_grant
             WHERE scope=?1 AND (?2='' OR kind=?2) ORDER BY created_at DESC,ref ASC LIMIT ?3",
        )?;
        let items = statement
            .query_map(params![scope, kind.trim(), limit.clamp(1, 200)], |row| {
                ArtifactMetadata::row(row, scope)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        items.iter().try_for_each(ArtifactMetadata::check)?;
        Ok(items)
    }

    pub fn manifest(
        &self,
        scope: &str,
        limit: usize,
        after_ref: &str,
        verify: bool,
    ) -> Result<ArtifactManifest> {
        let scope = clean_scope(scope)?;
        let cursor = after_ref.trim();
        if !cursor.is_empty() {
            digest_of(cursor)?;
        }
        let limit = limit.clamp(1, 500);
        let mut items = {
            let db = self.connection()?;
            let mut statement = db.prepare(
                "SELECT ref,sha256,bytes,media_type,kind,created_at FROM (
                    SELECT ref,sha256,bytes,media_type,kind,created_at,
                        ROW_NUMBER() OVER (PARTITION BY ref ORDER BY created_at DESC,kind DESC,media_type DESC) AS rank
                    FROM artifact_semantic_grant WHERE scope=? AND ref>?
                 ) WHERE rank=1 ORDER BY ref LIMIT ?",
            )?;
            let rows = statement.query_map(params![scope, cursor, limit + 1], |row| {
                ArtifactMetadata::row(row, scope)
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let has_more = items.len() > limit;
        items.truncate(limit);
        let mut total_bytes = 0u64;
        for item in &items {
            item.check()?;
            total_bytes = total_bytes
                .checked_add(item.bytes)
                .context("artifact manifest byte count overflow")?;
            if verify {
                item.verify_to(self.object(item)?, io::sink(), None)?;
            }
        }
        let next_after_ref = if has_more {
            items[limit - 1].artifact_ref.clone()
        } else {
            String::new()
        };
        let payload = canonical(json!({
            "schema": MANIFEST_SCHEMA, "scope": scope, "items": items,
            "has_more": has_more, "next_after_ref": next_after_ref,
        }))?;
        Ok(ArtifactManifest {
            schema: MANIFEST_SCHEMA,
            scope: scope.to_owned(),
            count: items.len(),
            items,
            has_more,
            next_after_ref,
            total_bytes,
            digest: format!("{:x}", Sha256::digest(payload)),
        })
    }

    pub fn export_to(
        &self,
        artifact_ref: &str,
        scope: &str,
        destination: impl AsRef<Path>,
        overwrite: bool,
    ) -> Result<ArtifactExport> {
        self.export_cancellable(
            artifact_ref,
            scope,
            destination,
            overwrite,
            &ExportCancellation::default(),
        )
    }

    pub fn export_cancellable(
        &self,
        artifact_ref: &str,
        scope: &str,
        destination: impl AsRef<Path>,
        overwrite: bool,
        cancellation: &ExportCancellation,
    ) -> Result<ArtifactExport> {
        self.export_checked(
            artifact_ref,
            scope,
            destination.as_ref(),
            overwrite,
            &|| cancellation.publication_guard().map(drop),
            &|| cancellation.publication_guard(),
        )
    }

    pub(crate) fn export_checked<G>(
        &self,
        artifact_ref: &str,
        scope: &str,
        destination: &Path,
        overwrite: bool,
        check: &dyn Fn() -> Result<()>,
        guard: &dyn Fn() -> Result<G>,
    ) -> Result<ArtifactExport> {
        check()?;
        let item = self.lookup(artifact_ref, Some(scope), None)?;
        let file = self.object(&item)?;
        let target = std::path::absolute(destination)?;
        let parent = Directory::open(target.parent().context("missing export directory")?, true)?;
        let name = target.file_name().context("missing export filename")?;
        let destination = parent.path.join(name);
        ensure!(
            !destination.starts_with(&self.root.path),
            "cannot export over artifact storage"
        );
        if regular_or_missing(&destination)? && !overwrite {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
        }
        let mut stage = Stage::new(&parent)?;
        item.verify_to(file, stage.writer(), Some(check))?;
        let _guard = guard()?;
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        item.require_grant(&tx)?;
        stage.publish(&parent, name, overwrite)?;
        tx.commit()?;
        Ok(ArtifactExport {
            artifact_ref: item.artifact_ref,
            sha256: item.sha256,
            bytes: item.bytes,
            destination,
            verified: true,
        })
    }
}

impl ExecutionArtifacts for ArtifactStore {
    fn put_bytes(&self, data: &[u8], media_type: &str, kind: &str, scope: &str) -> Result<String> {
        Self::put_bytes(self, data, media_type, kind, scope)
    }

    fn read_bytes_scoped(&self, artifact_ref: &str, scope: &str) -> Result<Vec<u8>> {
        Self::read_bytes_scoped(self, artifact_ref, scope)
    }
}
