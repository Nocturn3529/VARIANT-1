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

#[derive(Default)]
struct Links(HashMap<String, Pair>);

impl Links {
    fn start(&mut self, id: &Value, valid: bool, args: String) {
        if let Some(id) = call_id(id) {
            self.0
                .entry(id.to_owned())
                .and_modify(|pair| *pair = Pair::Invalid)
                .or_insert(if valid {
                    Pair::Pending(args)
                } else {
                    Pair::Invalid
                });
        }
    }

    fn end(&mut self, id: &Value, valid: bool, result: String) {
        if let Some(id) = call_id(id) {
            let slot = self.0.entry(id.to_owned()).or_insert(Pair::Invalid);
            if let Pair::Pending(args) = std::mem::replace(slot, Pair::Invalid) {
                if valid {
                    *slot = Pair::Complete(args, result);
                }
            }
        }
    }

    fn anthropic(&mut self, row: &Value, i: usize) {
        for (j, part) in row["content"].as_array().into_iter().flatten().enumerate() {
            let valid = complete(row) && complete(part);
            match part["type"].as_str() {
                Some("tool_use") => self.start(
                    &part["id"],
                    valid
                        && row["role"] == "assistant"
                        && part["name"] == "ipython"
                        && part["input"].is_object(),
                    format!("/messages/{i}/content/{j}/input"),
                ),
                Some("tool_result") => self.end(
                    &part["tool_use_id"],
                    valid
                        && row["role"] == "user"
                        && part["content"].is_string()
                        && part.get("is_error").is_none_or(Value::is_boolean),
                    format!("/messages/{i}/content/{j}/content"),
                ),
                _ => {}
            }
        }
    }

    fn gemini(&mut self, row: &Value, i: usize) {
        for (j, part) in row["parts"].as_array().into_iter().flatten().enumerate() {
            let valid = complete(row) && complete(part);
            if let Some(call) = part.get("functionCall") {
                self.start(
                    &call["id"],
                    valid
                        && complete(call)
                        && row["role"] == "model"
                        && part.get("functionResponse").is_none()
                        && call["name"] == "ipython"
                        && call["args"].is_object(),
                    format!("/contents/{i}/parts/{j}/functionCall/args"),
                );
            }
            if let Some(result) = part.get("functionResponse") {
                self.end(
                    &result["id"],
                    valid
                        && complete(result)
                        && row["role"] == "user"
                        && part.get("functionCall").is_none()
                        && result["name"] == "ipython"
                        && result["response"]["result"].is_string(),
                    format!("/contents/{i}/parts/{j}/functionResponse/response/result"),
                );
            }
        }
    }
}

fn complete(row: &Value) -> bool {
    row.get("status").is_none_or(|v| v == "completed")
}

fn history(payload: &Value) -> HashMap<String, Mask> {
    let mut masks = HashMap::new();
    for key in ["messages", "input", "contents"] {
        let Some(rows) = payload[key].as_array() else {
            continue;
        };
        let mut links = Links::default();
        let mut anthropic = Links::default();
        for (i, row) in rows.iter().enumerate() {
            match key {
                "contents" => links.gemini(row, i),
                "messages" => {
                    anthropic.anthropic(row, i);
                    for (j, item) in row["tool_calls"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .enumerate()
                    {
                        let function = &item["function"];
                        links.start(
                            &item["id"],
                            complete(row)
                                && row["role"] == "assistant"
                                && item.get("type").is_none_or(|t| t == "function")
                                && complete(item)
                                && function["name"] == "ipython"
                                && function["arguments"].is_string(),
                            format!("/messages/{i}/tool_calls/{j}/function/arguments"),
                        );
                    }
                    if row["role"] == "tool" {
                        links.end(
                            &row["tool_call_id"],
                            complete(row)
                                && row["content"].is_string()
                                && row.get("name").is_none_or(|v| v == "ipython"),
                            format!("/messages/{i}/content"),
                        );
                    }
                }
                _ if row["type"] == "function_call" => links.start(
                    &row["call_id"],
                    complete(row)
                        && row["name"] == "ipython"
                        && row["arguments"].is_string()
                        && row.get("role").is_none(),
                    format!("/input/{i}/arguments"),
                ),
                _ if row["type"] == "function_call_output" => links.end(
                    &row["call_id"],
                    complete(row)
                        && row["output"].is_string()
                        && row.get("name").is_none_or(|v| v == "ipython")
                        && row.get("role").is_none(),
                    format!("/input/{i}/output"),
                ),
                _ => {}
            }
        }
        for pair in links.0.into_values().chain(anthropic.0.into_values()) {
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
        // Structured arguments are one field, just like JSON-encoded OpenAI arguments.
        // Only the validated top-level pair can grant a mask, never a nested lookalike.
        if scope == Scope::Envelope
            && value.is_object()
            && self.masks.get(path) == Some(&Mask::Arguments)
        {
            let size = path.len();
            let checked = self.visit(value, field, path, depth, Scope::Arguments);
            path.truncate(size);
            if checked == Err(Check::Suspect) {
                let marker = format!("# {WITHHELD}");
                self.remaining = self
                    .remaining
                    .checked_sub(marker.len())
                    .ok_or(Check::Invalid)?;
                *value = json!({"code":marker});
                self.visit(value, field, path, depth, Scope::Embedded)?;
                return Ok(true);
            }
            return checked;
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
