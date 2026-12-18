use super::Identity;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fmt::Write,
    path::{Component, Path},
};

const MAX_BYTES: usize = 512 * 1024;

pub(crate) fn sha256(bytes: &[u8]) -> String {
    let mut hash = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(&mut hash, "{byte:02x}").unwrap();
    }
    hash
}

pub struct File {
    pub path: String,
    pub action: String,
    pub operations: Vec<String>,
    pub before: u64,
    pub after: u64,
    pub diff: String,
}

pub struct Preview {
    pub cwd: String,
    pub generation: u64,
    pub revision: u64,
    pub files: Vec<File>,
}

pub(super) fn token(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|v| !v.trim().is_empty() && v.len() <= 512 && safe(v, false))
}

pub(super) fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn safe(text: &str, diff: bool) -> bool {
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\n' | '\t' if diff => (),
            '\r' if diff && chars.peek() == Some(&'\n') => (),
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => return false,
            _ if ch.is_control() => return false,
            _ => {}
        }
    }
    true
}

fn path(value: &Value) -> Option<&str> {
    let name = value.as_str()?;
    let path = Path::new(name);
    (path.is_absolute()
        && safe(name, false)
        && !path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir)))
    .then_some(name)
}

fn size(value: &Value, exists: bool) -> Option<u64> {
    let bytes = value["bytes"].as_u64()?;
    let sha = value["sha256"].as_str()?;
    (value["exists"] == exists
        && if exists {
            digest(sha)
        } else {
            bytes == 0 && sha.is_empty()
        })
    .then_some(bytes)
}

fn count(range: &str) -> Option<usize> {
    let (start, n) = range.split_once(',').unwrap_or((range, "1"));
    start.parse::<usize>().ok()?;
    n.parse().ok()
}

fn complete(diff: &str, name: &str, action: &str, before: u64, after: u64) -> Option<()> {
    let old = if action == "create" {
        "/dev/null"
    } else {
        name
    };
    let new = if action == "delete" {
        "/dev/null"
    } else {
        name
    };
    let body = diff.strip_prefix(&format!("--- {old}\n+++ {new}\n"))?;
    if body.is_empty() {
        return (before == 0 && after == 0 && matches!(action, "create" | "delete")).then_some(());
    }
    if !body.ends_with('\n') || !safe(body, true) {
        return None;
    }
    let mut needs_header = true;
    let mut old_left = 0usize;
    let mut new_left = 0usize;
    let mut changed = false;
    let mut previous = None;
    let mut delta = 0i64;
    for row in body.split_terminator('\n') {
        if row == "\\ No newline at end of file" {
            delta -= previous.take()?;
            continue;
        }
        if needs_header {
            let hunk = row.strip_prefix("@@ -")?.strip_suffix(" @@")?;
            let (old, new) = hunk.split_once(" +")?;
            old_left = count(old)?;
            new_left = count(new)?;
            needs_header = false;
            previous = None;
            continue;
        }
        let sign = match row.as_bytes().first()? {
            b' ' => 0,
            b'-' => -1,
            b'+' => 1,
            _ => return None,
        };
        if sign <= 0 {
            old_left = old_left.checked_sub(1)?;
        }
        if sign >= 0 {
            new_left = new_left.checked_sub(1)?;
        }
        changed |= sign != 0;
        previous = Some(sign);
        delta += sign * row.len() as i64;
        needs_header = old_left == 0 && new_left == 0;
    }
    (changed && needs_header && before.checked_add_signed(delta) == Some(after)).then_some(())
}

impl File {
    fn parse(row: &Value, root: &Path) -> Option<Self> {
        let name = path(&row["path"])?;
        let relative = Path::new(name).strip_prefix(root).ok()?;
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
        {
            return None;
        }
        let action = row["action"].as_str()?;
        let base = &row["base"];
        let before = size(base, action != "create")?;
        let after = size(&row["result"], action != "delete")?;
        base["device"].as_str()?.parse::<u64>().ok()?;
        base["inode"].as_str()?.parse::<u128>().ok()?;
        base["mtime_ns"].as_str()?.parse::<i128>().ok()?;
        u32::try_from(base["mode"].as_u64()?).ok()?;
        let mut exists = base["exists"].as_bool()?;
        let mut operations = Vec::new();
        for op in row["operations"].as_array()? {
            let op = op.as_str()?;
            match op {
                "create" if !exists => exists = true,
                "write" | "replace" if exists => (),
                "delete" if exists => exists = false,
                _ => return None,
            }
            operations.push(op.to_owned());
        }
        let net = match (base["exists"].as_bool()?, exists) {
            (false, false) => return None,
            (false, true) => "create",
            (true, false) => "delete",
            (true, true) if operations.iter().all(|op| op == "replace") => "replace",
            (true, true) => "write",
        };
        if operations.is_empty() || net != action || base["sha256"] == row["result"]["sha256"] {
            return None;
        }
        let diff = row["diff"].as_str()?;
        complete(diff, name, action, before, after)?;
        Some(Self {
            path: name.into(),
            action: action.into(),
            operations,
            before,
            after,
            diff: diff.into(),
        })
    }
}

impl Preview {
    pub(super) fn parse(mut raw: Value, key: &Identity) -> Option<Self> {
        if raw["schema"] != "variant1.patch-review.v1"
            || raw["complete"] != true
            || raw["chat_id"] != key.chat
            || raw["run_id"] != key.run
            || !digest(raw["request_sha256"].as_str()?)
            || !digest(raw["operation_id"].as_str()?.strip_prefix("capop_")?)
            || serde_json::to_vec(&raw).ok()?.len() > MAX_BYTES
        {
            return None;
        }
        raw.as_object_mut()?.remove("preview_digest")?;
        raw.sort_all_objects();
        let bytes = serde_json::to_vec(&raw).ok()?;
        if sha256(&bytes) != key.digest {
            return None;
        }
        let generation = raw["kernel_generation"].as_u64().filter(|n| *n > 0)?;
        let revision = raw["workspace_revision"].as_u64()?;
        let roots = raw["workspace_root_ids"].as_array()?;
        let origin = &raw["origin"];
        let scope = &raw["scope"];
        if roots.is_empty()
            || roots
                .iter()
                .any(|s| s.as_str().is_none_or(|v| v.trim().is_empty()))
            || origin["chat_id"] != key.chat
            || origin["run_id"] != key.run
            || origin["kernel_generation"].as_str()?.parse::<u64>().ok()? != generation
            || scope["chat_id"] != key.chat
            || scope["kernel_generation"] != generation
            || scope["workspace_revision"] != revision
        {
            return None;
        }
        let cwd = path(&raw["cwd"])?;
        if !roots.iter().any(|r| r == cwd) {
            return None;
        }
        let rows = raw["files"].as_array()?;
        if !(1..=50).contains(&rows.len()) {
            return None;
        }
        let mut paths = HashSet::new();
        let mut files = Vec::with_capacity(rows.len());
        for row in rows {
            let file = File::parse(row, Path::new(cwd))?;
            if !paths.insert(Path::new(row["path"].as_str()?)) {
                return None;
            }
            files.push(file);
        }
        Some(Self {
            cwd: cwd.into(),
            generation,
            revision,
            files,
        })
    }
}
