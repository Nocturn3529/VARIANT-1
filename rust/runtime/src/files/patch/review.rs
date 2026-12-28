use super::{
    check_cancelled, error, fingerprint, hash, Files, Journal, PatchAuthorization, Signature,
    Target,
};
use crate::artifacts::{canonical, files::Directory};
use crate::files::{hex, missing, name, path_within, review_diff, signature};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

mod output;
pub(crate) use output::{output_identity, verify_output};

const MAX_PREVIEW: usize = 512 * 1024;
pub(super) const MAX_TEXT: usize = 16 * 1024 * 1024;

fn safe_text(text: &str, path: bool) -> bool {
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' | '\t' if !path => (),
            '\r' if !path && chars.peek() == Some(&'\n') => (),
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => return false,
            _ if c.is_control() => return false,
            _ => (),
        }
    }
    true
}

fn identity(dir: &Directory) -> Result<(u64, u128)> {
    #[cfg(unix)]
    {
        let id = signature(&dir.fd)?;
        Ok((id.3, id.4))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let handle = File::options()
            .access_mode(0)
            .custom_flags(0x0220_0000)
            .open(&dir.path)?;
        let info = crate::files::disk::identity(&handle)?;
        ensure!(
            info.dwFileAttributes & 0x410 == 0x10,
            "patch parent is not a plain directory"
        );
        crate::files::disk::stat_identity(&handle)
    }
}

fn single_link(file: &File) -> Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(file.metadata()?.nlink() == 1)
    }
    #[cfg(windows)]
    {
        Ok(crate::files::disk::identity(file)?.nNumberOfLinks == 1)
    }
}

pub(super) struct Guard {
    parent: Directory,
    id: (u64, u128),
    before: Option<String>,
    source: Option<File>,
    pub(super) operations: Vec<&'static str>,
}

impl Guard {
    pub(super) fn capture(
        files: &Files,
        path: &Path,
        journal: &Path,
        remaining: &mut usize,
    ) -> Result<(Self, Signature, String)> {
        let relative = path
            .strip_prefix(&files.cwd)
            .context("patch review requires a path in this project")?;
        let data = journal.parent().context("missing patch storage")?;
        ensure!(
            safe_text(path.to_str().context("invalid patch path")?, true)
                && !relative.as_os_str().is_empty()
                && !relative
                    .components()
                    .any(|s| s.as_os_str().eq_ignore_ascii_case(".git"))
                && !path_within(path, data),
            "unsafe patch review path"
        );
        let parent = crate::files::directory(path, false)
            .context("patch review requires an existing parent directory")?;
        let mut guard = Self {
            id: identity(&parent)?,
            parent,
            before: None,
            source: None,
            operations: Vec::new(),
        };
        let file = match guard.parent.read(name(path)?) {
            Ok(f) => f,
            Err(e) if missing(&e) => return Ok((guard, Signature::default(), String::new())),
            Err(e) => return Err(e),
        };
        let base = signature(&file)?;
        ensure!(
            base.1 <= *remaining as u64 && single_link(&file)?,
            "patch review requires bounded, unaliased files"
        );
        let mut text = String::new();
        (&file)
            .take(base.1 + 1)
            .read_to_string(&mut text)
            .context("patch review requires UTF-8 text")?;
        ensure!(
            base == signature(&file)? && text.len() as u64 == base.1 && safe_text(&text, false),
            "patch review cannot show the entire source safely"
        );
        *remaining -= text.len();
        let digest = hash(text.as_bytes());
        guard.before = Some(text);
        guard.source = Some(file);
        Ok((guard, base, digest))
    }

    pub(super) fn check(&self, path: &Path) -> Result<()> {
        let parent = crate::files::directory(path, false)?;
        ensure!(
            self.id == identity(&parent)?,
            "patch parent changed during review"
        );
        if let Some(source) = &self.source {
            let current = parent.read(name(path)?)?;
            ensure!(
                signature(source)? == signature(&current)? && single_link(&current)?,
                "reviewed file identity or links changed"
            );
        }
        Ok(())
    }

    pub(super) fn original(&self) -> Option<String> {
        self.before.clone()
    }
}

impl Target {
    fn preview(&self, remaining: &mut usize) -> Result<Value> {
        self.check("preparing review")?;
        let guard = self.guard.as_ref().context("unsealed patch target")?;
        let path = self.path.to_str().context("invalid patch path")?;
        let before = guard.before.as_deref();
        let after = self.content.as_deref();
        ensure!(
            before != after && after.is_none_or(|t| safe_text(t, false)),
            "patch review requires a visible text change"
        );
        let action = match (before, after) {
            (None, _) => "create",
            (_, None) => "delete",
            _ if guard.operations.iter().all(|op| *op == "replace") => "replace",
            _ => "write",
        };
        let diff = review_diff::unified(path, before, after, *remaining)?;
        let Signature(exists, bytes, mtime, device, inode, mode) = self.original;
        let row = json!({
            "path":path,"action":action,"operations":guard.operations,"diff":diff,
            "parent":{"device":guard.id.0.to_string(),"inode":guard.id.1.to_string()},
            "base":{"exists":exists,"device":device.to_string(),"inode":inode.to_string(),
                "mtime_ns":mtime.to_string(),"mode":mode,"bytes":bytes,"sha256":self.digest},
            "result":{"exists":after.is_some(),"bytes":after.map_or(0,str::len),
                "sha256":after.map(|s|hash(s.as_bytes())).unwrap_or_default()}
        });
        *remaining = remaining
            .checked_sub(serde_json::to_vec(&row)?.len())
            .context("patch review too large")?;
        Ok(row)
    }
}

pub(crate) struct PreparedPatch {
    cwd: PathBuf,
    project: (u64, u128),
    auth: PatchAuthorization,
    targets: Vec<Target>,
    reply: Value,
    approval_id: String,
    digest: String,
}

impl Files {
    pub(crate) fn propose_patch(
        &self,
        args: &Value,
        auth: PatchAuthorization,
        mut preview: Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Option<PreparedPatch>, Value)> {
        check_cancelled(cancelled)?;
        ensure!(
            auth.operation["chat_id"] == self.chat_id
                && auth.operation["request_fingerprint"] == fingerprint(args)?
                && preview["chat_id"] == self.chat_id
                && preview["run_id"] == auth.operation["run_id"],
            "patch review scope mismatch"
        );
        let project = identity(&Directory::open(&self.cwd, false)?)?;
        let (targets, mut reply) = {
            let mut journal = Journal::open(&auth.root, cancelled)?;
            journal.recover()?;
            if let Some(prior) = journal.previous(&auth.operation, &self.cwd)? {
                return Ok((None, prior));
            }
            self.prepare(args, &auth, &journal, cancelled, true)?
        };
        let mut budget = MAX_PREVIEW;
        let mut files = Vec::with_capacity(targets.len());
        let mut existing = HashSet::new();
        let mut creates = HashSet::new();
        for target in &targets {
            check_cancelled(cancelled)?;
            let unique = if target.original.0 {
                existing.insert((target.original.3, target.original.4))
            } else {
                let filename = name(&target.path)?.to_str().context("invalid patch name")?;
                let key = if cfg!(any(windows, target_os = "macos")) {
                    filename.to_lowercase()
                } else {
                    filename.to_owned()
                };
                creates.insert((
                    target.guard.as_ref().context("missing review guard")?.id,
                    key,
                ))
            };
            ensure!(unique, "ambiguous patch target aliases");
            files.push(target.preview(&mut budget)?);
        }
        let mut nonce = [0; 24];
        getrandom::fill(&mut nonce)
            .map_err(|_| anyhow::anyhow!("patch review identity unavailable"))?;
        let approval_id = format!("patch_{}", hex(&nonce));
        preview["schema"] = json!("variant1.patch-review.v1");
        preview["approval_id"] = json!(approval_id);
        preview["operation_id"] = auth.operation["operation_id"].clone();
        preview["request_sha256"] = auth.operation["request_fingerprint"].clone();
        ensure!(
            project == identity(&Directory::open(&self.cwd, false)?)?,
            "project changed during review"
        );
        preview["cwd"] = json!(self.cwd);
        preview["cwd_identity"] =
            json!({"device":project.0.to_string(),"inode":project.1.to_string()});
        preview["files"] = Value::Array(files);
        let metadata = &mut reply["receipt_metadata"];
        metadata["project_identity"] = preview["cwd_identity"].clone();
        for (i, file) in metadata["files"]
            .as_array_mut()
            .context("missing patch targets")?
            .iter_mut()
            .enumerate()
        {
            file["parent"] = preview["files"][i]["parent"].clone();
        }
        preview["complete"] = Value::Bool(true);
        let digest = hash(&canonical(preview.clone())?);
        preview["preview_digest"] = json!(digest);
        ensure!(
            serde_json::to_vec(&preview)?.len() <= MAX_PREVIEW,
            "patch review too large"
        );
        Ok((
            Some(PreparedPatch {
                cwd: self.cwd.clone(),
                project,
                auth,
                targets,
                reply,
                approval_id,
                digest,
            }),
            preview,
        ))
    }
}

impl PreparedPatch {
    pub(crate) fn approved(&self, consent: &Value) -> bool {
        consent["approved"] == true
            && consent["approval_id"] == self.approval_id
            && consent["preview_digest"] == self.digest
    }
    pub(crate) fn commit(mut self, consent: &Value, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        check_cancelled(cancelled)?;
        if !self.approved(consent) {
            return Err(error(
                "approval_denied",
                "File patch approval was missing or stale.",
            ));
        }
        let mut journal = Journal::open(&self.auth.root, cancelled)?;
        ensure!(
            self.project == identity(&Directory::open(&self.cwd, false)?)?,
            "project changed during review"
        );
        journal.recover()?;
        check_cancelled(cancelled)?;
        if let Some(reply) = journal.previous(&self.auth.operation, &self.cwd)? {
            return Ok(reply);
        }
        self.reply["receipt_metadata"]["approval_id"] = Value::String(self.approval_id);
        self.reply["receipt_metadata"]["preview_digest"] = Value::String(self.digest);
        journal.commit(
            &self.cwd,
            &self.auth.operation,
            self.targets,
            self.reply,
            cancelled,
        )
    }
}
