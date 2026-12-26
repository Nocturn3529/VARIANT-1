use super::grep::Pattern;
use super::pattern::{glob, ignore_pattern, relative};
use super::{
    ensure_active, error_code, integer, open, response, signature, CheckedReader, Directory, Files,
};
use anyhow::{ensure, Context, Result};
use regex::{RegexSet, RegexSetBuilder};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

const FIND: usize = 200;
const LIST: usize = 500;
const EXCLUDED: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".idea",
    ".vscode",
    "node_modules",
    "vendor",
    "dist",
    "build",
    "target",
    ".next",
    ".nuxt",
    ".cache",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    "__pycache__",
    ".venv",
    "venv",
    "env",
    "coverage",
    ".coverage",
];

fn arg<'a>(args: &'a Value, key: &str, fallback: &'a str) -> &'a str {
    args[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
}

struct Rules {
    matcher: RegexSet,
    ignored: Vec<bool>,
}

#[derive(Default)]
struct Ignore(HashMap<PathBuf, Option<Rules>>);

impl Ignore {
    fn rules(base: &Path) -> Result<Option<Rules>> {
        let mut directories = Vec::new();
        let mut direct = Vec::new();
        let mut count = 0;
        for filename in [".gitignore", ".variant1ignore"] {
            let Ok(file) = open(&base.join(filename)) else {
                continue;
            };
            let mut body = String::new();
            if file.take(2_000_001).read_to_string(&mut body).is_err() {
                continue;
            }
            ensure!(
                body.len() <= 2_000_000,
                "ignore file is too large: {}",
                base.join(filename).display()
            );
            for line in body.split([
                '\r', '\n', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}',
                '\u{2029}',
            ]) {
                let line = if line.ends_with("\\ ") {
                    line
                } else {
                    line.trim_end()
                };
                if matches!(line, "" | "/") || line.starts_with('#') {
                    continue;
                }
                let ignored = !line.starts_with('!');
                let pattern = line.strip_prefix('!').unwrap_or(line);
                if let Ok(regex) = ignore_pattern(pattern) {
                    count += 1;
                    ensure!(count <= 16_384, "too many ignore patterns");
                    if let Some(directory) = regex.directory {
                        directories.push((directory, ignored));
                    }
                    if let Some(file) = regex.direct {
                        direct.push((file, ignored));
                    }
                }
            }
        }
        if count == 0 {
            return Ok(None);
        }
        let (patterns, ignored): (Vec<_>, Vec<_>) = directories.into_iter().chain(direct).unzip();
        let matcher = RegexSetBuilder::new(patterns).size_limit(8 << 20).build()?;
        Ok(Some(Rules { matcher, ignored }))
    }

    fn ignored(&mut self, project: &Path, path: &Path, directory: bool) -> Result<bool> {
        use std::collections::hash_map::Entry;
        if EXCLUDED.contains(&relative(Path::new(super::name(path)?), true).as_ref()) {
            return Ok(true);
        }
        for base in path
            .ancestors()
            .skip(1)
            .take_while(|p| p.starts_with(project))
        {
            let rules = match self.0.entry(base.to_owned()) {
                Entry::Occupied(item) => item.into_mut(),
                Entry::Vacant(item) => item.insert(Self::rules(base)?),
            };
            if let Some(rules) = rules {
                let mut text = relative(path.strip_prefix(base)?, true);
                if directory {
                    text.to_mut().push('/');
                }
                if let Some(index) = rules.matcher.matches(&text).into_iter().next_back() {
                    return Ok(rules.ignored[index]);
                }
            }
        }
        Ok(false)
    }
}

#[derive(Default)]
struct Omitted {
    count: usize,
    examples: Vec<String>,
}

impl Omitted {
    fn add(&mut self, root: &Path, path: &Path) {
        self.count += 1;
        if self.examples.len() < 3 {
            let name = if root == path {
                path.file_name().map(Path::new).unwrap_or(path)
            } else {
                path.strip_prefix(root).unwrap_or(path)
            };
            let example: String = name
                .to_string_lossy()
                .chars()
                .take(160)
                .flat_map(char::escape_default)
                .collect();
            self.examples.push(format!("'{example}'"));
        }
    }
}

#[derive(Default)]
struct Coverage {
    oversized: Omitted,
    unreadable: Omitted,
    changed: Omitted,
}

impl Coverage {
    fn notice(&self, limit: u64) -> String {
        let mut reasons = Vec::new();
        if self.oversized.count > 0 {
            let value = limit.to_string();
            let mut formatted = String::new();
            for (index, digit) in value.chars().enumerate() {
                if index > 0 && (value.len() - index).is_multiple_of(3) {
                    formatted.push(',');
                }
                formatted.push(digit);
            }
            reasons.push(format!(
                "{} over the {formatted}-byte limit ({})",
                self.oversized.count,
                self.oversized.examples.join(", ")
            ));
        }
        if self.unreadable.count > 0 {
            reasons.push(format!(
                "{} unreadable ({})",
                self.unreadable.count,
                self.unreadable.examples.join(", ")
            ));
        }
        let mut notice = if reasons.is_empty() {
            String::new()
        } else {
            format!("\nSearch incomplete. Skipped {}.", reasons.join(", "))
        };
        if self.changed.count > 0 {
            if notice.is_empty() {
                notice.push_str("\nSearch incomplete.");
            }
            notice.push_str(&format!(
                " {} file(s) changed during search ({}).",
                self.changed.count,
                self.changed.examples.join(", ")
            ));
        }
        notice
    }
}

struct Search<'a> {
    matcher: Pattern,
    limit: usize,
    file_limit: u64,
    hits: Vec<String>,
    cancelled: &'a dyn Fn() -> bool,
}

impl Search<'_> {
    fn scan(&mut self, root: &Path, path: &Path, coverage: &mut Coverage) -> Result<bool> {
        match self.try_scan(root, path, coverage) {
            Err(e) if error_code(&e) == "tool_error" => {
                coverage.unreadable.add(root, path);
                Ok(false)
            }
            result => result,
        }
    }

    fn try_scan(&mut self, root: &Path, path: &Path, coverage: &mut Coverage) -> Result<bool> {
        ensure_active(self.cancelled)?;
        let mut file = open(path)?;
        let before = signature(&file)?;
        let mut prefix = Vec::new();
        file.by_ref()
            .take(self.file_limit.min(4096))
            .read_to_end(&mut prefix)?;
        if prefix.contains(&0) {
            return Ok(false);
        }
        if before.1 > self.file_limit {
            coverage.oversized.add(root, path);
            return Ok(false);
        }
        file.rewind()?;
        let mut bytes = Vec::new();
        let mut reader = CheckedReader::new(&mut file, self.cancelled);
        let read = reader
            .by_ref()
            .take(self.file_limit + 1)
            .read_to_end(&mut bytes);
        reader.ensure_active()?;
        read?;
        if before != signature(&file)? {
            coverage.changed.add(root, path);
        }
        if bytes.len() as u64 > self.file_limit {
            coverage.oversized.add(root, path);
            return Ok(false);
        }
        let mut remaining = bytes.as_mut_slice();
        let mut number = 0;
        while !remaining.is_empty() {
            ensure_active(self.cancelled)?;
            number += 1;
            let end = remaining
                .iter()
                .position(|c| matches!(c, b'\r' | b'\n'))
                .unwrap_or(remaining.len());
            let skip = if remaining[end..].starts_with(b"\r\n") {
                2
            } else {
                usize::from(end < remaining.len())
            };
            if skip > 0 {
                remaining[end] = b'\n';
            }
            let line = String::from_utf8_lossy(&remaining[..end + usize::from(skip > 0)]);
            if self.matcher.is_match(&line)? {
                let excerpt: String = line.trim_end().chars().take(500).collect();
                self.hits
                    .push(format!("{}:{number}: {excerpt}", path.display()));
                if self.hits.len() >= self.limit {
                    return Ok(true);
                }
            }
            remaining = &mut remaining[end + skip..];
        }
        Ok(false)
    }
}

fn result(text: String) -> Value {
    response(text.clone().into(), &text, json!({}), vec![])
}

impl Files {
    fn walk(
        &self,
        root: &Path,
        recursive: bool,
        cancelled: &dyn Fn() -> bool,
        coverage: &mut Coverage,
        mut visit: impl FnMut(&Path, bool, &mut Coverage) -> Result<bool>,
    ) -> Result<bool> {
        let root = Directory::open(root, false)?.path;
        let project = if root.starts_with(&self.cwd) {
            &self.cwd
        } else {
            &root
        };
        let mut ignore = Ignore::default();
        let mut ancestor = project.to_owned();
        for component in root.strip_prefix(project)? {
            ancestor.push(component);
            if ignore.ignored(project, &ancestor, true)? {
                return Err(super::error(
                    "search_root_excluded",
                    format!(
                        "Search skipped: {} is excluded by project search rules.",
                        ancestor.display()
                    ),
                ));
            }
        }
        let mut stack = vec![root.clone()];
        while let Some(folder) = stack.pop() {
            ensure_active(cancelled)?;
            let mut entries =
                match Directory::open(&folder, false).and_then(|dir| Ok(fs::read_dir(dir.path)?)) {
                    Ok(entries) => entries.collect::<std::io::Result<Vec<_>>>()?,
                    Err(_) => {
                        coverage.unreadable.add(&root, &folder);
                        continue;
                    }
                };
            entries.sort_by_key(|entry| entry.file_name());
            let mut children = Vec::new();
            for entry in entries {
                ensure_active(cancelled)?;
                let path = entry.path();
                let Ok(kind) = entry.file_type() else {
                    coverage.unreadable.add(&root, &path);
                    continue;
                };
                if !(kind.is_dir() || kind.is_file())
                    || self
                        .journal_root
                        .as_ref()
                        .is_some_and(|p| super::path_within(&path, p))
                    || ignore.ignored(project, &path, kind.is_dir())?
                {
                    continue;
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if entry.metadata()?.file_attributes() & 0x400 != 0 {
                        continue;
                    }
                }
                if recursive && kind.is_dir() {
                    children.push(path);
                } else if visit(&path, kind.is_dir(), coverage)? {
                    return Ok(true);
                }
            }
            stack.extend(children.into_iter().rev());
        }
        Ok(false)
    }

    pub fn glob(&self, args: &Value) -> Result<Value> {
        self.glob_cancellable(args, &|| false)
    }

    pub fn glob_cancellable(&self, args: &Value, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        ensure_active(cancelled)?;
        let path = arg(args, "path", ".");
        let root = self.resolve(path)?;
        ensure!(root.is_dir(), "not a folder: {path}");
        let pattern = arg(args, "pattern", arg(args, "query", "")).trim();
        let list = matches!(pattern, "" | "*" | ".");
        let matcher = glob(pattern)?;
        let mut hits = Vec::new();
        let mut total = 0;
        let mut coverage = Coverage::default();
        let capped = self.walk(&root, !list, cancelled, &mut coverage, |file, dir, _| {
            if list {
                total += 1;
                if hits.len() < LIST {
                    let name = file.file_name().unwrap().to_string_lossy();
                    hits.push(if dir {
                        format!("[dir] {name}")
                    } else {
                        name.into_owned()
                    });
                }
            } else if matcher.is_match(&relative(
                file.strip_prefix(&root).unwrap_or(file),
                cfg!(windows),
            )) {
                hits.push(file.display().to_string());
                return Ok(hits.len() >= FIND);
            }
            Ok(false)
        })?;
        let location = root.display();
        let mut text = if list {
            if hits.is_empty() {
                format!("(empty) {location}")
            } else if total > hits.len() {
                format!(
                    "{} of {total} items in {location} (truncated; narrow the path):\n{}",
                    hits.len(),
                    hits.join("\n")
                )
            } else {
                format!("{total} items in {location}:\n{}", hits.join("\n"))
            }
        } else if hits.is_empty() {
            format!("No files matching \"{pattern}\" under {path}.")
        } else {
            let suffix = if capped {
                " (first 200; refine the pattern)"
            } else {
                ""
            };
            format!("{} match(es){suffix}:\n{}", hits.len(), hits.join("\n"))
        };
        let notice = coverage.notice(0);
        if !notice.is_empty() {
            if hits.is_empty() {
                text = format!("No entries found in the folders searched under {path}.");
            }
            text.push_str(&notice);
        }
        Ok(result(text))
    }

    pub fn grep(&self, args: &Value) -> Result<Value> {
        self.grep_cancellable(args, &|| false)
    }

    pub fn grep_cancellable(&self, args: &Value, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        ensure_active(cancelled)?;
        let path = arg(args, "path", ".");
        let root = self.resolve(path)?;
        let mode = arg(args, "pattern_mode", "auto");
        ensure!(
            matches!(mode, "auto" | "regex" | "literal"),
            "grep pattern_mode must be auto, regex, or literal"
        );
        let value = arg(args, "pattern", arg(args, "query", ""));
        let pattern = if mode == "auto" { value.trim() } else { value };
        ensure!(!pattern.is_empty(), "grep needs a non-empty 'pattern'");
        let matcher = Pattern::new(pattern, mode, args["case_sensitive"] == true)?;
        let limit = integer(&args["limit"], 80).unwrap_or(80);
        let limit = if limit == 0 {
            80
        } else {
            limit.clamp(1, FIND as i64) as usize
        };
        let explicit = !args["max_file_bytes"].is_null();
        let file_limit = if explicit {
            args["max_file_bytes"]
                .as_u64()
                .filter(|n| (1..=67_108_864).contains(n))
                .context("grep max_file_bytes must be an integer from 1 to 67,108,864")?
        } else {
            2_000_000
        };
        let mut search = Search {
            matcher,
            limit,
            file_limit,
            hits: Vec::new(),
            cancelled,
        };
        let mut coverage = Coverage::default();
        let file_type =
            fs::symlink_metadata(&root).with_context(|| format!("not a file or folder: {path}"))?;
        let capped = if file_type.is_file() {
            search.scan(&root, &root, &mut coverage)?
        } else {
            ensure!(file_type.is_dir(), "not a file or folder: {path}");
            ensure!(!explicit, "grep max_file_bytes requires an exact file path");
            let filter = arg(args, "glob", arg(args, "path_glob", "")).trim();
            let matcher = if filter.is_empty() {
                None
            } else {
                Some(glob(filter)?)
            };
            self.walk(
                &root,
                true,
                cancelled,
                &mut coverage,
                |file, _, coverage| {
                    if matcher.as_ref().is_some_and(|m| {
                        !m.is_match(&relative(
                            file.strip_prefix(&root).unwrap_or(file),
                            cfg!(windows),
                        ))
                    }) {
                        return Ok(false);
                    }
                    search.scan(&root, file, coverage)
                },
            )?
        };
        let notice = coverage.notice(file_limit);
        let text = if search.hits.is_empty() {
            if notice.is_empty() {
                format!("No content matches for \"{pattern}\" under {path}.")
            } else {
                format!("No matches in the files searched for \"{pattern}\" under {path}.{notice}")
            }
        } else {
            let suffix = if capped {
                " (result limit reached; more matches may exist — narrow the path/glob or raise limit)"
            } else {
                ""
            };
            format!(
                "{} match(es){suffix}:{notice}\n{}",
                search.hits.len(),
                search.hits.join("\n")
            )
        };
        Ok(result(text))
    }
}
