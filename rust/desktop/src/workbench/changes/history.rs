mod delta;
mod refs;
#[cfg(all(unix, test))]
mod tests;

use super::{CHANGED, Check, Git, Patch, Source, Stamp, printable, source};
pub(crate) use delta::{Comparison, Totals};
pub(crate) use refs::{Branch, Catalog};
use std::{
    collections::HashSet,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub(crate) const MAX_SELECTED: usize = 100;
pub(crate) const MAX_COMMITS: usize = 10_000;
const PAGE: usize = 50;
const INVALID: &str = "Couldn’t read this history safely. Check the repository and refresh.";
const BASE: &str = "Choose another base. These branches have no unique common ancestor.";
const TOO_MANY: &str = "More than 200 branch tips. Choose one branch to browse.";

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Range {
    #[default]
    Full,
    Unique,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Scope {
    pub tip: usize,
    pub base: Option<usize>,
    pub range: Range,
}

#[derive(Debug)]
pub(crate) struct Commit {
    pub oid: String,
    pub parent: Option<String>,
    pub merge: bool,
    pub author: String,
    pub date: String,
    pub subject: String,
    pub totals: Option<Totals>,
}

pub(crate) enum Action {
    Open,
    Browse(Scope),
    More,
    Branch,
    Selected,
    Preview(usize, u16),
}

#[derive(Default)]
pub(crate) struct History {
    stamp: Option<Stamp>,
    pub catalog: Catalog,
    pub scope: Scope,
    pub commits: Vec<Commit>,
    pub more: bool,
    pub common: Option<String>,
    pub count: Option<u64>,
    pub selected: Vec<usize>,
    anchor: Option<usize>,
    pub comparison: Option<Comparison>,
    pub patch: Option<Patch>,
    pub context: u16,
    pub error: Option<&'static str>,
}

fn checked_id(text: &str, width: usize) -> Check<String> {
    if text.len() != width || text.bytes().all(|c| c == b'0') {
        return Err(INVALID);
    }
    source::oid(text)
}

fn caption(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let mut shown = String::new();
    for c in chars.by_ref().take(limit) {
        shown.push(if printable(c) { c } else { '�' });
    }
    if chars.next().is_some() {
        shown.push('…');
    }
    shown
}

fn log(raw: &[u8], width: usize) -> Check<Vec<Commit>> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let parts = std::str::from_utf8(raw)
        .map_err(|_| INVALID)?
        .strip_suffix('\0')
        .ok_or(INVALID)?
        .split('\0')
        .take(5 * (PAGE + 1) + 1)
        .collect::<Vec<_>>();
    if parts.len() > 5 * (PAGE + 1) {
        return Err(INVALID);
    }
    let mut seen = HashSet::new();
    parts
        .chunks(5)
        .map(|chunk| {
            let [oid, parents, author, seconds, subject] = *chunk else {
                return Err(INVALID);
            };
            let oid = checked_id(oid, width)?;
            if !seen.insert(oid.clone()) {
                return Err(INVALID);
            }
            let mut parent = None;
            let mut merge = false;
            for id in parents.split_ascii_whitespace() {
                let id = checked_id(id, width)?;
                if parent.is_some() {
                    merge = true;
                } else {
                    parent = Some(id);
                }
            }
            let seconds = seconds.parse::<i64>().map_err(|_| INVALID)?;
            let date = chrono::DateTime::from_timestamp_secs(seconds)
                .ok_or(INVALID)?
                .format("%Y-%m-%d %H:%M UTC")
                .to_string();
            Ok(Commit {
                oid,
                parent,
                merge,
                author: caption(author, 128),
                date,
                subject: caption(subject, 512),
                totals: None,
            })
        })
        .collect()
}

impl History {
    pub fn toggle(&mut self, index: usize, extend: bool) {
        self.select(index, extend, None);
    }

    pub fn extend_visible(&mut self, index: usize, visible: &[usize]) {
        self.select(index, true, Some(visible));
    }

    fn select(&mut self, index: usize, extend: bool, visible: Option<&[usize]>) {
        let shown = |i: &usize| visible.is_none_or(|rows| rows.binary_search(i).is_ok());
        if index >= self.commits.len() || !shown(&index) {
            return;
        }
        let mut next = self.selected.clone();
        if let Some(anchor) = self.anchor.filter(|i| extend && shown(i)) {
            next.extend(
                (anchor.min(index)..=anchor.max(index))
                    .filter(shown)
                    .take(MAX_SELECTED + 1),
            );
        } else if next.contains(&index) {
            next.retain(|i| *i != index);
        } else {
            next.push(index);
        }
        next.sort_unstable();
        next.dedup();
        if next.len() > MAX_SELECTED {
            self.error = Some("Select up to 100 commits at a time.");
            return;
        }
        self.selected = next;
        self.anchor = Some(index);
        self.error = None;
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
        self.error = None;
    }

    pub(super) fn load(&mut self, root: &Path, action: Action, cancel: &AtomicBool) {
        self.error = None;
        if matches!(action, Action::Open) {
            *self = Self::default();
        }
        if let Err(message) = self.read(root, action, cancel) {
            if message == CHANGED {
                *self = Self::default();
            }
            self.error = Some(message);
        }
    }

    fn read(&mut self, root: &Path, action: Action, cancel: &AtomicBool) -> Check<()> {
        let unavailable = |message| {
            if self.stamp.is_some() {
                CHANGED
            } else {
                message
            }
        };
        let source = Source::read(root).map_err(unavailable)?;
        let git = Git::new(root, &source, cancel)?;
        let catalog = Catalog::read(&source, cancel).map_err(unavailable)?;
        if matches!(action, Action::Open) {
            self.scope.tip = catalog
                .branches
                .iter()
                .position(|b| b.current)
                .unwrap_or_default();
            self.scope.base = catalog.default_base;
            if self.scope.base.is_some_and(|i| i != self.scope.tip) {
                self.scope.range = Range::Unique;
            }
            self.catalog = catalog;
            self.stamp = Some(source.stamp.clone());
        } else if self.stamp.as_ref() != Some(&source.stamp) || self.catalog != catalog {
            return Err(CHANGED);
        }
        let result = self.apply(&git, action);
        if cancel.load(Ordering::Acquire) {
            return Err(CHANGED);
        }
        let stable = Source::read(root).is_ok_and(|again| {
            again.stamp == source.stamp
                && Catalog::read(&again, cancel).is_ok_and(|c| c == self.catalog)
        });
        if !stable {
            return Err(CHANGED);
        }
        result
    }

    fn apply(&mut self, git: &Git<'_>, action: Action) -> Check<()> {
        match action {
            Action::Open if self.catalog.branches.is_empty() => return Ok(()),
            Action::Open => self.set_scope(git, self.scope)?,
            Action::Browse(scope) => self.set_scope(git, scope)?,
            Action::More if self.more && self.commits.len() < MAX_COMMITS => (),
            Action::More => return Err(CHANGED),
            Action::Branch | Action::Selected => {
                let changes = if matches!(action, Action::Branch) {
                    let common = self.common.as_deref().ok_or(BASE)?;
                    let tip = &self
                        .catalog
                        .branches
                        .get(self.scope.tip)
                        .ok_or(CHANGED)?
                        .oid;
                    delta::branch(git, common, tip)?
                } else {
                    if !(1..=MAX_SELECTED).contains(&self.selected.len()) {
                        return Err(INVALID);
                    }
                    let rows = self
                        .selected
                        .iter()
                        .map(|&i| self.commits.get(i).ok_or(CHANGED))
                        .collect::<Check<Vec<_>>>()?;
                    delta::selected(git, &rows)?
                };
                self.patch = None;
                self.comparison = Some(changes);
                return Ok(());
            }
            Action::Preview(index, context) => {
                let comparison = self.comparison.as_mut().ok_or(CHANGED)?;
                let file = comparison.files.get(index).ok_or(CHANGED)?;
                self.patch = Some(file.patch(git, context)?);
                comparison.preview = Some(index);
                self.context = context;
                return Ok(());
            }
        }
        self.page(git)
    }

    fn set_scope(&mut self, git: &Git<'_>, scope: Scope) -> Check<()> {
        let branches = &self.catalog.branches;
        let tip = &branches.get(scope.tip).ok_or(CHANGED)?.oid;
        let mut common = None;
        let mut count = None;
        if let Some(base) = scope.base {
            let base = &branches.get(base).ok_or(CHANGED)?.oid;
            let raw = git.run(&["merge-base", "--all", base, tip], 4096);
            if let Some(id) = raw.ok().and_then(|raw| {
                let line = std::str::from_utf8(&raw).ok()?.strip_suffix('\n')?;
                checked_id(line, tip.len()).ok()
            }) {
                let value = git.run(&["rev-list", "--count", tip, &format!("^{id}"), "--"], 64)?;
                count = Some(
                    std::str::from_utf8(&value)
                        .map_err(|_| INVALID)?
                        .trim()
                        .parse()
                        .map_err(|_| INVALID)?,
                );
                common = Some(id);
            }
        }
        self.clear_selection();
        self.commits.clear();
        self.more = false;
        self.patch = None;
        self.comparison = None;
        self.scope = scope;
        self.common = common;
        self.count = count;
        if self.common.is_none() && self.scope.base.is_some() {
            self.error = Some(BASE);
        }
        if self.common.is_none() && self.scope.range == Range::Unique {
            self.scope.range = Range::Full;
        }
        Ok(())
    }

    fn page(&mut self, git: &Git<'_>) -> Check<()> {
        let branches = &self.catalog.branches;
        let tip = &branches.get(self.scope.tip).ok_or(CHANGED)?.oid;
        let skip = format!("--skip={}", self.commits.len());
        let take = format!("--max-count={}", PAGE + 1);
        let mut args = vec![
            "log",
            "--topo-order",
            "--no-show-signature",
            "--no-decorate",
            "--no-notes",
            "--no-color",
            "--format=%H%x00%P%x00%an%x00%ct%x00%s",
            "-z",
            &take,
            &skip,
        ];
        let exclude;
        if self.scope.range == Range::All {
            let mut seen = HashSet::new();
            for branch in branches {
                if seen.insert(&branch.oid) {
                    if seen.len() > 200 {
                        return Err(TOO_MANY);
                    }
                    args.push(&branch.oid);
                }
            }
        } else {
            args.push(tip);
            if self.scope.range == Range::Unique {
                exclude = format!("^{}", self.common.as_deref().ok_or(BASE)?);
                args.push(&exclude);
            }
        }
        args.push("--");
        let mut page = log(&git.run(&args, 2 * 1024 * 1024)?, tip.len())?;
        let more = page.len() > PAGE;
        page.truncate(PAGE);
        let old = self
            .commits
            .iter()
            .map(|r| r.oid.as_str())
            .collect::<HashSet<_>>();
        if page.iter().any(|r| old.contains(r.oid.as_str())) {
            return Err(CHANGED);
        }
        if !page.is_empty() {
            let stats = delta::totals(git, &page);
            if let Ok(rows) = stats {
                for (commit, totals) in page.iter_mut().zip(rows) {
                    commit.totals = Some(totals);
                }
            }
        }
        self.commits.extend(page);
        self.more = more;
        Ok(())
    }
}
