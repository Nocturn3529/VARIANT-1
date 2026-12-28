pub(super) mod review;

use super::disk::inspect;
use super::journal::Journal;
use super::{error, hash, integer, open, response, Files, Signature};
use crate::artifacts::canonical;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

const FIELDS: &[&str] = &[
    "path",
    "action",
    "content",
    "find",
    "replace",
    "count",
    "expected_matches",
];

fn fingerprint(args: &Value) -> Result<String> {
    Ok(hash(&canonical(
        json!({"operation":"apply_patch","arguments":args}),
    )?))
}

pub struct PatchAuthorization {
    root: PathBuf,
    operation: Value,
    hashes: BTreeMap<PathBuf, String>,
}

impl PatchAuthorization {
    pub fn approved(
        journal_root: impl AsRef<Path>,
        chat_id: &str,
        run_id: &str,
        outer_tool_call_id: &str,
        nested_call_id: &str,
        idempotency_key: &str,
        args: &Value,
    ) -> Result<Self> {
        ensure!(
            !chat_id.trim().is_empty()
                && !outer_tool_call_id.is_empty()
                && (!nested_call_id.is_empty() || !idempotency_key.is_empty()),
            "incomplete patch dispatch identity"
        );
        ensure!(
            journal_root.as_ref().is_absolute(),
            "patch journal requires an absolute directory"
        );
        let mut operation = json!({
            "chat_id":chat_id, "run_id":run_id, "outer_tool_call_id":outer_tool_call_id,
            "nested_call_id":nested_call_id, "idempotency_key":idempotency_key,
        });
        // Transport call IDs may change on a keyed retry. Retain the original
        // nested ID in the receipt, but key the dispatch by the explicit key.
        let mut identity = operation.clone();
        if !idempotency_key.is_empty() {
            identity["nested_call_id"] = Value::Null;
        }
        let id = hash(&canonical(identity)?);
        operation["operation_id"] = format!("capop_{id}").into();
        operation["request_fingerprint"] = fingerprint(args)?.into();
        Ok(Self {
            root: journal_root.as_ref().to_owned(),
            operation,
            hashes: BTreeMap::new(),
        })
    }

    pub fn expect_hash(mut self, path: impl AsRef<Path>, source_sha256: &str) -> Result<Self> {
        ensure!(
            source_sha256.len() == 64
                && source_sha256
                    .bytes()
                    .all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f')),
            "invalid source_sha256 precondition"
        );
        ensure!(
            self.hashes
                .get(path.as_ref())
                .is_none_or(|v| v == source_sha256),
            "conflicting source_sha256 preconditions"
        );
        self.hashes
            .insert(path.as_ref().to_owned(), source_sha256.to_owned());
        Ok(self)
    }
}

pub(super) struct Target {
    pub path: PathBuf,
    pub original: Signature,
    pub digest: String,
    pub content: Option<String>,
    pub exists: bool,
    guard: Option<review::Guard>,
}

impl Target {
    #[cfg(windows)]
    pub(super) fn release_review_handle(&mut self) {
        self.guard = None;
    }

    pub fn check_review_parent(&self) -> Result<()> {
        if let Some(guard) = &self.guard {
            guard.check(&self.path)?;
        }
        Ok(())
    }
    pub fn check(&self, phase: &str) -> Result<()> {
        self.check_review_parent()?;
        let (current, digest) = inspect(&self.path)?;
        if self.original != current || self.digest != digest {
            return Err(error(
                "file_changed_during_patch",
                format!(
                    "file changed while apply_patch was {phase}: {}",
                    self.path.display()
                ),
            ));
        }
        Ok(())
    }

    fn replace(&mut self, change: &Value, index: usize) -> Result<usize> {
        ensure!(
            self.exists,
            "apply_patch replace target is not a file: {}",
            self.path.display()
        );
        let find = change["find"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("apply_patch replace needs non-empty string find")?;
        let replacement = change["replace"]
            .as_str()
            .context("apply_patch replace needs string replace")?;
        let count = integer(&change["count"], 0)?;
        ensure!(count >= 0, "apply_patch replace count cannot be negative");
        if self.content.is_none() {
            let mut bytes = Vec::new();
            open(&self.path)?.read_to_end(&mut bytes)?;
            ensure!(
                hash(&bytes) == self.digest,
                "file changed while apply_patch was preparing: {}",
                self.path.display()
            );
            self.content = Some(String::from_utf8(bytes).map_err(|_| {
                error(
                    "unsupported_file_encoding",
                    format!(
                        "apply_patch replacement requires UTF-8 text: {}",
                        self.path.display()
                    ),
                )
            })?);
        }
        let old = self.content.as_deref().context("missing patch content")?;
        let occurrences = old.matches(find).count();
        if let Some(expected) = change["expected_matches"].as_u64() {
            if expected != occurrences as u64 {
                return Err(error("patch_match_count_mismatch",format!(
                    "apply_patch change {index} expected {expected} match(es) in {}, found {occurrences}. Use more context or confirm the expected count.",
                    self.path.display())));
            }
        }
        ensure!(
            occurrences > 0,
            "find text was not found in {}",
            self.path.display()
        );
        let used = if count == 0 {
            occurrences
        } else {
            occurrences.min(count as usize)
        };
        let len = replacement
            .len()
            .checked_mul(used)
            .and_then(|n| n.checked_add(old.len() - used * find.len()))
            .context("patch too large")?;
        ensure!(
            self.guard.is_none() || len <= review::MAX_TEXT,
            "patch review result too large"
        );
        let mut text = String::new();
        text.try_reserve_exact(len)?;
        let mut from = 0;
        for (offset, _) in old.match_indices(find).take(used) {
            text.push_str(&old[from..offset]);
            text.push_str(replacement);
            from = offset + find.len();
        }
        text.push_str(&old[from..]);
        self.content = Some(text);
        Ok(used)
    }
}

fn changes(args: &Value) -> Result<Vec<&Value>> {
    let object = args
        .as_object()
        .context("apply_patch needs object arguments")?;
    let direct = FIELDS.iter().any(|key| object.contains_key(*key));
    ensure!(usize::from(direct)+usize::from(object.contains_key("change"))+usize::from(object.contains_key("changes"))==1,
        "apply_patch needs exactly one of changes=[...], change={{...}}, or a direct path/action/content/find/replace operation");
    let values = if let Some(rows) = args["changes"].as_array() {
        rows.iter().collect()
    } else {
        vec![args
            .get("changes")
            .or_else(|| args.get("change"))
            .unwrap_or(args)]
    };
    ensure!(
        (1..=50).contains(&values.len()),
        "apply_patch needs 1-50 items in 'changes'"
    );
    Ok(values)
}

pub(super) fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<()> {
    if cancelled() {
        return Err(error(
            "cancelled",
            "apply_patch cancelled before its atomic commit completed",
        ));
    }
    Ok(())
}

impl Files {
    fn prepare(
        &self,
        args: &Value,
        auth: &PatchAuthorization,
        journal: &Journal,
        cancelled: &dyn Fn() -> bool,
        review: bool,
    ) -> Result<(Vec<Target>, Value)> {
        let mut remaining = review::MAX_TEXT;
        let rows = changes(args)?;
        let mut targets: Vec<Target> = Vec::new();
        let mut lines = vec![format!(
            "Applied {} file operation(s) as one recoverable batch:",
            rows.len()
        )];
        let mut predicates = BTreeMap::new();
        for (path, expected) in &auth.hashes {
            let resolved =
                self.resolve(path.to_str().context("invalid patch precondition path")?)?;
            ensure!(
                predicates
                    .insert(resolved, expected)
                    .is_none_or(|prior| prior == expected),
                "conflicting source_sha256 preconditions"
            );
        }
        for (offset, change) in rows.into_iter().enumerate() {
            check_cancelled(cancelled)?;
            let index = offset + 1;
            let row = change
                .as_object()
                .context("apply_patch change must be an object")?;
            ensure!(
                row.keys().all(|key| FIELDS.contains(&key.as_str())),
                "unknown apply_patch field"
            );
            ensure!(
                change["action"].is_null() || change["action"].is_string(),
                "apply_patch change {index} action must be create/write, replace, or delete"
            );
            let action = change["action"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            let create_only = action == "create";
            let action = match action.as_str() {
                "write" | "create" => "write",
                "replace" => "replace",
                "delete" => "delete",
                "" if row.contains_key("find") || row.contains_key("replace") => "replace",
                "" if change["content"].is_string() => "write",
                _ => bail!(
                    "apply_patch change {index} action must be create/write, replace, or delete"
                ),
            };
            ensure!(change["expected_matches"].is_null() || (action=="replace" && change["expected_matches"].as_u64().is_some_and(|n| n>0)),
                "apply_patch change {index} expected_matches requires a positive integer for replace");
            let path = self.resolve(
                change["path"]
                    .as_str()
                    .context("apply_patch change needs a path")?,
            )?;
            ensure!(
                !super::path_within(&path, &journal.root.path),
                "cannot target a patch journal"
            );
            journal.check_path(&path)?;
            let pos = match targets.iter().position(|t| t.path == path) {
                Some(i) => i,
                None => {
                    let (guard, original, digest) = if review {
                        let (guard, base, digest) = review::Guard::capture(
                            self,
                            &path,
                            &journal.root.path,
                            &mut remaining,
                        )?;
                        (Some(guard), base, digest)
                    } else {
                        let (base, digest) = inspect(&path)?;
                        (None, base, digest)
                    };
                    if let Some(expected) = predicates.remove(&path) {
                        if expected != &digest {
                            return Err(error(
                                "file_precondition_failed",
                                format!("source_sha256 changed: {}", path.display()),
                            ));
                        }
                    }
                    #[cfg(windows)]
                    ensure!(
                        !original.0 || original.5 & 0o200 != 0,
                        "apply_patch cannot change a read-only file: {}",
                        path.display()
                    );
                    targets.push(Target {
                        path,
                        original,
                        digest,
                        content: guard.as_ref().and_then(review::Guard::original),
                        guard,
                        exists: original.0,
                    });
                    targets.len() - 1
                }
            };
            let target = &mut targets[pos];
            if create_only && target.exists {
                return Err(error(
                    "file_already_exists",
                    format!("Cannot create an existing file: {}", target.path.display()),
                ));
            }
            if let Some(guard) = &mut target.guard {
                let op = if action == "write" && !target.exists {
                    "create"
                } else {
                    action
                };
                if !guard.operations.is_empty() {
                    remaining += target.content.as_ref().map_or(0, String::len);
                }
                guard.operations.push(op);
            }
            let mut line = format!("- {action} {}", target.path.display());
            match action {
                "write" => {
                    target.content = Some(
                        change["content"]
                            .as_str()
                            .context("apply_patch write needs string content")?
                            .to_owned(),
                    );
                    target.exists = true;
                }
                "replace" => line.push_str(&format!(
                    " ({} replacement(s))",
                    target.replace(change, index)?
                )),
                _ => {
                    ensure!(
                        target.exists,
                        "apply_patch delete target is not a file: {}",
                        target.path.display()
                    );
                    target.content = None;
                    target.exists = false;
                }
            }
            if review {
                remaining = remaining
                    .checked_sub(target.content.as_ref().map_or(0, String::len))
                    .context("patch review result too large")?;
            }
            lines.push(line);
        }
        ensure!(
            predicates.is_empty(),
            "patch precondition targets an unrelated path"
        );
        let display = lines.join("\n");
        let details:Vec<_>=targets.iter().map(|t|json!({
            "path":t.path,"before_sha256":t.digest,"after_sha256":t.content.as_deref().map(|s|hash(s.as_bytes())),
        })).collect();
        let receipt = json!({"broker_operation":auth.operation, "files":details});
        Ok((
            targets,
            response(display.clone().into(), &display, receipt, vec![]),
        ))
    }

    pub fn apply_patch(
        &self,
        args: &Value,
        auth: &PatchAuthorization,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        if auth.operation["chat_id"] != self.chat_id
            || auth.operation["request_fingerprint"] != fingerprint(args)?
        {
            return Err(error(
                "patch_not_authorized",
                "patch approval does not match this invocation",
            ));
        }
        let mut journal = Journal::open(&auth.root, cancelled)?;
        journal.recover()?;
        if let Some(reply) = journal.previous(&auth.operation, &self.cwd)? {
            return Ok(reply);
        }
        check_cancelled(cancelled)?;
        let (targets, reply) = self.prepare(args, auth, &journal, cancelled, false)?;
        journal.commit(&self.cwd, &auth.operation, targets, reply, cancelled)
    }

    pub fn recover_patches(journal_root: impl AsRef<Path>) -> Result<usize> {
        Journal::open(journal_root.as_ref(), &|| false)?.recover()
    }
}
