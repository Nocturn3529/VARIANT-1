// Single-file local operations. The reviewed path, original bytes, HEAD and index
// stay bound to one patch. Git still runs against its own temporary index.
use super::*;
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};
mod hunks;
mod publish;
#[cfg(test)]
mod tests;

const MANUAL: &str = "This change needs review in Git. Refresh before trying another operation.";
const UNKNOWN: &str = "Couldn’t verify the change. Check the file and refresh before retrying.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Operation {
    Stage,
    Unstage,
    StageHunk(usize),
    UnstageHunk(usize),
    Discard,
}

#[derive(Debug, PartialEq)]
enum Input {
    Current(Box<disk::Snapshot>),
    Deleted,
    Index,
}

fn snapshot(root: &Path, file: &Change) -> Option<Input> {
    if !valid_path(&file.path) || file.path.contains('\\') {
        return None;
    }
    match (file.side, file.status) {
        (Side::Staged, "Modified" | "Deleted" | "Added") => Some(Input::Index),
        (Side::Working, "Modified" | "New" | "Deleted") => {
            let path = Path::new(&file.path);
            let (_, location) = disk::folder(root, path.parent()?).ok()?;
            if file.status == "Deleted" {
                fs::symlink_metadata(root.join(path))
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    .then_some(Input::Deleted)
            } else {
                let before = disk::load(root, path, location).ok()?;
                Some(Input::Current(Box::new(before)))
            }
        }
        _ => None,
    }
}

// A worktree diff can contain a converted view of the file. A raw
// no-filter write would then stage bytes the reviewer never saw.
fn plain_checkout(root: &Path, git: &Git<'_>, path: &str) -> bool {
    if !fs::symlink_metadata(root.join(".git/info/attributes"))
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return false;
    }
    let fields = [
        "text",
        "eol",
        "crlf",
        "filter",
        "ident",
        "working-tree-encoding",
        "diff",
    ];
    let mut args = vec!["check-attr", "-z"];
    args.extend(fields);
    args.extend(["--", path]);
    let Ok(data) = git.run(&args, 64 * 1024) else {
        return false;
    };
    let mut parts = data.split(|byte| *byte == 0);
    fields.into_iter().all(|attr| {
        parts.next() == Some(path.as_bytes())
            && parts.next() == Some(attr.as_bytes())
            && matches!(parts.next(), Some(b"unspecified" | b"unset"))
    }) && parts.next() == Some(&[][..])
        && parts.next().is_none()
}

pub(crate) struct Intent {
    input: Input,
    context: usize,
    hunks: Option<hunks::Plan>,
    choice: Option<(Operation, Instant)>,
}

impl Intent {
    pub(in crate::workbench) fn matches_snapshot(&self, tab: &disk::Snapshot) -> bool {
        matches!(&self.input, Input::Current(saved) if saved.same_file(tab))
    }
    pub(super) fn read(
        root: &Path,
        git: &Git<'_>,
        file: &Change,
        context: usize,
    ) -> Option<Box<Self>> {
        if !fs::symlink_metadata(root.join(".git")).ok()?.is_dir()
            || !plain_checkout(root, git, &file.path)
        {
            return None;
        }
        Some(Box::new(Self {
            input: snapshot(root, file)?,
            context,
            hunks: None,
            choice: None,
        }))
    }

    fn permits(&self, file: &Change, op: Operation) -> bool {
        match op {
            Operation::Stage => matches!(self.input, Input::Current(_) | Input::Deleted),
            Operation::Unstage => self.input == Input::Index,
            Operation::StageHunk(i) | Operation::UnstageHunk(i) => {
                file.status == "Modified" && self.hunk(i) == Some(op)
            }
            Operation::Discard => {
                matches!(self.input, Input::Current(_)) && file.status == "Modified"
            }
        }
    }

    pub(crate) fn hunk(&self, header: usize) -> Option<Operation> {
        self.hunks.as_ref()?.lines(header)?;
        match self.input {
            Input::Current(_) => Some(Operation::StageHunk(header)),
            Input::Index => Some(Operation::UnstageHunk(header)),
            Input::Deleted => None,
        }
    }

    pub(crate) fn hunk_lines(&self, header: usize) -> Option<std::ops::Range<usize>> {
        self.hunks.as_ref()?.lines(header)
    }

    pub(crate) fn reviewing(&self) -> Option<Operation> {
        self.choice
            .filter(|(_, until)| Instant::now() < *until)
            .map(|(op, _)| op)
    }
}

pub(super) fn attach(
    mut patch: Patch,
    root: &Path,
    git: &Git<'_>,
    intent: Option<Box<Intent>>,
) -> Patch {
    patch.intent = intent
        .filter(|intent| {
            !patch
                .lines
                .iter()
                .any(|line| line.starts_with("Binary files ") || line.starts_with("Submodule "))
                && snapshot(root, &patch.file).as_ref() == Some(&intent.input)
        })
        .map(|mut intent| {
            intent.hunks = hunks::Plan::read(root, git, &patch, &intent.input);
            intent
        });
    patch
}

impl Owner {
    pub fn review_root(&self) -> &Path {
        &self.root
    }
}

impl Changes {
    pub fn reviewing_change(&self) -> bool {
        self.patch
            .as_ref()
            .and_then(|p| p.intent.as_ref()?.reviewing())
            .is_some()
    }

    pub fn review_change(&mut self, choice: Option<Operation>) {
        let Some(patch) = self.patch.as_mut() else {
            return;
        };
        let Some(intent) = patch.intent.as_mut() else {
            return;
        };
        intent.choice = choice
            .filter(|op| intent.permits(&patch.file, *op))
            .map(|op| (op, Instant::now() + Duration::from_secs(45)));
        self.live.cancel(false);
    }

    pub fn confirm_change(&mut self, owner: &Owner, epoch: u64) {
        if !self.active(owner, epoch)
            || self.busy()
            || self.error.is_some()
            || !self.reviewing_change()
        {
            return;
        }
        let Some(list) = self.list.take() else { return };
        let Some(patch) = self.patch.take() else {
            return;
        };
        let root = owner.root.clone();
        self.live.cancel(true);
        self.spawn(move |stop| {
            execute(&root, list.stamp, patch, stop)?;
            run(&root, None, stop).map_err(|_| UNKNOWN)
        });
        if let Some(job) = self.job.as_mut() {
            job.write_chat = Some(owner.chat.clone());
        }
    }
}

fn execute(root: &Path, expected: Stamp, patch: Patch, stop: &AtomicBool) -> Check<()> {
    let intent = patch.intent.ok_or(CHANGED)?;
    let op = intent
        .reviewing()
        .filter(|op| intent.permits(&patch.file, *op))
        .ok_or(CHANGED)?;
    let source = Source::read(root)?;
    if expected != source.stamp || source.common != root.join(".git") {
        return Err(CHANGED);
    }
    let git = Git::new(root, &source, stop)?;
    let file = patch.file;
    let current = Patch::read(root, &git, file.clone(), intent.context)?;
    if current.lines != patch.lines
        || current.intent.as_ref().map(|i| &i.input) != Some(&intent.input)
        || !parse(&git.status()?)?.contains(&file)
    {
        return Err(CHANGED);
    }
    let verify = || {
        if stop.load(Ordering::Acquire)
            || intent.reviewing() != Some(op)
            || !plain_checkout(root, &git, &file.path)
            || snapshot(root, &file).as_ref() != Some(&intent.input)
        {
            return Err(CHANGED);
        }
        Ok(())
    };
    let path = &file.path;
    let before = entries(&git, path)?;
    match (&intent.input, op) {
        (Input::Current(snapshot), Operation::Discard) => {
            let (mode, oid) = entry(&git, path)?;
            if mode != snapshot.git_mode() {
                return Err(MANUAL);
            }
            let bytes = git.run(&["cat-file", "blob", &oid], MAX_PATCH)?;
            let saved = super::super::text::Text::decode(bytes.clone()).map_err(|_| MANUAL)?;
            if snapshot.text.encode(&saved.body).map_err(|_| MANUAL)? != bytes {
                return Err(MANUAL);
            }
            let lock = publish::Lock::acquire(root, &expected)?;
            lock.check(root, &expected)?;
            verify()?;
            disk::save(root, Path::new(path), snapshot, &saved.body).map_err(|_| UNKNOWN)?;
            return Ok(());
        }
        (Input::Current(_), Operation::StageHunk(header))
        | (Input::Index, Operation::UnstageHunk(header)) => {
            let plan = intent.hunks.as_ref().ok_or(CHANGED)?;
            if current.intent.as_ref().and_then(|i| i.hunks.as_ref()) != Some(plan) {
                return Err(CHANGED);
            }
            let (mode, bytes) = plan.apply(&git, path, header)?;
            let oid = stage_blob(&git, &bytes, root, &source, &verify)?;
            replace_entry(&git, path, mode, oid)?;
        }
        (Input::Current(snapshot), Operation::Stage) => {
            let bytes = snapshot
                .text
                .encode(&snapshot.text.body)
                .map_err(|_| MANUAL)?;
            if disk::read_regular(root, Path::new(path), MAX_PATCH as u64)
                .as_ref()
                .ok()
                != Some(&bytes)
            {
                return Err(CHANGED);
            }
            let oid = stage_blob(&git, &bytes, root, &source, &verify)?;
            replace_entry(&git, path, snapshot.git_mode(), oid)?;
        }
        (Input::Deleted, Operation::Stage) => {
            git.run(&["update-index", "--force-remove", "--", path], 1024)?;
        }
        (Input::Index, Operation::Unstage) => {
            if expected.head.is_some() {
                git.run(&["reset", "-q", "HEAD", "--", path], 1024)?;
            } else {
                git.run(&["update-index", "--force-remove", "--", path], 1024)?;
            }
        }
        _ => return Err(MANUAL),
    }
    let after = entries(&git, path)?;
    if before.0 != after.0 || before.1 == after.1 {
        return Err(CHANGED);
    }
    let updated = source::read(git.directory(), "index", 16 * 1024 * 1024)?.ok_or(MANUAL)?;
    let lock = publish::Lock::acquire(root, &expected)?;
    verify()?;
    lock.commit(root, &expected, &updated, verify)
}

fn replace_entry(git: &Git<'_>, path: &str, mode: &'static str, oid: String) -> Check<()> {
    git.run(
        &["update-index", "--add", "--cacheinfo", mode, &oid, path],
        1024,
    )?;
    if entry(git, path)? != (mode, oid) {
        return Err(MANUAL);
    }
    Ok(())
}

type Entries = (Vec<Vec<u8>>, Option<Vec<u8>>);
fn entries(git: &Git<'_>, path: &str) -> Check<Entries> {
    let rows = git.run(&["ls-files", "--stage", "-z"], 16 * 1024 * 1024)?;
    let mut other = Vec::new();
    let mut selected = None;
    for row in rows.split(|b| *b == 0).filter(|row| !row.is_empty()) {
        let at = row.iter().position(|b| *b == b'\t').ok_or(MANUAL)?;
        if &row[at + 1..] == path.as_bytes() {
            if selected.is_some() || !row[..at].ends_with(b" 0") {
                return Err(MANUAL);
            }
            selected = Some(row.to_vec());
        } else {
            other.push(row.to_vec());
        }
    }
    Ok((other, selected))
}

fn entry(git: &Git<'_>, path: &str) -> Check<(&'static str, String)> {
    let bytes = git.run(&["ls-files", "--stage", "-z", "--", path], 8192)?;
    let (info, listed) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|row| row.strip_suffix('\0'))
        .and_then(|row| row.split_once('\t'))
        .filter(|(_, p)| *p == path)
        .ok_or(CHANGED)?;
    if listed.is_empty() {
        return Err(MANUAL);
    }
    let (mode, oid) = info
        .strip_suffix(" 0")
        .and_then(|v| v.split_once(' '))
        .ok_or(MANUAL)?;
    let mode = match mode {
        "100644" => "100644",
        "100755" => "100755",
        _ => return Err(MANUAL),
    };
    Ok((mode, source::oid(oid)?))
}

// Construct the blob from the exact reviewed bytes. No worktree file, filter,
// project helper or pathspec is involved in preparing the object.
fn stage_blob(
    git: &Git<'_>,
    bytes: &[u8],
    root: &Path,
    source: &Source,
    verify: &impl Fn() -> Check<()>,
) -> Check<String> {
    let dir = git.directory();
    let objects = dir.join("objects");
    fs::create_dir(&objects).map_err(|_| MANUAL)?;
    let file: PathBuf = dir.join("reviewed-file");
    fs::write(&file, bytes).map_err(|_| MANUAL)?;
    let out = git.run_with_objects(
        &[
            "hash-object",
            "-w",
            "--no-filters",
            "--",
            file.to_str().ok_or(MANUAL)?,
        ],
        128,
        &objects,
    )?;
    let oid = source::oid(std::str::from_utf8(&out).map_err(|_| MANUAL)?.trim_end())?;
    let data = fs::read(objects.join(&oid[..2]).join(&oid[2..])).map_err(|_| MANUAL)?;
    if Source::read(root)?.stamp != source.stamp {
        return Err(CHANGED);
    }
    verify()?;
    publish::object(&source.objects, &oid, &data)?;
    if git.run(&["cat-file", "blob", &oid], MAX_PATCH)? != bytes {
        return Err(CHANGED);
    }
    Ok(oid)
}
