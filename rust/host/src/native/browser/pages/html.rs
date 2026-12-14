use super::{row, Request};
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde_json::Value;
use std::{fmt::Write, sync::LazyLock};
use variant1_runtime::{artifacts::ArtifactStore, display};

const INVALID: &str = "Sanitized browser HTML could not be verified.";
const LIMIT: usize = 2 * 1024 * 1024;
const EXCERPT: usize = 64 * 1024;
const TAGS: &[&str] = &[
    "main",
    "section",
    "article",
    "aside",
    "header",
    "footer",
    "nav",
    "div",
    "span",
    "p",
    "blockquote",
    "pre",
    "code",
    "strong",
    "em",
    "b",
    "i",
    "small",
    "mark",
    "sub",
    "sup",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ol",
    "ul",
    "li",
    "dl",
    "dt",
    "dd",
    "figure",
    "figcaption",
    "table",
    "caption",
    "thead",
    "tbody",
    "tfoot",
    "tr",
    "td",
    "th",
    "a",
];
const ROLES: &[&str] = &[
    "",
    "main",
    "heading",
    "region",
    "navigation",
    "banner",
    "contentinfo",
    "complementary",
    "article",
    "list",
    "listitem",
    "table",
    "row",
    "columnheader",
    "rowheader",
    "cell",
    "group",
    "link",
    "button",
    "tab",
    "tabpanel",
    "tablist",
    "alert",
    "status",
    "note",
    "figure",
];

static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)//|[a-z][a-z0-9+.-]*:\S|@|(?:[\pL0-9-]+\.)+[\pL]{2,}\b|",
        r"\b(?:bearer|password|passwd|api[_ -]?key|private[_ -]?key|token|cookie|secret)\b|",
        r"(?:^|[^a-z0-9])(?:sk-|xai-|gh[pousr]_|github_pat_|glpat-|hf_|AIza|AKIA|eyJ)[a-z0-9_-]+"
    ))
    .expect("fixed private text patterns")
});

fn number(value: &Value) -> Result<usize> {
    value
        .as_u64()
        .and_then(|n| n.try_into().ok())
        .context(INVALID)
}

fn opening<'a>(out: &mut String, parts: &'a [Value]) -> Result<&'a str> {
    let tag = parts[0].as_str().context(INVALID)?;
    let role = parts[1].as_str().context(INVALID)?;
    ensure!(TAGS.contains(&tag) && ROLES.contains(&role), INVALID);
    write!(out, "<{tag}")?;
    if !role.is_empty() {
        write!(out, " role=\"{role}\"")?;
    }
    for (name, value) in ["colspan", "rowspan"].into_iter().zip(&parts[2..]) {
        let n = number(value)?;
        if n != 1 {
            ensure!(
                matches!(tag, "td" | "th") && (2..=100).contains(&n),
                INVALID
            );
            write!(out, " {name}=\"{n}\"")?;
        }
    }
    out.push('>');
    Ok(tag)
}

fn render(events: &Value, text: &Value) -> Result<Option<String>> {
    if events == "limit" {
        return Ok(None);
    }
    let events = events
        .as_array()
        .filter(|v| v.len() <= 32768)
        .context(INVALID)?;
    let raw = text
        .as_str()
        .filter(|s| s.len() <= 800000 && s.chars().count() <= 200000)
        .context(INVALID)?;
    let expose = display::text(text, 200000, false) == raw.trim();
    let rendered = raw.encode_utf16().collect::<Vec<_>>();
    let mut permitted = Vec::with_capacity(rendered.len());
    for line in raw.split_inclusive('\n') {
        permitted.resize(
            permitted.len() + line.encode_utf16().count(),
            expose && !PRIVATE.is_match(line),
        );
    }
    let mut cursor = 0;
    let mut stack = Vec::new();
    let mut out = String::from("<!doctype html><html><body>");
    for event in events {
        if event.is_null() {
            let tag = stack.pop().context(INVALID)?;
            write!(out, "</{tag}>")?;
        } else {
            let parts = event.as_array().context(INVALID)?;
            match parts.as_slice() {
                [start, end] => {
                    let (start, end) = (number(start)?, number(end)?);
                    ensure!(
                        cursor <= start && start < end && end <= rendered.len(),
                        INVALID
                    );
                    let fragment = String::from_utf16(&rendered[start..end])
                        .ok()
                        .context(INVALID)?;
                    if permitted[start..end].iter().all(|v| *v) {
                        if cursor < start {
                            out.push(' ');
                        }
                        for ch in fragment.chars() {
                            match ch {
                                '<' => out.push_str("&lt;"),
                                '>' => out.push_str("&gt;"),
                                '&' => out.push_str("&amp;"),
                                '"' => out.push_str("&quot;"),
                                '\'' => out.push_str("&#39;"),
                                c if c.is_control() => out.push(' '),
                                _ => out.push(ch),
                            }
                        }
                    }
                    cursor = end;
                }
                [_, _, _, _] if stack.len() < 64 => stack.push(opening(&mut out, parts)?),
                _ => anyhow::bail!(INVALID),
            }
        }
        if out.len() > LIMIT {
            return Ok(None);
        }
    }
    ensure!(stack.is_empty(), INVALID);
    out.push_str("</body></html>");
    Ok((out.len() <= LIMIT).then_some(out))
}

pub(super) fn approved(request: &Request<'_>) -> bool {
    request.kind() == "managed"
        && request.selection["selection"]["mode"] == "managed"
        && request.selection["selection_source"] == "chat"
        && request.selection["approved_for_process"] == true
}

pub(super) fn supported(request: &Request<'_>, page: &Value) -> bool {
    approved(request)
        && page["owner_chat_id"] == request.call.chat_id
        && page["storage_scope"] == "chat"
        && page["document_epoch"].as_u64().is_some_and(|n| n > 0)
}

fn verify(chat: &str, result: &Value, view: &Value) -> Result<()> {
    let current = row(chat, &result["target"])?;
    let target = &view["target"];
    ensure!(
        result["ok"] == true
            && result["target"] == result["state"]
            && current["storage_scope"] == "chat"
            && current["document_epoch"].as_u64().is_some_and(|n| n > 0)
            && result["target"]["url"] == target["url"]
            && view["schema"] == "variant1.browser-observation-result.v1"
            && target["adapter_kind"] == "managed"
            && ["owner_chat_id", "tab_id", "document_epoch", "url"]
                .iter()
                .all(|k| current[*k] == target[*k])
            && view["snapshot"]["document_epoch"] == current["document_epoch"]
            && view["text"] == result["text"],
        INVALID
    );
    Ok(())
}

fn publish(store: &ArtifactStore, chat: &str, html: &str) -> Result<(String, String)> {
    let reference = store.put_bytes(
        html.as_bytes(),
        "text/html; charset=utf-8",
        "browser_html",
        chat,
    )?;
    Ok((
        reference,
        html[..html.floor_char_boundary(EXCERPT)].to_owned(),
    ))
}

pub(super) async fn attach(
    request: &Request<'_>,
    result: &mut Value,
    view: &mut Value,
) -> Result<()> {
    ensure!(supported(request, &view["target"]), INVALID);
    let chat = request.call.chat_id.clone();
    verify(&chat, result, view)?;
    let events = result["html_structure"].take();
    let text = result["text"].take();
    let html = tokio::task::spawn_blocking(move || render(&events, &text))
        .await
        .ok()
        .context(INVALID)??;
    request.check_journal_selection().await?;
    view["html_sanitized"] = true.into();
    view["snapshot"]["html_sanitized"] = true.into();
    view["snapshot"]["artifacts"]["html"] = Value::Null;
    let Some(html) = html else {
        view["html"] = "".into();
        view["html_ref"] = Value::Null;
        view["html_truncated"] = true.into();
        view["html_status"] = "too_large".into();
        return Ok(());
    };
    let store = request.browser.artifacts.clone();
    let cancel = request.cancel.clone();
    let truncated = html.len() > EXCERPT;
    let (reference, preview) = tokio::task::spawn_blocking(move || {
        ensure!(!cancel.is_cancelled(), INVALID);
        publish(&store, &chat, &html)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .context(INVALID)?;
    request.check_journal_selection().await?;
    view["html_truncated"] = truncated.into();
    view["html"] = preview.into();
    view["html_ref"] = reference.clone().into();
    view["snapshot"]["artifacts"]["html"] = reference.into();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn builds_semantic_markup_only_from_rendered_unicode_ranges() -> Result<()> {
        let source = "A < B & 🚲";
        let structure = json!([
            ["table", "table", 1, 1],
            ["tr", "row", 1, 1],
            ["td", "cell", 2, 3],
            [0, source.encode_utf16().count()],
            null,
            null,
            null
        ]);
        let document = render(&structure, &json!(source))?.unwrap();
        assert_eq!(document,
            "<!doctype html><html><body><table role=\"table\"><tr role=\"row\"><td role=\"cell\" colspan=\"2\" rowspan=\"3\">A &lt; B &amp; 🚲</td></tr></table></body></html>");
        Ok(())
    }

    #[test]
    fn denies_active_tags_attributes_and_forged_spans_without_echo() {
        for structure in [
            json!([["script", "", 1, 1], null]),
            json!([["input", "", 1, 1], null]),
            json!([["a href='private'", "", 1, 1], null]),
            json!([["table", "link\" style=\"private", 1, 1], null]),
            json!([["td", "", 1, 101], null]),
            json!([["a", "", 2, 1], null]),
            json!([{"password":"private"}]),
            json!([[0, "private"]]),
            json!([[1, 3], [2, 3]]),
            json!([[0, 2]]),
            json!([[0, 4]]),
            json!([["p", "", 1, 1]]),
            json!([null]),
        ] {
            let err = render(&structure, &json!("X🚲")).unwrap_err();
            assert_eq!(err.to_string(), INVALID);
        }
    }

    #[test]
    fn filters_urls_and_credentials_even_across_many_text_nodes() -> Result<()> {
        let private = "Visible\nhttps://private.invalid/a\nHidden";
        let spans = (0..private.len()).map(|n| json!([n, n + 1])).collect();
        let document = render(&Value::Array(spans), &json!(private))?.unwrap();
        assert!(document.contains("Visible") && document.contains("Hidden"));
        assert!(!document.contains("private"));
        let token = "password=fixture-secret";
        let document = render(&json!([[0, 6], [6, token.len()]]), &json!(token))?.unwrap();
        assert!(!document.contains("fixture"));
        Ok(())
    }

    #[test]
    fn oversize_or_deep_input_never_creates_partial_html() -> Result<()> {
        assert!(render(&json!("limit"), &json!(""))?.is_none());
        assert!(render(&json!([]), &json!("x".repeat(200001))).is_err());
        let open = json!(["td", "complementary", 100, 100]);
        assert!(render(&Value::Array(vec![open.clone(); 65]), &json!("")).is_err());
        let mut events = vec![json!([0, 200000])];
        for _ in 0..16383 {
            events.extend([open.clone(), Value::Null]);
        }
        assert!(render(&Value::Array(events), &json!("\"".repeat(200000)))?.is_none());
        Ok(())
    }

    #[test]
    fn stores_full_inert_document_in_the_owning_chat_with_bounded_unicode_preview() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = ArtifactStore::open(temp.path())?;
        let text = "🌱".repeat(20000);
        let html = render(&json!([[0, 40000]]), &json!(text))?.unwrap();
        let (reference, excerpt) = publish(&store, "chat-a", &html)?;
        assert!(excerpt.len() <= EXCERPT && html.starts_with(&excerpt));
        assert!(html.len() > EXCERPT);
        store.stat_semantic(
            &reference,
            "chat-a",
            "text/html; charset=utf-8",
            "browser_html",
        )?;
        assert_eq!(
            store.read_bytes_scoped(&reference, "chat-a")?,
            html.as_bytes()
        );
        assert!(store.read_bytes_scoped(&reference, "chat-b").is_err());
        Ok(())
    }

    #[test]
    fn refuses_foreign_or_changed_managed_docs() -> Result<()> {
        let target = json!({"tab_id":"tab","owner_chat_id":"a","storage_scope":"chat",
            "document_epoch":3,"url":"about:blank","adapter_kind":"managed"});
        let result = json!({"ok":true,"target":target,"state":target,"text":"fixture"});
        let view = json!({"schema":"variant1.browser-observation-result.v1","text":"fixture",
            "target":target,"snapshot":{"document_epoch":3}});
        verify("a", &result, &view)?;
        assert!(verify("b", &result, &view).is_err());
        for key in [
            "url",
            "document_epoch",
            "tab_id",
            "owner_chat_id",
            "storage_scope",
        ] {
            let mut other = result.clone();
            other["target"][key] = "other".into();
            other["state"] = other["target"].clone();
            assert!(verify("a", &other, &view).is_err());
        }
        let mut stale = result.clone();
        stale["state"]["document_epoch"] = 4.into();
        assert!(verify("a", &stale, &view).is_err());
        stale = result;
        stale["text"] = "injected".into();
        assert!(verify("a", &stale, &view).is_err());
        Ok(())
    }
}
