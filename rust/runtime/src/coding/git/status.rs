use super::{item, normal, nullable, text, zeroes, Git, MAX_BYTES};
use crate::artifacts::files::Directory;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Component, Path},
};

pub(crate) fn parse(raw: &[u8]) -> Result<(Value, Vec<Value>)> {
    let mut headers = json!({});
    let mut entries = Vec::new();
    let mut parts = zeroes(raw)?;
    while let Some(record) = parts.next() {
        if record.is_empty() {
            continue;
        }
        if let Some(header) = record.strip_prefix("# ") {
            let (key, val) = header.split_once(' ').unwrap_or((header, ""));
            headers[key] = val.into();
            continue;
        }
        let (kind, field_count) = match &record.as_bytes()[..2.min(record.len())] {
            b"1 " => ("ordinary", 9),
            b"2 " => ("renamed", 10),
            b"u " => ("unmerged", 11),
            b"? " => ("untracked", 2),
            b"! " => ("ignored", 2),
            _ => bail!("unknown Git status record"),
        };
        let fields = record.splitn(field_count, ' ').collect::<Vec<_>>();
        ensure!(
            fields.len() == field_count && !fields[field_count - 1].is_empty(),
            "invalid Git status record"
        );
        let xy = if field_count == 2 {
            if kind == "untracked" {
                "??"
            } else {
                "!!"
            }
        } else {
            fields[1]
        };
        ensure!(xy.is_ascii() && xy.len() == 2, "invalid Git status flags");
        let original = if kind == "renamed" {
            normal(item(parts.next(), "truncated status rename record")?)
        } else {
            String::new()
        };
        let mut entry = json!({"path":normal(fields[field_count-1]),"record_type":if kind=="renamed"&&!xy.contains('R'){"copied"}else{kind},
            "index_status":&xy[..1],"worktree_status":&xy[1..],"original_path":nullable(&original),
            "submodule":null,"head_mode":null,"index_mode":null,"worktree_mode":null,"head_oid":null,"index_oid":null});
        if field_count > 2 {
            let offset = usize::from(kind == "unmerged");
            for (key, index) in [
                ("submodule", 2),
                ("head_mode", 3),
                ("index_mode", 4),
                ("worktree_mode", 5 + offset),
                ("head_oid", 6 + offset),
                ("index_oid", 7 + offset),
            ] {
                entry[key] = fields[index].into();
            }
        }
        ensure!(entries.len() < 100_000, "too many Git status entries");
        entries.push(entry);
    }
    Ok((headers, entries))
}

impl Git {
    pub fn untracked(
        root: &Path,
        name: &str,
        remaining: &mut usize,
    ) -> Result<(Vec<u8>, &'static str)> {
        let file = Path::new(name);
        ensure!(
            file.components()
                .all(|part| matches!(part, Component::Normal(_))),
            "untracked path leaves the repository"
        );
        let parent = Directory::open(&root.join(file.parent().context("missing parent")?), false)?;
        let name = file.file_name().context("invalid untracked path")?;
        let full = parent.path.join(name);
        let (bytes, media) = if full.symlink_metadata()?.is_symlink() {
            let target = full.read_link()?;
            (
                target.as_os_str().as_encoded_bytes().to_vec(),
                "application/vnd.git.symlink",
            )
        } else {
            let input = parent.read(name)?;
            ensure!(
                input.metadata()?.len() <= *remaining as u64,
                "untracked content exceeds fingerprint bound"
            );
            let mut bytes = Vec::new();
            input.take(*remaining as u64 + 1).read_to_end(&mut bytes)?;
            (bytes, "application/octet-stream")
        };
        *remaining = remaining
            .checked_sub(bytes.len())
            .context("untracked content exceeds fingerprint bound")?;
        Ok((bytes, media))
    }

    pub fn status(
        &self,
        root: &Path,
        id: &str,
        paths: &[String],
        ignored: bool,
        content: bool,
    ) -> Result<Value> {
        let mut args = vec![
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ];
        if ignored {
            args.push("--ignored=matching")
        }
        let mut suffix = Vec::new();
        if !paths.is_empty() {
            suffix.push("--");
            suffix.extend(paths.iter().map(String::as_str))
        }
        args.extend_from_slice(&suffix);
        let raw = self.checked(root, &args, false)?;
        let (headers, entries) = parse(&raw)?;
        let head = match text(&headers, "branch.oid") {
            "(initial)" => "",
            v => v,
        };
        let branch = match text(&headers, "branch.head") {
            "(detached)" => "",
            v => v,
        };
        let (mut ahead, mut behind) = (0u64, 0u64);
        for flag in text(&headers, "branch.ab").split_whitespace() {
            if let Some(count) = flag.strip_prefix('+') {
                ahead = count.parse()?
            }
            if let Some(count) = flag.strip_prefix('-') {
                behind = count.parse()?
            }
        }
        let mut hash = Sha256::new();
        hash.update(head);
        hash.update(b"\0status\0");
        hash.update(raw);
        if content {
            for label in ["index", "worktree"] {
                let mut args = vec!["diff"];
                if label == "index" {
                    args.push("--cached")
                }
                args.extend(["--binary", "--no-ext-diff", "--no-textconv"]);
                args.extend_from_slice(&suffix);
                hash.update(format!("\0{label}\0"));
                hash.update(Sha256::digest(self.checked(root, &args, false)?));
            }
            let mut remaining = MAX_BYTES;
            for entry in entries
                .iter()
                .filter(|item| item["record_type"] == "untracked")
            {
                let name = text(entry, "path");
                let (bytes, _) = Self::untracked(root, name, &mut remaining)?;
                hash.update(b"\0untracked\0");
                hash.update(name);
                hash.update([0]);
                hash.update(Sha256::digest(bytes));
            }
        }
        Ok(
            json!({"schema":"variant1.git-status.v1","repository_id":id,"root":root,"head_oid":nullable(head),"branch":nullable(branch),
            "upstream":nullable(text(&headers,"branch.upstream")),"ahead":ahead,"behind":behind,"dirty":!entries.is_empty(),
            "conflicted":entries.iter().any(|e|e["record_type"]=="unmerged"),"fingerprint":format!("{:x}",hash.finalize()),
            "observed_at":super::super::now(),"entries":entries}),
        )
    }
}
