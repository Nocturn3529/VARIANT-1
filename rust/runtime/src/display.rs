use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static REDACT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
    r"(?is:-----BEGIN(?: [A-Z0-9]+)? PRIVATE KEY-----.*?-----END(?: [A-Z0-9]+)? PRIVATE KEY-----)",
    r"|(?i:\b(?:(?:proxy-)?authorization\s*[:=]\s*)?(?:bearer|basic)\s+[a-z0-9._~+/=-]{12,})",
    r"|(?:sk-|xai-|glpat-)[A-Za-z0-9_-]{16,}|(?:gh[pousr]_|github_pat_|hf_)[A-Za-z0-9_]{20,}",
    r"|AIza[A-Za-z0-9_-]{24,}|AKIA[A-Z0-9]{16}|eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
    r#"|(?i:\b(?:api[_-]?key|password|passwd|client[_-]?secret|access[_-]?token|refresh[_-]?token|cookie|secret)"#,
    r#"["']?\s*[:=]\s*(?:"(?:\\.|[^"\\])*"|'[^']*'|[^,;\s]+))"#,
    r#"|(?i:https?://[^\s"']+[?&](?:X-Amz-Signature|Signature|sig|token|access_token)=[^\s"']+)"#,
)).expect("fixed display patterns")
});

pub(crate) fn redact(raw: &str) -> std::borrow::Cow<'_, str> {
    REDACT.replace_all(raw, "[credential redacted]")
}

pub fn text(value: &Value, limit: usize, preview: bool) -> String {
    let text = value.as_str().unwrap_or_default().trim();
    let cleaned = redact(text);
    let size = cleaned.chars().count();
    if size <= limit {
        return cleaned.into_owned();
    }
    if !preview {
        return cleaned.chars().take(limit).collect();
    }
    let suffix = format!("\n[Preview truncated: {size} characters total]");
    let mut prefix: String = cleaned
        .chars()
        .take(limit.saturating_sub(suffix.len()))
        .collect();
    if let Some(index) = prefix.rfind('\n') {
        if prefix[..index].chars().count() > prefix.chars().count() / 2 {
            prefix.truncate(index);
        }
    }
    prefix + &suffix
}
