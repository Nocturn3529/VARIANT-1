// A hunk operation changes only one range of the current index blob. Git's
// display text is never passed back as a path-bearing patch or applied fuzzily.
use super::*;
use sha2::{Digest, Sha256};
use std::ops::Range;

#[derive(PartialEq)]
pub(super) struct Plan {
    mode: &'static str,
    index: [u8; 32],
    parts: Vec<Part>,
}

#[derive(PartialEq)]
struct Part {
    lines: Range<usize>,
    replace: Range<usize>,
    bytes: Vec<u8>,
}

fn base(git: &Git<'_>, path: &str, mode: &str) -> Check<Vec<u8>> {
    let bytes = git.run(&["ls-tree", "-z", "HEAD", "--", path], 8192)?;
    let (object, name) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| s.strip_suffix('\0'))
        .and_then(|s| s.split_once('\t'))
        .ok_or(MANUAL)?;
    let oid = object
        .strip_prefix(mode)
        .and_then(|s| s.strip_prefix(" blob "))
        .ok_or(MANUAL)?;
    if name != path {
        return Err(CHANGED);
    }
    git.run(&["cat-file", "blob", &source::oid(oid)?], MAX_PATCH)
}

// Map the original zero-length insertion point or one-based Git range to
// exact byte positions. Do not normalize encoding, line endings or EOF.
fn offsets(bytes: &[u8]) -> Option<Vec<usize>> {
    let text = std::str::from_utf8(bytes).ok()?;
    if !text.ends_with('\n')
        || text.starts_with('\u{feff}')
        || !text
            .chars()
            .all(|c| matches!(c, '\n' | '\t') || printable(c))
    {
        return None;
    }
    let mut ends = vec![0];
    for (offset, _) in text.match_indices('\n') {
        if ends.len() > 32_000 {
            return None;
        }
        ends.push(offset + 1);
    }
    Some(ends)
}

fn extent(range: &str, offsets: &[usize]) -> Option<Range<usize>> {
    let (start, count) = range.split_once(',').unwrap_or((range, "1"));
    let count = count.parse::<usize>().ok()?;
    let first = start
        .parse::<usize>()
        .ok()?
        .checked_sub(usize::from(count != 0))?;
    Some(*offsets.get(first)?..*offsets.get(first.checked_add(count)?)?)
}

fn matches_lines(lines: &[String], old: &[u8], new: &[u8]) -> bool {
    let mut old = old;
    let mut new = new;
    for line in lines {
        let Some((&sign, text)) = line.as_bytes().split_first() else {
            return false;
        };
        if !matches!(sign, b'+' | b'-' | b' ') {
            return false;
        }
        if sign != b'+' {
            let Some(rest) = old.strip_prefix(text).and_then(|s| s.strip_prefix(b"\n")) else {
                return false;
            };
            old = rest;
        }
        if sign != b'-' {
            let Some(rest) = new.strip_prefix(text).and_then(|s| s.strip_prefix(b"\n")) else {
                return false;
            };
            new = rest;
        }
    }
    old.is_empty() && new.is_empty()
}

impl Plan {
    pub(super) fn read(root: &Path, git: &Git<'_>, patch: &Patch, input: &Input) -> Option<Self> {
        if patch.file.status != "Modified"
            || !patch.lines.first()?.starts_with("@@ -")
            || !patch.lines.iter().skip(1).any(|s| s.starts_with("@@ -"))
        {
            return None;
        }
        let path = &patch.file.path;
        let (mode, oid) = entry(git, path).ok()?;
        let index = git.run(&["cat-file", "blob", &oid], MAX_PATCH).ok()?;
        match input {
            Input::Current(saved) if mode == saved.git_mode() => {
                let bytes = disk::read_regular(root, Path::new(path), MAX_PATCH as u64).ok()?;
                if bytes != saved.text.encode(&saved.text.body).ok()? {
                    return None;
                }
                Self::build(mode, &patch.lines, &index, &bytes, false)
            }
            Input::Index => Self::build(
                mode,
                &patch.lines,
                &base(git, path, mode).ok()?,
                &index,
                true,
            ),
            _ => None,
        }
    }

    // Prove the whole transformation, including the unchanged gaps. Even an
    // unselected malformed hunk or an ambiguous header disables partial edits.
    fn build(
        mode: &'static str,
        lines: &[String],
        old: &[u8],
        new: &[u8],
        reverse: bool,
    ) -> Option<Self> {
        let starts = [offsets(old)?, offsets(new)?];
        let mut parts = Vec::new();
        let (mut before, mut after) = (0, 0);
        let mut i = 0;
        let indexed = if reverse { new } else { old };
        while let Some(header) = lines.get(i) {
            let (a, b) = header
                .strip_prefix("@@ -")?
                .split_once(" @@")?
                .0
                .split_once(" +")?;
            let left = extent(a, &starts[0])?;
            let right = extent(b, &starts[1])?;
            if old.get(before..left.start)? != new.get(after..right.start)? {
                return None;
            }
            let first = i;
            i += 1;
            while i < lines.len() && !lines[i].starts_with("@@ ") {
                i += 1;
            }
            let from = &old[left.clone()];
            let to = &new[right.clone()];
            if from == to || !matches_lines(&lines[first + 1..i], from, to) {
                return None;
            }
            (before, after) = (left.end, right.end);
            let (replace, bytes) = if reverse { (right, from) } else { (left, to) };
            if indexed.len() - replace.len() + bytes.len() > MAX_PATCH {
                return None;
            }
            parts.push(Part {
                lines: first..i,
                replace,
                bytes: bytes.to_vec(),
            });
        }
        if parts.len() < 2 || old[before..] != new[after..] {
            return None;
        }
        Some(Self {
            mode,
            index: Sha256::digest(indexed).into(),
            parts,
        })
    }

    fn part(&self, header: usize) -> Option<&Part> {
        self.parts
            .binary_search_by_key(&header, |h| h.lines.start)
            .ok()
            .map(|i| &self.parts[i])
    }

    pub(super) fn lines(&self, header: usize) -> Option<Range<usize>> {
        Some(self.part(header)?.lines.clone())
    }

    pub(super) fn apply(
        &self,
        git: &Git<'_>,
        path: &str,
        header: usize,
    ) -> Check<(&'static str, Vec<u8>)> {
        let part = self.part(header).ok_or(CHANGED)?;
        let (mode, oid) = entry(git, path)?;
        let mut bytes = git.run(&["cat-file", "blob", &oid], MAX_PATCH)?;
        if mode != self.mode || <[u8; 32]>::from(Sha256::digest(&bytes)) != self.index {
            return Err(CHANGED);
        }
        bytes.splice(part.replace.clone(), part.bytes.iter().copied());
        Ok((mode, bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_insert_and_delete_ranges_validate_both_directions() {
        let old = b"a\nb\nc\n";
        let new = b"x\na\nb\n";
        let lines = ["@@ -0,0 +1 @@", "+x", "@@ -3 +3,0 @@", "-c"].map(String::from);
        for reverse in [false, true] {
            let plan = Plan::build("100644", &lines, old, new, reverse).unwrap();
            assert_eq!(plan.lines(0), Some(0..2));
            assert_eq!(plan.lines(2), Some(2..4));
            assert_eq!(plan.lines(1), None);
            assert_eq!(plan.parts[0].replace, if reverse { 0..2 } else { 0..0 });
            assert_eq!(plan.parts[1].replace, if reverse { 6..6 } else { 4..6 });
            assert_eq!(
                plan.parts[0].bytes,
                if reverse { b"".as_slice() } else { b"x\n" }
            );
            assert_eq!(
                plan.parts[1].bytes,
                if reverse { b"c\n".as_slice() } else { b"" }
            );
        }
    }

    #[test]
    fn refuse_mismatched_context_overlaps_unseen_changes_and_normalization() {
        let lines = ["@@ -1 +1 @@", "-a", "+X", "@@ -3 +3 @@", "-c", "+Y"].map(String::from);
        let build = |lines: &[String], old: &[u8], new: &[u8]| {
            Plan::build("100644", lines, old, new, false)
        };
        let old = b"a\nb\nc\n";
        let new = b"X\nb\nY\n";
        assert!(build(&lines, old, new).is_some());
        assert!(build(&lines[..3], old, new).is_none());
        for bad in [
            "X\nb\nZ\n",
            "X\nb\nY",
            "X\nb\nY\nextra\n",
            "X\nwrong\nY\n",
            "X\r\nb\r\nY\r\n",
            "\u{feff}X\nb\nY\n",
        ] {
            assert!(build(&lines, old, bad.as_bytes()).is_none());
        }
        for bad in [
            "@@ -1 +1 @@",
            "@@ -3 +9 @@",
            "@@ -3 +3,0 @@",
            "@@ -0 +0 @@",
            "@@ -3 +3,18446744073709551615 @@",
            "new mode 100755",
        ] {
            let mut invalid = lines.clone();
            invalid[3] = bad.into();
            assert!(build(&invalid, old, new).is_none());
        }
    }
}
