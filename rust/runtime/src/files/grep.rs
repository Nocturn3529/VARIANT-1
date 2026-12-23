use super::{error, error_code};
use anyhow::{bail, ensure, Context, Result};
use regex::{Regex, RegexBuilder};
use std::borrow::Cow;

enum Engine {
    Linear(Regex),
    Extended(Box<fancy_regex::Regex>),
}

pub(super) struct Pattern {
    engine: Engine,
    fold_i: bool,
}

fn exhausted() -> anyhow::Error {
    error(
        "regex_limit_exceeded",
        "Grep regex exceeded the search budget. Narrow the pattern or use literal mode.",
    )
}

fn mapped(text: &str, fold_i: bool) -> Cow<'_, str> {
    if fold_i && text.contains(['İ', 'ı']) {
        Cow::Owned(text.replace(['İ', 'ı'], "i"))
    } else {
        Cow::Borrowed(text)
    }
}

fn translate(pattern: &str) -> Result<String> {
    let ascii = pattern.starts_with("(?a)");
    let source = pattern.strip_prefix("(?a)").unwrap_or(pattern);
    let mut out = String::new();
    let mut class = false;
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let escape = chars.next().context("trailing backslash")?;
                match escape {
                    'N' => {
                        ensure!(chars.next() == Some('{'), "missing Unicode character name");
                        let mut name = String::new();
                        loop {
                            let next = chars
                                .next()
                                .context("unterminated Unicode character name")?;
                            if next == '}' {
                                break;
                            }
                            name.push(next);
                        }
                        let value = unicode_names2::character(&name)
                            .context("unknown Unicode character name")?;
                        out.push_str(&format!(r"\x{{{:x}}}", value as u32));
                    }
                    'Z' if !class => out.push_str(r"\z"),
                    'b' if class => out.push_str(r"\x08"),
                    'b' | 'B' | 'w' | 'd' | 's' if ascii && !class => {
                        out.push_str(&format!(r"(?-u:\{escape})"));
                    }
                    'W' if ascii && !class => out.push_str("[^a-zA-Z0-9_]"),
                    'D' if ascii && !class => out.push_str("[^0-9]"),
                    'S' if ascii && !class => out.push_str(r"[^ \t\n\r\f\x0b]"),
                    'w' if !class => out.push_str(r"[\p{L}\p{N}_]"),
                    'W' if !class => out.push_str(r"[^\p{L}\p{N}_]"),
                    's' if !class => out.push_str(r"[\s\x1c-\x1f]"),
                    'S' if !class => out.push_str(r"[^\s\x1c-\x1f]"),
                    'v' => out.push_str(r"\x0b"),
                    'a' => out.push_str(r"\x07"),
                    _ if escape.is_ascii_alphabetic() && !"AbBdDfNnrsStuUwWx".contains(escape) => {
                        bail!(r"bad escape \{escape}");
                    }
                    _ => {
                        out.push('\\');
                        out.push(escape);
                    }
                }
            }
            '[' if !class => {
                class = true;
                out.push(c);
            }
            ']' if class => {
                class = false;
                out.push(c);
            }
            '[' | '&' | '~' | '|' if class => {
                out.push('\\');
                out.push(c);
            }
            '$' if !class => out.push_str("(?m:$)"),
            '{' if !class && chars.peek() == Some(&',') => out.push_str("{0"),
            _ => out.push(c),
        }
    }
    Ok(out)
}

fn compile(source: &str, insensitive: bool, literal: bool) -> Result<Engine> {
    let pattern = if literal {
        regex::escape(source)
    } else {
        translate(source)?
    };
    match RegexBuilder::new(&pattern)
        .case_insensitive(insensitive)
        .size_limit(4 << 20)
        .build()
    {
        Ok(regex) => return Ok(Engine::Linear(regex)),
        Err(regex::Error::CompiledTooBig(_)) => return Err(exhausted()),
        Err(e) if literal => return Err(e.into()),
        Err(_) => {}
    }
    ensure!(!pattern.contains("(?P>"), "unsupported group");
    if pattern.len() > 4096 || pattern.matches('(').count() > 64 {
        return Err(exhausted());
    }
    let regex = fancy_regex::RegexBuilder::new(&pattern)
        .case_insensitive(insensitive)
        .backtrack_limit(50_000)
        .delegate_size_limit(1 << 20)
        .delegate_dfa_size_limit(1 << 20)
        .build()?;
    Ok(Engine::Extended(Box::new(regex)))
}

impl Pattern {
    pub(super) fn new(pattern: &str, mode: &str, sensitive: bool) -> Result<Self> {
        if pattern.len() > 16_384 {
            return Err(exhausted());
        }
        let fold_i = (!sensitive || pattern.starts_with("(?i)")) && !pattern.starts_with("(?a)");
        let source = mapped(pattern, fold_i);
        let engine = match compile(&source, !sensitive, mode == "literal") {
            Ok(engine) => engine,
            Err(e) if error_code(&e) == "regex_limit_exceeded" => return Err(e),
            Err(_) if mode == "auto" => compile(&source, !sensitive, true)?,
            Err(e) => return Err(error("invalid_regex", format!("Invalid grep regex: {e}"))),
        };
        Ok(Self { engine, fold_i })
    }

    pub(super) fn is_match(&self, line: &str) -> Result<bool> {
        if matches!(self.engine, Engine::Extended(_)) && line.len() > 128 * 1024 {
            return Err(exhausted());
        }
        let line = mapped(line, self.fold_i);
        match &self.engine {
            Engine::Linear(regex) => Ok(regex.is_match(&line)),
            Engine::Extended(regex) => regex.is_match(&line).map_err(|_| exhausted()),
        }
    }
}
