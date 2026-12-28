#[cfg(target_os = "macos")]
pub(crate) mod actions;
mod git;
mod live;
pub(crate) use live::Jump;
pub(crate) mod history;
#[cfg(any(test, windows))]
mod names;
mod source;
#[cfg(all(test, unix))]
mod tests;
#[cfg(windows)]
mod windows;

use super::{Owner, disk};
use git::Git;
use source::{Source, Stamp};
use std::{
    collections::HashSet,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError, channel},
    },
};

type Check<T> = Result<T, &'static str>;
const CHANGED: &str = "The project changed. Refresh to review the current changes.";
const UNAVAILABLE: &str = "This project folder is unavailable. Check the folder and refresh.";
const FILES: &str = "Some changes can’t be listed safely. Review this project in Git.";
const MAX_PATCH: usize = 512 * 1024;
const PREVIEW: &str =
    "Preview requires a regular UTF-8 text file with no hidden controls and a diff up to 512 KiB.";

fn printable(c: char) -> bool {
    !c.is_control() && !matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
}

fn plain(text: &str) -> bool {
    text.chars().all(printable)
}

fn valid_path(path: &str) -> bool {
    #[cfg(windows)]
    if !names::relative(path) {
        return false;
    }
    path.len() <= 4096
        && plain(path)
        && path
            .split('/')
            .all(|s| !matches!(s, "" | "." | "..") && !s.eq_ignore_ascii_case(".git"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Side {
    Working,
    Staged,
    Committed,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Change {
    pub path: String,
    pub side: Side,
    pub status: &'static str,
}

fn parse(raw: &[u8]) -> Check<Vec<Change>> {
    let data = std::str::from_utf8(raw).map_err(|_| FILES)?;
    if !data.is_empty() && !data.ends_with('\0') {
        return Err(FILES);
    }
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for row in data.split_terminator('\0') {
        let pair = row.get(..2).filter(|s| s.is_ascii()).ok_or(FILES)?;
        let path = row[2..]
            .strip_prefix(' ')
            .filter(|s| {
                valid_path(s) || (pair == "??" && s.strip_suffix('/').is_some_and(valid_path))
            })
            .ok_or(FILES)?;
        if !seen.insert(path) || pair == "  " {
            return Err(FILES);
        }
        let add = |side, status| Change {
            path: path.to_string(),
            side,
            status,
        };
        match pair {
            "??" if path.ends_with('/') => rows.push(add(Side::Working, "Nested")),
            "??" => rows.push(add(Side::Working, "New")),
            "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU" => {
                rows.push(add(Side::Working, "Conflict"))
            }
            _ => {
                for (index, side) in [(1, Side::Working), (0, Side::Staged)] {
                    let status = match pair.as_bytes()[index] {
                        b'M' => "Modified",
                        b'A' => "Added",
                        b'D' => "Deleted",
                        b'T' => "Type",
                        b' ' => continue,
                        _ => return Err(FILES),
                    };
                    rows.push(add(side, status));
                }
            }
        }
        if rows.len() > 2000 {
            return Err("More than 2,000 changes. Review this project in Git.");
        }
    }
    rows.sort_by_key(|r| r.side == Side::Staged);
    Ok(rows)
}

pub(crate) struct List {
    stamp: Stamp,
    pub rows: Vec<Change>,
}
impl List {
    pub fn branch(&self) -> &str {
        &self.stamp.branch
    }
    pub fn initial(&self) -> bool {
        self.stamp.head.is_none()
    }
}

pub(crate) struct Patch {
    #[cfg(target_os = "macos")]
    pub(crate) intent: Option<Box<actions::Intent>>,
    pub file: Change,
    pub lines: Vec<String>,
    pub numbers: Vec<[Option<u32>; 2]>,
    pub added: usize,
    pub removed: usize,
}

fn line_numbers(lines: &[String], untracked: bool) -> Check<Vec<[Option<u32>; 2]>> {
    let mut current = untracked.then_some([0u32, 1u32]);
    let mut numbers = Vec::with_capacity(lines.len());
    for line in lines {
        let mut pair = [None, None];
        if let Some(header) = line.strip_prefix("@@ -") {
            let range = header.split_once(" @@").ok_or(PREVIEW)?.0;
            let (before, after) = range.split_once(" +").ok_or(PREVIEW)?;
            let start = |s: &str| {
                s.split(',')
                    .next()
                    .and_then(|v| v.parse::<u32>().ok())
                    .ok_or(PREVIEW)
            };
            current = Some([start(before)?, start(after)?]);
        } else if let Some(cursor) = current.as_mut() {
            let prefix = line.as_bytes().first().copied();
            if matches!(prefix, Some(b' ' | b'+' | b'-')) {
                for (i, skip) in b"+-".iter().copied().enumerate() {
                    if prefix != Some(skip) {
                        pair[i] = Some(cursor[i]);
                        cursor[i] = cursor[i].checked_add(1).ok_or(PREVIEW)?;
                    }
                }
            }
        }
        numbers.push(pair);
    }
    Ok(numbers)
}

impl Patch {
    fn read(root: &Path, git: &Git<'_>, file: Change, context: usize) -> Check<Self> {
        if file.status == "Nested" {
            return Err("Open the nested repository as its own project.");
        }
        if file.status == "Conflict" {
            return Err("Resolve this merge conflict in Git, then refresh.");
        }
        #[cfg(target_os = "macos")]
        let intent = actions::Intent::read(root, git, &file, context);
        let untracked = file.status == "New";
        let raw = if untracked {
            disk::read_regular(root, Path::new(&file.path), MAX_PATCH as u64)
                .map_err(|_| PREVIEW)?
        } else {
            git.patch(&file, context)?
        };
        let patch = Self::parse(file, &raw, untracked)?;
        #[cfg(target_os = "macos")]
        let patch = actions::attach(patch, root, git, intent);
        Ok(patch)
    }

    fn parse(file: Change, raw: &[u8], untracked: bool) -> Check<Self> {
        let text = std::str::from_utf8(raw).map_err(|_| PREVIEW)?;
        if !untracked
            && text
                .lines()
                .filter(|line| line.starts_with("diff --git "))
                .count()
                != 1
        {
            return Err(CHANGED);
        }
        let mut lines = Vec::new();
        let (mut added, mut removed) = (0, 0);
        let mut hunk = untracked;
        for line in text.lines() {
            if line.len() > 8192 || lines.len() >= 32000 || !line.split('\t').all(plain) {
                return Err(PREVIEW);
            }
            let item = if untracked {
                format!("+{line}")
            } else {
                line.to_string()
            };
            if item.starts_with("@@ ") {
                hunk = true;
            }
            if hunk {
                added += usize::from(item.starts_with('+'));
                removed += usize::from(item.starts_with('-'));
            }
            if hunk
                || !["diff --git ", "index ", "--- ", "+++ "]
                    .iter()
                    .any(|p| item.starts_with(p))
            {
                lines.push(item);
            }
        }
        if untracked && !text.is_empty() && !text.ends_with('\n') {
            lines.push("\\ No newline at end of file".into());
        }
        if lines.is_empty() && !untracked {
            return Err(CHANGED);
        }
        Ok(Self {
            file,
            #[cfg(target_os = "macos")]
            intent: None,
            numbers: line_numbers(&lines, untracked)?,
            lines,
            added,
            removed,
        })
    }
}

enum View {
    List(List),
    Patch(Patch),
    Refreshed(Box<live::Update>, usize),
    History(Box<history::History>),
}

fn run(root: &Path, requested: Option<(Stamp, Change, usize)>, cancel: &AtomicBool) -> Check<View> {
    let source = Source::read(root)?;
    if requested
        .as_ref()
        .is_some_and(|(stamp, _, _)| *stamp != source.stamp)
    {
        return Err(CHANGED);
    }
    let git = Git::new(root, &source, cancel)?;
    #[cfg(windows)]
    if Source::read(root)?.stamp != source.stamp {
        return Err(CHANGED);
    }
    let rows = parse(&git.status()?)?;
    let result = if let Some((_, file, context)) = requested {
        if !rows.contains(&file) {
            return Err(CHANGED);
        }
        View::Patch(Patch::read(root, &git, file, context)?)
    } else {
        View::List(List {
            stamp: source.stamp.clone(),
            rows,
        })
    };
    if cancel.load(Ordering::Acquire) || Source::read(root)?.stamp != source.stamp {
        return Err(CHANGED);
    }
    Ok(result)
}

struct Job {
    cancel: Arc<AtomicBool>,
    rx: Receiver<Check<View>>,
    write_chat: Option<String>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

#[derive(Default)]
pub(crate) struct Changes {
    pub open: bool,
    pub live: live::Live,
    owner: Option<Owner>,
    epoch: u64,
    job: Option<Job>,
    pub notice: Option<&'static str>,
    pub list: Option<List>,
    pub patch: Option<Patch>,
    pub history: Option<Box<history::History>>,
    pub error: Option<&'static str>,
}

impl Changes {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub(super) fn write_chat(&self) -> Option<&str> {
        self.job.as_ref()?.write_chat.as_deref()
    }

    pub fn active(&self, owner: &Owner, epoch: u64) -> bool {
        self.open && self.epoch == epoch && self.owner.as_ref() == Some(owner)
    }

    pub fn request(&mut self, owner: &Owner, epoch: u64, selection: Option<usize>) {
        if self.busy() || !self.open || epoch == 0 {
            return;
        }
        let requested = if let Some(index) = selection {
            if !self.active(owner, epoch) {
                return;
            }
            let Some(list) = self.list.as_ref() else {
                return;
            };
            let Some(change) = list.rows.get(index) else {
                return;
            };
            Some((list.stamp.clone(), change.clone(), self.live.context()))
        } else {
            self.list = None;
            None
        };
        self.live.cancel(selection.is_none());
        self.history = None;
        self.epoch = epoch;
        self.owner = Some(owner.clone());
        self.patch = None;
        self.error = None;
        let root = owner.root.clone();
        self.spawn(move |abort| run(&root, requested, abort));
    }

    pub fn browse(&mut self, owner: &Owner, epoch: u64, action: history::Action) {
        if self.busy() || epoch == 0 || !self.active(owner, epoch) {
            return;
        }
        let root = owner.root.clone();
        self.live.cancel(true);
        let mut history = self.history.take().unwrap_or_default();
        self.patch = None;
        self.error = None;
        self.spawn(move |abort| {
            history.load(&root, action, abort);
            Ok(View::History(history))
        });
    }

    fn spawn(&mut self, work: impl FnOnce(&AtomicBool) -> Check<View> + Send + 'static) {
        let (tx, rx) = channel();
        let job = Job {
            cancel: Arc::default(),
            rx,
            write_chat: None,
        };
        let abort = job.cancel.clone();
        if std::thread::Builder::new()
            .name("project-changes".into())
            .spawn(move || {
                let _ = tx.send(work(&abort));
            })
            .is_ok()
        {
            self.job = Some(job);
        } else {
            self.error = Some(UNAVAILABLE);
        }
    }

    pub fn poll(&mut self, owner: Option<&Owner>, epoch: u64) {
        let active = owner.is_some_and(|o| self.active(o, epoch));
        if !active && self.owner.is_some() {
            // Cancel stale work, but retain an approved write until the worker
            // releases its index lock and reports a terminal outcome. Removing
            // the owner here also prevents a later reopen inheriting the view.
            let job = self.job.take().filter(|j| j.write_chat.is_some());
            if let Some(pending) = &job {
                pending.cancel.store(true, Ordering::Release);
            }
            *self = Self {
                open: self.open,
                job,
                notice: self.notice,
                ..Self::default()
            };
        }
        let Some(job) = &self.job else {
            return;
        };
        let result = job.rx.try_recv();
        if !active {
            self.notice = Some(match result {
                Err(TryRecvError::Empty) => return,
                Ok(Ok(_)) => "The approved Git change finished in the previous project.",
                _ => "Git change unconfirmed. Check the previous project before retrying.",
            });
            self.job = None;
            return;
        }
        match result {
            Ok(Ok(View::History(history))) => self.history = Some(history),
            Ok(Ok(View::List(list))) => self.list = Some(list),
            Ok(Ok(View::Refreshed(update, context))) => self.accept_update(*update, context),
            Ok(Ok(View::Patch(patch))) => {
                if self
                    .live
                    .held
                    .as_ref()
                    .is_some_and(|p| p.file == patch.file)
                {
                    self.live.held = None;
                }
                self.patch = Some(patch);
            }
            Ok(Err(issue)) => self.error = Some(issue),
            Err(TryRecvError::Disconnected) if job.write_chat.is_some() => {
                self.error = Some("Git change unconfirmed. Check the project before retrying.");
            }
            Err(TryRecvError::Disconnected) => self.error = Some(UNAVAILABLE),
            Err(TryRecvError::Empty) => return,
        }
        self.job = None;
    }
}
