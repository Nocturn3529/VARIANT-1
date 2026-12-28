use super::disk::{backup, create, inspect, publish, remove, stage};
use super::patch::{check_cancelled, Target};
use super::{error, hash, missing, name, response, Directory, Signature};
use crate::artifacts::files::Stage;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

const SCHEMA: &str = "variant1.file-patch-rollback-wal.v3";
const LEGACY: &[&str] = &[
    "variant1.file-patch-rollback-wal.v2",
    "variant1.file-patch-transaction.v1",
];

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Entry {
    path: PathBuf,
    candidate: PathBuf,
    backup: PathBuf,
    deleted: PathBuf,
    original_exists: bool,
    original_sha256: String,
    published_signature: Option<Signature>,
    published_sha256: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Wal {
    schema: String,
    role: String,
    transaction_id: String,
    broker_operation: Value,
    state: String,
    applied_count: usize,
    made_dirs: BTreeSet<PathBuf>,
    operations: Vec<Entry>,
    cwd: PathBuf,
    reply: Value,
}

fn nonce() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("patch staging nonce failed: {e}"))?;
    Ok(super::hex(&bytes))
}

fn is_hex(value: &str, size: usize) -> bool {
    value.len() == size && value.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
}

fn operation_id(operation: &Value) -> Result<&str> {
    let id = operation["operation_id"]
        .as_str()
        .context("patch dispatch ID is missing")?;
    ensure!(
        id.strip_prefix("capop_").is_some_and(|s| is_hex(s, 64)),
        "invalid patch dispatch ID"
    );
    Ok(id)
}

fn transaction_id(operation: &Value) -> Result<String> {
    let id = operation_id(operation)?;
    let request = operation["request_fingerprint"]
        .as_str()
        .context("missing patch fingerprint")?;
    ensure!(is_hex(request, 64), "invalid patch fingerprint");
    Ok(format!(
        "patch_{}",
        hash(format!("{id}\0{request}").as_bytes())
    ))
}

pub(crate) fn committed_receipt(root: &Path, cwd: &Path, metadata: &Value) -> Result<bool> {
    use std::io::Read;
    let operation = &metadata["broker_operation"];
    let transaction = transaction_id(operation)?;
    let id = operation_id(operation)?;
    let receipts = Directory::open(root, false)?.child("receipts", false)?;
    let file = receipts.read(format!("{id}.receipt"))?;
    const LIMIT: u64 = 512 * 1024;
    ensure!(file.metadata()?.len() <= LIMIT, "oversized receipt");
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "oversized receipt");
    let record: Value = serde_json::from_slice(&bytes)?;
    Ok(record["schema"] == "variant1.file-patch-receipt.v1"
        && record["state"] == "committed"
        && record["cwd"].as_str().map(Path::new) == Some(cwd)
        && record["broker_operation"] == *operation
        && metadata["transaction_id"] == transaction
        && record["reply"]["receipt_metadata"] == *metadata)
}

fn save(dir: &Directory, filename: &str, value: &impl Serialize) -> Result<()> {
    let mut temp = Stage::new(dir)?;
    serde_json::to_writer(temp.writer(), value)?;
    temp.publish(dir, filename.as_ref(), true)
}

impl Wal {
    fn new(cwd: &Path, operation: &Value, targets: &[Target], mut reply: Value) -> Result<Self> {
        let transaction_id = transaction_id(operation)?;
        reply["receipt_metadata"]["transaction_id"] = transaction_id.clone().into();
        let mut wal = Self {
            schema: SCHEMA.into(),
            role: "internal_rollback_wal".into(),
            transaction_id,
            state: "preparing".into(),
            broker_operation: operation.clone(),
            cwd: cwd.to_owned(),
            reply,
            ..Self::default()
        };
        let stage_id = nonce()?;
        for (index, target) in targets.iter().enumerate() {
            target.check("preparing")?;
            let parent = target.path.parent().context("patch has no parent")?;
            for path in parent.ancestors() {
                if path.try_exists()? {
                    break;
                }
                wal.made_dirs.insert(path.to_owned());
            }
            let sibling = |condition: bool, field: &str| {
                if condition {
                    parent.join(format!(".variant1-patch-{stage_id}-{index}.{field}"))
                } else {
                    PathBuf::new()
                }
            };
            wal.operations.push(Entry {
                path: target.path.clone(),
                candidate: sibling(target.exists, "candidate"),
                backup: sibling(target.exists && target.original.0, "backup"),
                deleted: sibling(!target.exists && target.original.0, "deleted"),
                original_exists: target.original.0,
                original_sha256: target.digest.clone(),
                ..Entry::default()
            });
        }
        Ok(wal)
    }

    fn validate(&self, path: &Path) -> Result<()> {
        ensure!(
            self.schema == SCHEMA || LEGACY.contains(&self.schema.as_str()),
            "unknown patch journal"
        );
        ensure!(
            path.file_stem().and_then(|p| p.to_str()) == Some(&self.transaction_id),
            "mismatched patch identity"
        );
        if self.broker_operation.get("operation_id").is_some() {
            ensure!(
                transaction_id(&self.broker_operation)? == self.transaction_id,
                "mismatched patch dispatch"
            );
        }
        if self.schema != SCHEMA {
            ensure!(
                matches!(self.state.as_str(), "preparing" | "committed"),
                "legacy patch requires manual recovery"
            );
        }
        ensure!(
            (1..=50).contains(&self.operations.len()),
            "invalid patch operation count"
        );
        let mut nonce = if self.schema == SCHEMA {
            None
        } else {
            Some(self.transaction_id.as_str())
        };
        for (index, op) in self.operations.iter().enumerate() {
            ensure!(
                op.path.is_absolute()
                    && !op
                        .path
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir)),
                "invalid patch destination"
            );
            for (field, file) in [
                ("candidate", &op.candidate),
                ("backup", &op.backup),
                ("deleted", &op.deleted),
            ] {
                if file.as_os_str().is_empty() {
                    continue;
                }
                ensure!(
                    file.parent() == op.path.parent()
                        && self.operations.iter().all(|t| &t.path != file),
                    "unsafe patch staging path"
                );
                let prefix = name(file)?
                    .to_str()
                    .context("invalid patch staging name")?
                    .strip_prefix(".variant1-patch-")
                    .and_then(|s| s.strip_suffix(&format!("-{index}.{field}")))
                    .context("unowned patch staging path")?;
                if let Some(expected) = nonce {
                    ensure!(prefix == expected, "mismatched patch staging path");
                } else {
                    ensure!(is_hex(prefix, 32), "invalid staging identity");
                    nonce = Some(prefix);
                }
            }
        }
        for dir in &self.made_dirs {
            ensure!(
                dir.is_absolute()
                    && dir.parent().is_some()
                    && self
                        .operations
                        .iter()
                        .any(|op| op.path.starts_with(dir) && op.path != *dir),
                "unrelated patch directory"
            );
        }
        Ok(())
    }

    fn restore(&self) -> Result<()> {
        for item in self.operations.iter().rev() {
            if !item.deleted.as_os_str().is_empty() {
                let (staged, digest) = inspect(&item.deleted)?;
                let (current, live_digest) = inspect(&item.path)?;
                if staged.0 {
                    ensure!(!current.0, "deleted path was recreated during rollback");
                    ensure!(
                        digest == item.original_sha256,
                        "deleted file evidence changed"
                    );
                    publish(&item.deleted, &item.path, false)?;
                } else {
                    ensure!(
                        current.0 && live_digest == item.original_sha256,
                        "missing evidence for deleted file"
                    );
                }
                continue;
            }
            let Some(published) = item.published_signature else {
                continue;
            };
            if item.candidate.as_os_str().is_empty() || item.candidate.try_exists()? {
                continue;
            }
            let (current, digest) = inspect(&item.path)?;
            // Recovery may itself have stopped after restoring a member.
            if !item.original_exists && !current.0 {
                continue;
            }
            if item.original_exists
                && digest == item.original_sha256
                && !item.backup.try_exists()?
            {
                continue;
            }
            ensure!(
                digest == item.published_sha256
                    && super::disk::publication_matches(&item.path, published, current)?,
                "published file changed during rollback"
            );
            if !item.original_exists {
                remove(&item.path, &digest)?;
            } else {
                ensure!(
                    !item.backup.as_os_str().is_empty()
                        && inspect(&item.backup)?.1 == item.original_sha256,
                    "patch rollback evidence is incomplete for {}",
                    item.path.display()
                );
                ensure!(
                    inspect(&item.path)? == (current, digest),
                    "target changed during rollback"
                );
                publish(&item.backup, &item.path, true)?;
            }
        }
        Ok(())
    }
}

struct Owner(File);

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(super) struct Journal {
    pub root: Directory,
    receipts: Directory,
    blocked: BTreeSet<PathBuf>,
    _lock: Owner,
}

impl Journal {
    pub fn open(path: &Path, cancelled: &dyn Fn() -> bool) -> Result<Self> {
        check_cancelled(cancelled)?;
        let root = Directory::open(path, true)?;
        let lock = create(&root, &root.path.join(".variant1-patch.lock"), 0o600, true)?;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) => {
                    check_cancelled(cancelled)?;
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(fs::TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        let lock = Owner(lock);
        let receipts = root.child("receipts", true)?;
        Ok(Self {
            root,
            receipts,
            blocked: BTreeSet::new(),
            _lock: lock,
        })
    }

    pub fn previous(&self, operation: &Value, cwd: &Path) -> Result<Option<Value>> {
        let id = operation_id(operation)?;
        let file = match self.receipts.read(format!("{id}.receipt")) {
            Ok(file) => file,
            Err(e) if missing(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        let prior: Value = serde_json::from_reader(file)?;
        let mut expected = operation.clone();
        if operation["idempotency_key"]
            .as_str()
            .is_some_and(|key| !key.is_empty())
        {
            expected["nested_call_id"] = prior["broker_operation"]["nested_call_id"].clone();
        }
        if prior["broker_operation"] != expected
            || prior["cwd"]
                .as_str()
                .is_some_and(|p| !p.is_empty() && Path::new(p) != cwd)
        {
            return Err(error(
                "idempotency_conflict",
                "patch identity was already used for a different invocation",
            ));
        }
        if prior["state"] != "committed" {
            return Err(error(
                "needs_reconciliation",
                "patch crossed its dispatch boundary and cannot be reissued automatically",
            ));
        }
        Ok(Some(prior["reply"].clone()))
    }

    fn receipt(&self, wal: &Wal) -> Result<()> {
        if wal.broker_operation.get("operation_id").is_none() {
            return Ok(());
        }
        let id = operation_id(&wal.broker_operation)?;
        let message = "This patch operation was already committed.";
        let reply = if wal.reply.is_object() {
            wal.reply.clone()
        } else {
            response(message.into(), message, json!({}), vec![])
        };
        save(
            &self.receipts,
            &format!("{id}.receipt"),
            &json!({
                "schema":"variant1.file-patch-receipt.v1", "state":wal.state,
                "broker_operation":wal.broker_operation,"cwd":wal.cwd,"reply":reply,
            }),
        )
    }

    fn write(&self, wal: &Wal) -> Result<()> {
        save(&self.root, &format!("{}.json", wal.transaction_id), wal)
    }

    fn retain(&self, path: &Path) -> Result<PathBuf> {
        let retained = path.with_extension(format!("json.{}.needs-review", nonce()?));
        publish(path, &retained, false)?;
        Ok(retained)
    }

    fn cleanup(wal: &Wal, path: &Path) -> Result<()> {
        for item in &wal.operations {
            for (stage, expected) in [
                (&item.candidate, &item.published_sha256),
                (&item.backup, &item.original_sha256),
                (&item.deleted, &item.original_sha256),
            ] {
                remove(stage, expected)?;
            }
        }
        if wal.state != "committed" {
            for dir in wal.made_dirs.iter().rev() {
                let _ = fs::remove_dir(dir);
            }
        }
        remove(path, "")
    }

    fn settle(&self, wal: &mut Wal, path: &Path) -> Result<()> {
        match wal.state.as_str() {
            "committing" => wal.restore()?,
            "committed" | "preparing" => (),
            _ => bail!("unknown patch transaction state"),
        }
        self.receipt(wal)?;
        let committed = wal.state == "committed";
        let mut retried = false;
        let note = loop {
            match Self::cleanup(wal, path) {
                Ok(()) if retried => break "Staging cleanup completed during recovery.".to_owned(),
                Ok(()) => return Ok(()),
                Err(e) if super::error_code(&e) == "unverified_patch_staging" => {
                    let retained = self.retain(path)?;
                    break format!(
                        "Staging evidence was retained for review at {}.",
                        retained.display()
                    );
                }
                Err(e) if !committed => return Err(e),
                Err(_) if retried => {
                    break format!(
                        "Publication is committed. Staging cleanup is pending at {}.",
                        path.display()
                    )
                }
                Err(_) => retried = true,
            }
        };
        if committed && wal.reply.is_object() {
            for key in ["display", "result"] {
                if let Some(text) = wal.reply[key].as_str() {
                    wal.reply[key] = format!("{text}\n{note}").into();
                }
            }
            self.receipt(wal)?;
        }
        Ok(())
    }

    fn recover_one(&self, path: &Path, pending: Option<&mut BTreeSet<PathBuf>>) -> Result<()> {
        let mut wal: Wal = match serde_json::from_reader(self.root.read(name(path)?)?) {
            Ok(value) => value,
            Err(e) if e.is_io() => return Err(e.into()),
            Err(_) => return self.retain(path).map(drop),
        };
        if wal.validate(path).is_err() {
            return self.retain(path).map(drop);
        }
        match (self.settle(&mut wal, path), pending) {
            (Err(_), Some(blocked)) if wal.state == "committing" => {
                // Keep the WAL and remaining staging evidence intact. An unrelated
                // patch can proceed, but an overlapping one requires reconciliation.
                for op in wal.operations {
                    for file in [op.path, op.candidate, op.backup, op.deleted] {
                        if !file.as_os_str().is_empty() {
                            blocked.insert(file);
                        }
                    }
                }
                Ok(())
            }
            (result, _) => result,
        }
    }

    pub fn check_path(&self, path: &Path) -> Result<()> {
        if self
            .blocked
            .iter()
            .any(|p| super::path_within(p, path) || super::path_within(path, p))
        {
            return Err(error(
                "needs_reconciliation",
                "An interrupted file change still needs review at this path.",
            ));
        }
        Ok(())
    }

    pub fn recover(&mut self) -> Result<usize> {
        let mut paths = fs::read_dir(&self.root.path)?
            .map(|entry| entry.map(|e| e.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        paths.sort();
        let mut count = 0;
        let mut pending = BTreeSet::new();
        for path in paths {
            if path.extension().is_some_and(|e| e == "json") {
                self.recover_one(&path, Some(&mut pending))?;
                count += usize::from(!path.try_exists()?);
            }
        }
        self.blocked = pending;
        Ok(count)
    }

    fn publish_all(
        &self,
        wal: &mut Wal,
        targets: &mut [Target],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        for (op, target) in wal.operations.iter_mut().zip(targets.iter()) {
            check_cancelled(cancelled)?;
            target.check_review_parent()?;
            if let Some(content) = target.content.as_deref() {
                stage(
                    &op.candidate,
                    content,
                    op.original_exists.then_some(&op.path),
                )?;
                let (published, digest) = inspect(&op.candidate)?;
                ensure!(
                    published.0 && digest == hash(content.as_bytes()),
                    "staged patch content changed"
                );
                op.published_signature = Some(published);
                op.published_sha256 = digest;
            }
            if !op.backup.as_os_str().is_empty() {
                backup(&op.path, &op.backup)?;
                ensure!(
                    inspect(&op.backup)?.1 == op.original_sha256,
                    "patch backup changed"
                );
            }
        }
        for target in targets.iter() {
            target.check("staging")?;
        }
        wal.state = "committing".into();
        self.write(wal)?;
        for (index, (op, target)) in wal.operations.iter().zip(targets.iter_mut()).enumerate() {
            check_cancelled(cancelled)?;
            target.check("committing")?;
            if !op.candidate.as_os_str().is_empty() {
                let (signature, digest) = inspect(&op.candidate)?;
                ensure!(
                    Some(signature) == op.published_signature && digest == op.published_sha256,
                    "patch candidate changed"
                );
                #[cfg(windows)]
                target.release_review_handle();
                publish(&op.candidate, &op.path, op.original_exists)
                    .context("Could not publish the patch candidate")?;
            } else if !op.deleted.as_os_str().is_empty() {
                #[cfg(windows)]
                target.release_review_handle();
                publish(&op.path, &op.deleted, false)
                    .context("Could not stage the file for deletion")?;
            }
            wal.applied_count = index + 1;
            self.write(wal)?;
        }
        check_cancelled(cancelled)?;
        wal.state = "committed".into();
        self.write(wal)
    }

    pub fn commit(
        &self,
        cwd: &Path,
        operation: &Value,
        mut targets: Vec<Target>,
        reply: Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        for target in &targets {
            self.check_path(&target.path)?;
        }
        let mut wal = Wal::new(cwd, operation, &targets, reply)?;
        let path = self.root.path.join(format!("{}.json", wal.transaction_id));
        self.write(&wal)?;
        self.receipt(&wal)?;
        if let Err(cause) = self.publish_all(&mut wal, &mut targets, cancelled) {
            self.recover_one(&path, None).map_err(|_| {
                error(
                    "unknown_effect",
                    "apply_patch failed and durable rollback is pending",
                )
            })?;
            if let Ok(Some(reply)) = self.previous(operation, cwd) {
                return Ok(reply);
            }
            return Err(cause);
        }
        self.settle(&mut wal, &path).map_err(|_| {
            error(
                "unknown_effect",
                "patch committed but durable cleanup remains pending",
            )
        })?;
        Ok(wal.reply)
    }
}

#[cfg(all(test, windows))]
#[test]
fn recovery_keeps_a_replacement_with_the_same_low_file_id_and_digest() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("published");
    fs::write(&path, b"same contents")?;
    let (current, digest) = inspect(&path)?;
    let mut different = current;
    different.4 ^= 1 << 127;
    let mut wal = Wal {
        operations: vec![Entry {
            path: path.clone(),
            candidate: temp.path().join("moved"),
            published_signature: Some(different),
            published_sha256: digest,
            ..Entry::default()
        }],
        ..Wal::default()
    };
    let saved = serde_json::to_vec(&wal)?;
    assert!(serde_json::from_slice::<Wal>(&saved)?.restore().is_err());
    assert_eq!(fs::read(&path)?, b"same contents");
    wal.operations[0].published_signature = Some(current);
    wal.restore()?;
    assert!(!path.try_exists()?);
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
fn windows_journal_uses_exact_decimal_file_ids_for_legacy_and_wide_entries() -> Result<()> {
    for id in [42, u128::from(u64::MAX), u128::MAX] {
        let row =
            format!(r#"{{"operations":[{{"published_signature":[true,3,5,7,{id},33206]}}]}}"#);
        let wal: Wal = serde_json::from_reader(row.as_bytes())?;
        let original = Signature(true, 3, 5, 7, id, 33206);
        assert_eq!(wal.operations[0].published_signature, Some(original));
        let encoded = serde_json::to_vec(&wal)?;
        let document: Value = serde_json::from_slice(&encoded)?;
        assert_eq!(
            document["operations"][0]["published_signature"][4].to_string(),
            id.to_string()
        );
        let reopened: Wal = serde_json::from_reader(encoded.as_slice())?;
        assert_eq!(reopened.operations[0].published_signature, Some(original));
    }
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn finished_patch_releases_lock_while_an_inherited_descriptor_is_open() -> Result<()> {
    let path = tempfile::tempdir()?;
    let journal = Journal::open(path.path(), &|| false)?;
    let inherited = journal._lock.0.try_clone()?;
    let attempts = std::cell::Cell::new(0);
    let cancelled = || {
        attempts.set(attempts.get() + 1);
        attempts.get() > 1
    };
    assert!(Journal::open(path.path(), &cancelled).is_err());
    drop(journal);
    attempts.set(0);
    let reopened = Journal::open(path.path(), &cancelled)?;
    assert!(inherited.try_lock().is_err());
    drop(reopened);
    inherited.try_lock()?;
    Ok(())
}
