use anyhow::{ensure, Context, Result};
use std::ops::Range;
use std::str::SplitInclusive;

const CONTEXT: usize = 3;
const MAX_EDITS: usize = 384;
const SEARCH_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone)]
struct Edit {
    old: Range<usize>,
    new: Range<usize>,
}

#[derive(Clone, Copy)]
struct Cursor<'a> {
    old: &'a str,
    new: &'a str,
    x: usize,
    y: usize,
    parent: Option<usize>,
}

fn line<'a>(text: &'a str, budget: &mut usize) -> Option<&'a str> {
    let next = text.split_inclusive('\n').next()?;
    *budget = budget.checked_sub(next.len())?;
    Some(next)
}

fn edits(mut tail: usize, trace: &[(Option<usize>, Edit)]) -> Vec<Edit> {
    let mut result: Vec<Edit> = Vec::new();
    loop {
        let (parent, change) = &trace[tail];
        match result.last_mut() {
            Some(next) if next.old.start == change.old.end => {
                next.old.start = change.old.start;
                next.new.start = change.new.start;
            }
            _ => result.push(change.clone()),
        }
        let Some(index) = parent else { break };
        tail = *index;
    }
    result.reverse();
    result
}

fn sparse(start: Cursor<'_>, mut budget: usize) -> Option<Vec<Edit>> {
    let mut frontier = vec![Some(start)];
    let mut trace = Vec::new();
    for distance in 1..=MAX_EDITS {
        let mut next = Vec::with_capacity(distance + 1);
        for removed in 0..=distance {
            let delete = removed
                .checked_sub(1)
                .and_then(|i| frontier[i])
                .filter(|p| !p.old.is_empty());
            let insert = frontier
                .get(removed)
                .copied()
                .flatten()
                .filter(|p| !p.new.is_empty());
            let (mut p, deleting) = match (delete, insert) {
                (Some(left), Some(right)) if left.x < right.x => (right, false),
                (Some(left), _) => (left, true),
                (_, Some(right)) => (right, false),
                _ => {
                    next.push(None);
                    continue;
                }
            };
            let (x, y) = (p.x, p.y);
            if deleting {
                p.old = &p.old[line(p.old, &mut budget)?.len()..];
                p.x += 1;
            } else {
                p.new = &p.new[line(p.new, &mut budget)?.len()..];
                p.y += 1;
            }
            trace.push((
                p.parent,
                Edit {
                    old: x..p.x,
                    new: y..p.y,
                },
            ));
            p.parent = Some(trace.len() - 1);
            while !p.old.is_empty() && !p.new.is_empty() {
                let a = line(p.old, &mut budget)?;
                let b = line(p.new, &mut budget)?;
                if a != b {
                    break;
                }
                p.old = &p.old[a.len()..];
                p.new = &p.new[b.len()..];
                p.x += 1;
                p.y += 1;
            }
            if p.old.is_empty() && p.new.is_empty() {
                return Some(edits(trace.len() - 1, &trace));
            }
            next.push(Some(p));
        }
        frontier = next;
    }
    None
}

fn common<'a>(
    a: impl Iterator<Item = &'a str>,
    b: impl Iterator<Item = &'a str>,
) -> (usize, usize) {
    a.zip(b)
        .take_while(|(left, right)| left == right)
        .fold((0, 0), |(count, bytes), (left, _)| {
            (count + 1, bytes + left.len())
        })
}

fn changes(old: &str, new: &str, old_len: usize, new_len: usize) -> Vec<Edit> {
    let (prefix, offset) = common(old.split_inclusive('\n'), new.split_inclusive('\n'));
    let (old, new) = (&old[offset..], &new[offset..]);
    let (suffix, bytes) = common(
        old.split_inclusive('\n').rev(),
        new.split_inclusive('\n').rev(),
    );
    let start = Cursor {
        old: &old[..old.len() - bytes],
        new: &new[..new.len() - bytes],
        x: prefix,
        y: prefix,
        parent: None,
    };
    if !start.old.is_empty() && !start.new.is_empty() && old_len.abs_diff(new_len) <= MAX_EDITS {
        if let Some(found) = sparse(start, SEARCH_BYTES) {
            return found;
        }
    }
    vec![Edit {
        old: prefix..old_len - suffix,
        new: prefix..new_len - suffix,
    }]
}

fn range(start: usize, end: usize) -> String {
    match end - start {
        0 => format!("{start},0"),
        1 => (start + 1).to_string(),
        len => format!("{},{len}", start + 1),
    }
}

struct Diff {
    text: String,
    limit: usize,
}

impl Diff {
    fn push(&mut self, value: &str) -> Result<()> {
        ensure!(
            value.len() <= self.limit - self.text.len(),
            "unified diff exceeds the {}-byte limit",
            self.limit
        );
        self.text.try_reserve(value.len())?;
        self.text.push_str(value);
        Ok(())
    }

    fn row(&mut self, prefix: &str, value: &str) -> Result<()> {
        self.push(prefix)?;
        self.push(value)?;
        if !value.ends_with('\n') {
            self.push("\n\\ No newline at end of file\n")?;
        }
        Ok(())
    }

    fn shared(
        &mut self,
        a: &mut SplitInclusive<'_, char>,
        b: &mut SplitInclusive<'_, char>,
        count: usize,
        show: bool,
    ) -> Result<()> {
        for _ in 0..count {
            let value = a.next().context("missing diff context")?;
            ensure!(b.next() == Some(value), "mismatched diff context");
            if show {
                self.row(" ", value)?;
            }
        }
        Ok(())
    }
}

pub(super) fn unified(
    path: &str,
    before: Option<&str>,
    after: Option<&str>,
    limit: usize,
) -> Result<String> {
    if before == after {
        return Ok(String::new());
    }
    ensure!(
        !path.contains(['\r', '\n', '\0']),
        "invalid unified diff path"
    );
    let mut out = Diff {
        text: String::new(),
        limit,
    };
    out.push("--- ")?;
    out.push(if before.is_some() { path } else { "/dev/null" })?;
    out.push("\n+++ ")?;
    out.push(if after.is_some() { path } else { "/dev/null" })?;
    out.push("\n")?;
    let (old, new) = (before.unwrap_or_default(), after.unwrap_or_default());
    if old == new {
        return Ok(out.text);
    }
    ensure!(
        old.len().abs_diff(new.len()) <= limit - out.text.len(),
        "unified diff exceeds the {limit}-byte limit"
    );
    let mut a = old.split_inclusive('\n');
    let mut b = new.split_inclusive('\n');
    let (old_len, new_len) = (a.clone().count(), b.clone().count());
    let edits = changes(old, new, old_len, new_len);
    let mut pos = 0;
    for group in edits.chunk_by(|left, right| right.old.start - left.old.end <= CONTEXT * 2) {
        let first = &group[0];
        let last = &group[group.len() - 1];
        let old_start = first.old.start.saturating_sub(CONTEXT);
        let new_start = first.new.start.saturating_sub(CONTEXT);
        let old_end = old_len.min(last.old.end + CONTEXT);
        let new_end = new_len.min(last.new.end + CONTEXT);
        out.push(&format!(
            "@@ -{} +{} @@\n",
            range(old_start, old_end),
            range(new_start, new_end)
        ))?;
        out.shared(&mut a, &mut b, old_start - pos, false)?;
        pos = old_start;
        for change in group {
            out.shared(&mut a, &mut b, change.old.start - pos, true)?;
            for _ in change.old.clone() {
                out.row("-", a.next().context("missing diff deletion")?)?;
            }
            for _ in change.new.clone() {
                out.row("+", b.next().context("missing diff insertion")?)?;
            }
            pos = change.old.end;
        }
        out.shared(&mut a, &mut b, old_end - pos, true)?;
        pos = old_end;
    }
    ensure!(a.eq(b), "mismatched unified diff suffix");
    Ok(out.text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_range(text: &str) -> (usize, usize) {
        let (offset, count) = text.split_once(',').unwrap_or((text, "1"));
        let count = count.parse().unwrap();
        (
            offset.parse::<usize>().unwrap() - usize::from(count != 0),
            count,
        )
    }

    fn reconstruct(old: &str, diff: &str) -> String {
        if diff.is_empty() {
            return old.to_owned();
        }
        let mut patch = diff.split_inclusive('\n').peekable();
        assert!(patch.next().unwrap().starts_with("--- "));
        assert!(patch.next().unwrap().starts_with("+++ "));
        let mut source = old.split_inclusive('\n');
        let mut result = String::new();
        let (mut x, mut y) = (0, 0);
        while let Some(header) = patch.next() {
            let (a, b) = header
                .strip_prefix("@@ -")
                .unwrap()
                .strip_suffix(" @@\n")
                .unwrap()
                .split_once(" +")
                .unwrap();
            let (start, removed) = parse_range(a);
            let (dest, inserted) = parse_range(b);
            assert!(start >= x);
            for _ in x..start {
                result.push_str(source.next().unwrap());
                y += 1;
            }
            x = start;
            assert_eq!(dest, y);
            while x < start + removed || y < dest + inserted {
                let (tag, mut text) = patch.next().unwrap().split_at(1);
                assert!(matches!(tag, " " | "-" | "+"));
                if patch
                    .next_if_eq(&"\\ No newline at end of file\n")
                    .is_some()
                {
                    text = text.strip_suffix('\n').unwrap();
                }
                if tag != "+" {
                    assert_eq!(source.next().unwrap(), text);
                    x += 1;
                }
                if tag != "-" {
                    result.push_str(text);
                    y += 1;
                }
            }
            assert_eq!((x, y), (start + removed, dest + inserted));
        }
        result.extend(source);
        result
    }

    #[test]
    fn empty_files_are_distinct_from_unchanged_or_absent() -> Result<()> {
        assert_eq!(unified("/a", None, None, 0)?, "");
        assert_eq!(unified("/a", Some("a"), Some("a"), 0)?, "");
        assert_eq!(
            unified("/a", None, Some(""), 30)?,
            "--- /dev/null\n+++ /a\n"
        );
        assert_eq!(
            unified("/a", Some(""), None, 30)?,
            "--- /a\n+++ /dev/null\n"
        );
        assert_eq!(
            unified("/a", None, Some("x\n"), 50)?,
            "--- /dev/null\n+++ /a\n@@ -0,0 +1 @@\n+x\n"
        );
        assert_eq!(
            unified("/a", Some("x\n"), None, 50)?,
            "--- /a\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n"
        );
        assert!(unified("/a\n+++ /b", None, Some("x"), 512).is_err());
        Ok(())
    }

    #[test]
    fn limits_count_utf8_headers_and_missing_newline_markers() -> Result<()> {
        let old = "A\r\nold\nβ";
        let new = "A\r\nनयाँ\r\nβ";
        let make = |limit| unified("/世界 file", Some(old), Some(new), limit);
        let expected = "--- /世界 file\n+++ /世界 file\n@@ -1,3 +1,3 @@\n A\r\n-old\n+नयाँ\r\n β\n\\ No newline at end of file\n";
        assert_eq!(make(expected.len())?, expected);
        for limit in 0..expected.len() {
            assert!(make(limit).is_err());
        }
        assert_eq!(reconstruct(old, expected), new);
        let old = "a\rb\r";
        let new = "a\rb";
        let diff = unified("/a", Some(old), Some(new), 512)?;
        assert_eq!(diff.matches("\\ No newline at end of file\n").count(), 2);
        assert_eq!(reconstruct(old, &diff), new);
        Ok(())
    }

    #[test]
    fn sparse_large_insert_delete_and_replacement_reconstruct_exactly() -> Result<()> {
        let old = (0..120_000)
            .map(|n| format!("row {n}\r\n"))
            .collect::<String>();
        let new = old
            .replace("row 100\r\n", "new\nrow 100\r\n")
            .replace("row 90000\r\n", "")
            .replace("row 119999\r\n", "@@ -1 +3 @@\n--- before\n+++ after");
        let diff = unified("/a", Some(&old), Some(&new), 512)?;
        assert!(diff.contains("@@ -98,6 +98,7 @@\n"));
        assert!(diff.contains("@@ -89998,7 +89999,6 @@\n"));
        assert!(diff.contains("@@ -119997,4 +119997,6 @@\n"));
        assert_eq!(reconstruct(&old, &diff), new);
        let reverse = unified("/a", Some(&new), Some(&old), 512)?;
        assert_eq!(reconstruct(&new, &reverse), old);
        Ok(())
    }

    #[test]
    fn context_is_merged_only_when_three_line_windows_touch() -> Result<()> {
        for gap in 0..=12 {
            let middle = "same\n".repeat(gap);
            let old = format!("old\n{middle}gone\n");
            let new = format!("new\n{middle}added\n");
            let diff = unified("/a", Some(&old), Some(&new), 512)?;
            assert_eq!(diff.matches("@@ -").count(), if gap > 6 { 2 } else { 1 });
            assert_eq!(reconstruct(&old, &diff), new);
        }
        Ok(())
    }

    #[test]
    fn dense_changes_fall_back_to_full_literal_evidence_or_an_error() -> Result<()> {
        let old = "unchanged\n".repeat(10_000) + &"old\n".repeat(400);
        let new = "unchanged\n".repeat(10_000) + &"new\n".repeat(400);
        let diff = unified("/a", Some(&old), Some(&new), 4200)?;
        assert_eq!(diff.matches("-old\n").count(), 400);
        assert_eq!(diff.matches("+new\n").count(), 400);
        assert_eq!(reconstruct(&old, &diff), new);
        assert!(unified("/a", Some(&old), Some(&new), diff.len() - 1).is_err());
        Ok(())
    }

    #[test]
    fn repeated_lines_and_all_short_endings_round_trip() -> Result<()> {
        let mut texts = Vec::new();
        for a in ["", "a\n", "\n", "b\r\n"] {
            for b in ["", "a\n", "\n", "b\r\n"] {
                for c in ["a", "a\n", "\n", "b\r\n", ""] {
                    texts.push(format!("{a}{b}{c}"));
                }
            }
        }
        for old in &texts {
            for new in &texts {
                let diff = unified("/a", Some(old), Some(new), 512)?;
                assert_eq!(reconstruct(old, &diff), *new);
            }
        }
        Ok(())
    }
}
