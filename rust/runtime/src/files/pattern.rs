use anyhow::{ensure, Context, Result};
use regex::{Regex, RegexBuilder};
use std::borrow::Cow;
use std::path::Path;
use unicode_casefold::UnicodeCaseFold;

pub(super) fn relative(path: &Path, fold: bool) -> Cow<'_, str> {
    let mut text = path.to_string_lossy();
    if text.contains('\\') {
        text = Cow::Owned(text.replace('\\', "/"));
    }
    if fold && !text.is_ascii() {
        text = Cow::Owned(text.as_ref().case_fold().collect());
    } else if fold && text.bytes().any(|b| b.is_ascii_uppercase()) {
        text.to_mut().make_ascii_lowercase();
    }
    text
}

fn literal(output: &mut String, c: char) {
    if r"\.^$|?*+()[]{}#&-~".contains(c) {
        output.push('\\');
    }
    output.push(c);
}

fn segment(output: &mut String, pattern: &str, ignore: bool) -> Result<()> {
    let mut chars = pattern.chars().peekable();
    let mut classes = true;
    while let Some(c) = chars.next() {
        match c {
            '*' => {
                while chars.next_if_eq(&'*').is_some() {}
                output.push_str("[^/]*");
            }
            '?' => output.push_str("[^/]"),
            '\\' if ignore => literal(output, chars.next().context("trailing ignore escape")?),
            '[' if classes => {
                let mut candidate = chars.clone();
                let negative = candidate.next_if_eq(&'!').is_some();
                let mut class = String::from(if negative { "[^/" } else { "[" });
                if candidate.next_if_eq(&']').is_some() {
                    class.push_str(r"\]");
                }
                let mut closed = false;
                while let Some(next) = candidate.next() {
                    match next {
                        ']' => {
                            closed = true;
                            break;
                        }
                        '-' => class.push('-'),
                        '\\' if ignore => literal(
                            &mut class,
                            candidate.next().context("trailing ignore escape")?,
                        ),
                        _ => literal(&mut class, next),
                    }
                }
                if closed {
                    class.push(']');
                    output.push_str(&class);
                    chars = candidate;
                } else {
                    ensure!(!ignore, "unclosed ignore character class");
                    classes = false;
                    literal(output, '[');
                }
            }
            _ => literal(output, c),
        }
    }
    Ok(())
}

pub(super) struct IgnorePattern {
    pub directory: Option<String>,
    pub direct: Option<String>,
}

pub(super) fn ignore_pattern(pattern: &str) -> Result<IgnorePattern> {
    ensure!(pattern.len() <= 8192, "ignore pattern too long");
    let text: String = pattern.case_fold().collect();
    let directory = text.ends_with('/');
    let stripped = text.trim_matches('/');
    ensure!(!stripped.is_empty(), "empty ignore pattern");
    let mut parts: Vec<_> = stripped.split('/').collect();
    parts.dedup_by(|a, b| *a == "**" && *b == "**");
    if matches!(parts.as_slice(), ["**"] | ["**", "*"]) || stripped == "*" && !text.starts_with('/')
    {
        return Ok(IgnorePattern {
            directory: directory.then(|| "/".into()),
            direct: (!directory).then(|| r"\A".into()),
        });
    }
    let anchored = text.starts_with('/') || parts.len() > 1;
    let mut output = String::from(if anchored { r"\A" } else { r"(?:\A|/)" });
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        if *part == "**" {
            if last {
                return Ok(IgnorePattern {
                    directory: directory.then(|| output.clone()),
                    direct: (!directory).then_some(output),
                });
            }
            output.push_str("(?:[^/]+/)*");
        } else {
            if *part == "*" {
                output.push_str("[^/]+");
            } else {
                segment(&mut output, part, true)?;
            }
            if !last {
                output.push('/');
            }
        }
    }
    Ok(IgnorePattern {
        directory: Some(format!("{output}/")),
        direct: (!directory).then(|| format!(r"{output}\z")),
    })
}

fn add_glob(output: &mut String, pattern: &str) -> Result<()> {
    if !output.is_empty() {
        output.push('|');
    }
    output.push_str(r"(?:\A|/)");
    let mut parts = pattern
        .split('/')
        .filter(|s| !matches!(*s, "" | "."))
        .peekable();
    while let Some(part) = parts.next() {
        segment(output, part, false)?;
        if parts.peek().is_some() {
            output.push('/');
        }
    }
    output.push_str(r"\z");
    ensure!(output.len() <= 1 << 20, "glob pattern too complex");
    Ok(())
}

pub(super) fn glob(pattern: &str) -> Result<Regex> {
    ensure!(pattern.len() <= 8192, "glob pattern too long");
    let mut pattern = pattern.replace('\\', "/");
    if cfg!(windows) {
        pattern = pattern.as_str().case_fold().collect();
    }
    let pattern = pattern.trim_matches('/');
    let mut output = String::new();
    add_glob(&mut output, pattern)?;
    if let Some(shorter) = pattern.strip_prefix("**/") {
        add_glob(&mut output, shorter)?;
    }
    let mut reduced = pattern.to_owned();
    while let Some(offset) = reduced.find("/**/") {
        reduced.replace_range(offset..offset + 3, "");
        add_glob(&mut output, &reduced)?;
    }
    Ok(RegexBuilder::new(&output).size_limit(1 << 20).build()?)
}
