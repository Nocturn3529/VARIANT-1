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

pub(super) fn expression(pattern: &str, ignore: bool) -> Result<String> {
    ensure!(pattern.len() <= 8192, "glob pattern too long");
    let text = if ignore {
        pattern.to_owned()
    } else {
        pattern.replace('\\', "/")
    };
    let text = if ignore || cfg!(windows) {
        text.as_str().case_fold().collect::<String>()
    } else {
        text
    };
    let stripped = text.trim_matches('/');
    let anchored = ignore && (text.starts_with('/') || stripped.contains('/'));
    let mut output = String::from(if anchored { r"\A" } else { r"(?:\A|/)" });
    let mut parts = stripped
        .split('/')
        .filter(|s| ignore || !matches!(*s, "" | "."))
        .peekable();
    let mut first = true;
    while let Some(part) = parts.next() {
        if part == "**" && parts.peek().is_some() {
            if ignore {
                output.push_str("(?:[^/]+/)*");
            } else if !first {
                output.push_str("(?:[^/]+/)?");
            }
        } else {
            segment(&mut output, part, ignore)?;
            if parts.peek().is_some() {
                output.push('/');
            }
        }
        first = false;
    }
    output.push_str(r"\z");
    Ok(output)
}

pub(super) fn glob(pattern: &str) -> Result<Regex> {
    Ok(RegexBuilder::new(&expression(pattern, false)?)
        .size_limit(1 << 20)
        .build()?)
}
