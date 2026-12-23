use super::ResponseError;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

#[cfg(test)]
mod tests;

const WITHHELD: &str = "Local historical cell content was withheld because it contains credential material. Inspect retained Python state and remaining work without printing credentials; do not replay omitted code.";
const MAX_GROWTH: usize = 4 * 1024 * 1024;

static SUSPECT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?is:-----BEGIN(?: [A-Z0-9]+)? PRIVATE KEY-----.*?-----END(?: [A-Z0-9]+)? PRIVATE KEY-----)",
        r"|(?i:\b(?:authorization|proxy-authorization)\s*[:=]\s*(?:bearer|basic)\s+[A-Za-z0-9._~+/=-]{12,})",
        r"|(?:^|[^A-Za-z0-9])(?:sk-[A-Za-z0-9_-]{16,}|xai-[A-Za-z0-9_-]{16,}|",
        r"gh[pousr]_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{20,}|glpat-[A-Za-z0-9_-]{16,}|",
        r"hf_[A-Za-z0-9]{20,}|AIza[A-Za-z0-9_-]{24,}|AKIA[A-Z0-9]{16})(?:$|[^A-Za-z0-9])",
        r"|(?:^|[^A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}(?:$|[^A-Za-z0-9_-])",
        r#"|(?i:https?://[^\s"']+[?&](?:X-Amz-Signature|Signature|sig|token|access_token)=[A-Za-z0-9%._~+/-]{12,})"#,
    ))
    .expect("valid credential patterns")
});

const SECRET_NAME: &str =
    r"(?:api[_-]?key|password|passwd|client[_-]?secret|access[_-]?token|refresh[_-]?token)";
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)\b{SECRET_NAME}["']?\s*[:=]\s*(["']?)([A-Za-z0-9._~+/=-]{{8,}})"#
    ))
    .expect("valid assignment pattern")
});
static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\A(?:{SECRET_NAME}|authorization|proxy-authorization)\z"
    ))
    .expect("valid field pattern")
});
static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\A(?:<(?:your[-_ ]?)?(?:(?:api|client|access|refresh)[-_ ]?)?(?:key|secret|token|password)>|",
        r"(?:your|example|dummy|redacted|placeholder)[-_ ](?:(?:api|client|access|refresh)[-_ ]?)?(?:key|secret|token|password))\z"
    ))
    .expect("valid placeholder pattern")
});

#[derive(Clone, Copy, PartialEq)]
enum Mask {
    Arguments,
    Output,
}

#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Envelope,
    Arguments,
    Code,
    Embedded,
}

impl Scope {
    fn child(self, field: &str) -> Self {
        match self {
            Self::Envelope => Self::Envelope,
            Self::Arguments if field == "code" => Self::Code,
            _ => Self::Embedded,
        }
    }
}

enum Pair {
    Pending(String),
    Complete(String, String),
    Invalid,
}

fn call_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        (1..=160).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
    })
}

fn history(payload: &Value) -> HashMap<String, Mask> {
    let mut masks = HashMap::new();
    for key in ["messages", "input"] {
        let Some(rows) = payload[key].as_array() else {
            continue;
        };
        let mut calls = HashMap::new();
        for (i, row) in rows.iter().enumerate() {
            let complete = row.get("status").is_none_or(|v| v == "completed");
            let mut call = |id: &Value, valid: bool, path: String| {
                if let Some(id) = call_id(id) {
                    calls
                        .entry(id.to_owned())
                        .and_modify(|v| *v = Pair::Invalid)
                        .or_insert(if valid && complete {
                            Pair::Pending(path)
                        } else {
                            Pair::Invalid
                        });
                }
            };
            if key == "messages" {
                if let Some(items) = row["tool_calls"].as_array() {
                    for (j, item) in items.iter().enumerate() {
                        let function = &item["function"];
                        call(
                            &item["id"],
                            row["role"] == "assistant"
                                && item.get("type").is_none_or(|t| t == "function")
                                && item.get("status").is_none_or(|t| t == "completed")
                                && function["name"] == "ipython"
                                && function["arguments"].is_string(),
                            format!("/messages/{i}/tool_calls/{j}/function/arguments"),
                        );
                    }
                }
            } else if row["type"] == "function_call" {
                call(
                    &row["call_id"],
                    row["name"] == "ipython"
                        && row["arguments"].is_string()
                        && row.get("role").is_none(),
                    format!("/input/{i}/arguments"),
                );
            }
            let (id, field) = match key {
                "messages" if row["role"] == "tool" => (&row["tool_call_id"], "content"),
                "input" if row["type"] == "function_call_output" => (&row["call_id"], "output"),
                _ => continue,
            };
            if let Some(id) = call_id(id) {
                let slot = calls.entry(id.to_owned()).or_insert(Pair::Invalid);
                if let Pair::Pending(path) = std::mem::replace(slot, Pair::Invalid) {
                    if complete
                        && row[field].is_string()
                        && row.get("name").is_none_or(|v| v == "ipython")
                        && (key == "messages" || row.get("role").is_none())
                    {
                        *slot = Pair::Complete(path, format!("/{key}/{i}/{field}"));
                    }
                }
            }
        }
        for pair in calls.into_values() {
            if let Pair::Complete(args, result) = pair {
                masks.insert(args, Mask::Arguments);
                masks.insert(result, Mask::Output);
            }
        }
    }
    masks
}

fn field_count(value: &Value) -> usize {
    match value {
        Value::Object(map) => map.len() + map.values().map(field_count).sum::<usize>(),
        Value::Array(rows) => rows.iter().map(field_count).sum(),
        _ => 0,
    }
}

fn unique_keys(text: &str, value: &Value) -> bool {
    let mut quoted = false;
    let mut bytes = text.bytes();
    let mut fields = 0;
    while let Some(b) = bytes.next() {
        match b {
            b'\\' if quoted => {
                bytes.next();
            }
            b'"' => quoted = !quoted,
            b':' if !quoted => fields += 1,
            _ => (),
        }
    }
    fields == field_count(value)
}

struct Filter<'a> {
    known: Vec<(&'a str, String)>,
    masks: HashMap<String, Mask>,
    remaining: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Check {
    Suspect,
    Invalid,
}

type Checked = Result<bool, Check>;

impl<'a> Filter<'a> {
    fn new(payload: &Value, entries: &'a [(String, String)]) -> Self {
        let mut seen = HashSet::new();
        let mut known = Vec::new();
        for (label, secret) in entries {
            if secret.chars().nth(3).is_none() || !seen.insert(secret.as_str()) {
                continue;
            }
            let label = if label.is_empty() { "managed" } else { label };
            let label: String = label
                .chars()
                .take(80)
                .map(|c| {
                    if c.is_ascii_alphanumeric() || "_.-".contains(c) {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            known.push((secret.as_str(), format!("{{{{VARIANT1_SECRET:{label}}}}}")));
        }
        known.sort_by_key(|(secret, _)| std::cmp::Reverse(secret.len()));
        Self {
            known,
            masks: history(payload),
            remaining: MAX_GROWTH,
        }
    }

    fn named(&self, text: &str) -> bool {
        let clean = text.trim().trim_matches(['"', '\'']);
        if clean.chars().nth(7).is_none() || PLACEHOLDER.is_match(clean) {
            return false;
        }
        let marker = clean
            .split_once(' ')
            .filter(|(prefix, _)| {
                prefix.eq_ignore_ascii_case("bearer") || prefix.eq_ignore_ascii_case("basic")
            })
            .map_or(clean, |(_, rest)| rest);
        !self
            .known
            .iter()
            .any(|(_, replacement)| marker == replacement)
    }

    fn replace(&mut self, text: &mut String) -> Checked {
        let mut changed = false;
        for (secret, marker) in &self.known {
            if !text.contains(secret) {
                continue;
            }
            let extra = marker
                .len()
                .saturating_sub(secret.len())
                .saturating_mul(text.matches(secret).count());
            self.remaining = self.remaining.checked_sub(extra).ok_or(Check::Invalid)?;
            *text = text.replace(secret, marker);
            changed = true;
        }
        if changed && self.known.iter().any(|(secret, _)| text.contains(secret)) {
            return Err(Check::Invalid);
        }
        Ok(changed)
    }

    fn text(&mut self, text: &mut String, field: &str, scope: Scope, depth: usize) -> Checked {
        let raw = text.trim();
        let encoded = matches!(raw.as_bytes().first(), Some(b'{' | b'[' | b'"'));
        let mut changed = false;
        if let Some(mut nested) = encoded.then(|| super::parse_json(raw)).flatten() {
            if depth >= 64 || !unique_keys(raw, &nested) {
                return Err(Check::Invalid);
            }
            let inner = if scope == Scope::Arguments && nested.is_object() {
                Scope::Arguments
            } else {
                Scope::Embedded
            };
            if self.visit(&mut nested, "", &mut String::new(), depth + 1, inner)? {
                *text = nested.to_string();
                changed = true;
            }
            if self.known.iter().any(|(secret, _)| text.contains(secret)) {
                return Err(Check::Suspect);
            }
        } else {
            changed = self.replace(text)?;
            if text.len() >= 8
                && (SUSPECT.is_match(text)
                    || ASSIGNMENT.captures_iter(text).any(|m| {
                        scope != Scope::Code
                            || !m[1].is_empty()
                            || m[2].bytes().all(|b| b.is_ascii_digit())
                    }))
            {
                return Err(Check::Suspect);
            }
        }
        if NAMED.is_match(field) && self.named(text) {
            return Err(Check::Suspect);
        }
        Ok(changed)
    }

    fn visit(
        &mut self,
        value: &mut Value,
        field: &str,
        path: &mut String,
        depth: usize,
        scope: Scope,
    ) -> Checked {
        if depth > 64 {
            return Err(Check::Invalid);
        }
        let mut changed = false;
        let start = path.len();
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    if self.text(&mut key.clone(), "", Scope::Embedded, depth)? {
                        return Err(Check::Suspect);
                    }
                    path.push('/');
                    if key.contains(['~', '/']) {
                        path.push_str(&key.replace('~', "~0").replace('/', "~1"));
                    } else {
                        path.push_str(key);
                    }
                    changed |= self.visit(child, key, path, depth + 1, scope.child(key))?;
                    path.truncate(start);
                }
            }
            Value::Array(items) => {
                for (index, child) in items.iter_mut().enumerate() {
                    path.push('/');
                    path.push_str(&index.to_string());
                    changed |= self.visit(child, field, path, depth + 1, scope.child(""))?;
                    path.truncate(start);
                }
            }
            Value::String(text) => {
                let mask = if scope == Scope::Envelope {
                    self.masks.get(path).copied()
                } else {
                    None
                };
                let argument = mask == Some(Mask::Arguments);
                let kind = if argument { Scope::Arguments } else { scope };
                match self.text(text, field, kind, depth) {
                    Err(Check::Suspect) if mask.is_some() => {
                        let replacement = if argument {
                            json!({"code":format!("# {WITHHELD}")}).to_string()
                        } else {
                            WITHHELD.to_owned()
                        };
                        self.remaining = self
                            .remaining
                            .checked_sub(replacement.len().saturating_sub(text.len()))
                            .ok_or(Check::Invalid)?;
                        *text = replacement;
                        self.text(text, field, Scope::Embedded, depth)?;
                        changed = true;
                    }
                    result => changed = result?,
                }
            }
            Value::Number(n) => {
                let text = n.to_string();
                if NAMED.is_match(field) && self.named(&text)
                    || self.known.iter().any(|(secret, _)| text.contains(secret))
                {
                    return Err(Check::Suspect);
                }
            }
            _ => (),
        }
        Ok(changed)
    }
}

pub(super) fn protect(
    payload: &mut Value,
    known: &[(String, String)],
) -> Result<(), ResponseError> {
    if !payload.is_object() {
        return Err(ResponseError::SecretEgress);
    }
    Filter::new(payload, known)
        .visit(payload, "", &mut String::new(), 0, Scope::Envelope)
        .map(|_| ())
        .map_err(|_| ResponseError::SecretEgress)
}
