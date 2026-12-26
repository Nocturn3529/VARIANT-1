use super::super::{Change, Check, FILES, Git, MAX_PATCH, PREVIEW, Patch, Side, valid_path};
use super::{Commit, INVALID};
use std::{collections::BTreeMap, iter::Peekable, str::SplitTerminator};

const OPTIONS: [&str; 6] = [
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--ignore-submodules=all",
    "--find-renames",
    "-l200",
];
const MAX_OUTPUT: usize = 2 * 1024 * 1024;
const LIMIT: &str = "More than 2,000 changes. Choose fewer commits or review in Git.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Totals {
    pub added: u64,
    pub removed: u64,
    pub files: usize,
    pub binary: usize,
}

impl Totals {
    fn add(&mut self, other: Self) {
        self.added += other.added;
        self.removed += other.removed;
        self.files += other.files;
        self.binary += other.binary;
    }
}

struct Segment {
    original: Option<String>,
    parent: Option<String>,
    tip: String,
    heading: Option<String>,
}

pub(crate) struct File {
    pub change: Change,
    pub totals: Totals,
    segments: Vec<Segment>,
}

impl File {
    pub fn original(&self) -> Option<&str> {
        self.segments.iter().find_map(|s| s.original.as_deref())
    }

    pub(super) fn patch(&self, git: &Git<'_>, context: u16) -> Check<Patch> {
        if !matches!(context, 3 | 15 | 60 | 250 | 1000) {
            return Err(INVALID);
        }
        let mut combined = Patch {
            #[cfg(target_os = "macos")]
            intent: None,
            file: self.change.clone(),
            lines: Vec::new(),
            numbers: Vec::new(),
            added: 0,
            removed: 0,
        };
        let mut remaining = MAX_PATCH;
        let unified = format!("--unified={context}");
        for segment in &self.segments {
            let mut args = if segment.parent.is_some() {
                vec!["diff"]
            } else {
                vec!["diff-tree", "--root", "-r", "--no-commit-id"]
            };
            args.extend(OPTIONS);
            args.extend(["--patch", &unified]);
            if let Some(parent) = &segment.parent {
                args.push(parent);
            }
            args.extend([&segment.tip, "--"]);
            if let Some(old) = &segment.original {
                args.push(old);
            }
            args.push(&self.change.path);
            let raw = git.run(&args, remaining)?;
            remaining -= raw.len();
            let patch = Patch::parse(self.change.clone(), &raw, false)?;
            if let Some(header) = &segment.heading {
                remaining = remaining.checked_sub(header.len()).ok_or(PREVIEW)?;
                combined.lines.push(header.clone());
                combined.numbers.push([None, None]);
            }
            if combined.lines.len() + patch.lines.len() > 32000 {
                return Err(PREVIEW);
            }
            combined.added += patch.added;
            combined.removed += patch.removed;
            combined.lines.extend(patch.lines);
            combined.numbers.extend(patch.numbers);
        }
        if (combined.added as u64, combined.removed as u64)
            != (self.totals.added, self.totals.removed)
        {
            return Err(PREVIEW);
        }
        Ok(combined)
    }
}

pub(crate) struct Comparison {
    pub files: Vec<File>,
    pub totals: Totals,
    pub selected: bool,
    pub preview: Option<usize>,
}

#[derive(Default)]
struct Group(BTreeMap<String, File>);

impl Group {
    fn include(
        &mut self,
        rows: Vec<Row<'_>>,
        parent: Option<&str>,
        tip: &str,
        subject: Option<&str>,
    ) {
        for row in rows {
            let file = self.0.entry(row.path.to_owned()).or_insert_with(|| File {
                change: Change {
                    path: row.path.to_owned(),
                    status: row.status,
                    side: Side::Committed,
                },
                totals: Totals::default(),
                segments: Vec::new(),
            });
            if !file.segments.is_empty() {
                file.change.status = "Multiple";
            }
            file.totals.add(row.totals);
            file.segments.push(Segment {
                original: row.original.map(str::to_owned),
                parent: parent.map(str::to_owned),
                tip: tip.into(),
                heading: subject.map(|s| format!("Commit {} · {s}", &tip[..10])),
            });
        }
    }

    fn finish(self, selected: bool) -> Comparison {
        let mut totals = Totals::default();
        let mut files = Vec::with_capacity(self.0.len());
        for mut file in self.0.into_values() {
            file.totals.files = 1;
            file.totals.binary = file.totals.binary.min(1);
            totals.add(file.totals);
            files.push(file);
        }
        Comparison {
            files,
            totals,
            selected,
            preview: None,
        }
    }
}

struct Row<'a> {
    path: &'a str,
    original: Option<&'a str>,
    status: &'static str,
    totals: Totals,
}

type Fields<'a> = Peekable<SplitTerminator<'a, char>>;

fn fields(raw: &[u8]) -> Check<Fields<'_>> {
    let text = std::str::from_utf8(raw).map_err(|_| FILES)?;
    if !text.is_empty() && !text.ends_with('\0') {
        return Err(FILES);
    }
    Ok(text.split_terminator('\0').peekable())
}

fn path<'a>(parts: &mut Fields<'a>) -> Check<&'a str> {
    parts.next().filter(|s| valid_path(s)).ok_or(FILES)
}

fn rows<'a>(parts: &mut Fields<'a>, budget: &mut usize) -> Check<Vec<Row<'a>>> {
    let mut rows = Vec::new();
    while let Some(raw) = parts.next_if(|s| s.starts_with(':') || s.starts_with("\n:")) {
        *budget = budget.checked_sub(1).ok_or(LIMIT)?;
        let status = raw.rsplit_once(' ').ok_or(FILES)?.1;
        let status = match status {
            "A" => "Added",
            "D" => "Deleted",
            "M" => "Modified",
            "T" => "Type",
            s if s
                .strip_prefix('R')
                .is_some_and(|n| n.len() == 3 && n.parse::<u8>().is_ok_and(|v| v <= 100)) =>
            {
                "Renamed"
            }
            _ => return Err(FILES),
        };
        let original = if status == "Renamed" {
            Some(path(parts)?)
        } else {
            None
        };
        let path = path(parts)?;
        rows.push(Row {
            path,
            original,
            status,
            totals: Totals::default(),
        });
    }
    for row in &mut rows {
        let mut stat = parts.next().ok_or(FILES)?.splitn(3, '\t');
        let (Some(added), Some(removed), Some(name)) = (stat.next(), stat.next(), stat.next())
        else {
            return Err(FILES);
        };
        if let Some(original) = row.original {
            if !name.is_empty() || path(parts)? != original || path(parts)? != row.path {
                return Err(FILES);
            }
        } else if name != row.path {
            return Err(FILES);
        }
        let count = |s: &str| s.parse::<u32>().map(u64::from).map_err(|_| FILES);
        row.totals = if added == "-" && removed == "-" {
            Totals {
                files: 1,
                binary: 1,
                ..Totals::default()
            }
        } else {
            Totals {
                added: count(added)?,
                removed: count(removed)?,
                files: 1,
                binary: 0,
            }
        };
    }
    Ok(rows)
}

pub(super) fn branch(git: &Git<'_>, common: &str, tip: &str) -> Check<Comparison> {
    let mut args = vec!["diff", "--raw", "--numstat", "-z"];
    args.extend(OPTIONS);
    args.extend([common, tip, "--"]);
    let output = git.run(&args, MAX_OUTPUT)?;
    let mut data = fields(&output)?;
    let mut group = Group::default();
    let mut budget = 2000;
    group.include(rows(&mut data, &mut budget)?, Some(common), tip, None);
    if data.next().is_some() {
        return Err(FILES);
    }
    Ok(group.finish(false))
}

fn commits(
    git: &Git<'_>,
    commits: &[&Commit],
    mut read: impl FnMut(&Commit, Vec<Row<'_>>),
) -> Check<()> {
    let mut args = vec![
        "show",
        "--format=%x00%H%x00",
        "--no-walk=unsorted",
        "--root",
        "--diff-merges=first-parent",
        "--no-notes",
        "--no-show-signature",
        "--raw",
        "--numstat",
        "-z",
    ];
    args.extend(OPTIONS);
    args.extend(commits.iter().map(|c| c.oid.as_str()));
    args.push("--");
    let output = git.run(&args, MAX_OUTPUT)?;
    let mut data = fields(&output)?;
    let mut budget = 2000;
    for commit in commits {
        if data.next() != Some("")
            || data.next() != Some(commit.oid.as_str())
            || data.next() != Some("")
        {
            return Err(INVALID);
        }
        read(commit, rows(&mut data, &mut budget)?);
    }
    if data.next().is_some() {
        return Err(INVALID);
    }
    Ok(())
}

pub(super) fn totals(git: &Git<'_>, page: &[Commit]) -> Check<Vec<Totals>> {
    let mut totals = Vec::with_capacity(page.len());
    commits(git, &page.iter().collect::<Vec<_>>(), |_, rows| {
        let mut sum = Totals::default();
        for row in rows {
            sum.add(row.totals);
        }
        totals.push(sum);
    })?;
    Ok(totals)
}

pub(super) fn selected(git: &Git<'_>, selection: &[&Commit]) -> Check<Comparison> {
    let mut group = Group::default();
    commits(git, selection, |commit, rows| {
        group.include(
            rows,
            commit.parent.as_deref(),
            &commit.oid,
            Some(&commit.subject),
        )
    })?;
    Ok(group.finish(true))
}
