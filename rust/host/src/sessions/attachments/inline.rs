use super::{field, images, label, ChatInput, Composer, MAX_TEXT_CHARS, MAX_USER_IMAGES};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::collections::HashSet;

impl ChatInput {
    pub fn requires_inline(attachments: &Value) -> bool {
        attachments
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row.get("inline_only").is_some()))
    }
}

pub(super) fn compose(rows: &[Value], owner: &str, text: &str) -> Result<ChatInput> {
    let image_count = rows.iter().filter(|row| row["kind"] == "image").count();
    ensure!(image_count <= MAX_USER_IMAGES, "too many images");
    let mut names = HashSet::new();
    let mut composer = Composer::default();
    for row in rows {
        let fields = row.as_object().context("invalid attachment")?;
        let name = field(row, "name");
        ensure!(
            row["inline_only"] == true && name == label(name) && names.insert(name.to_lowercase()),
            "invalid or duplicate attachment name"
        );
        match field(row, "kind") {
            "text" if fields.len() == 4 => {
                let body = field(row, "text");
                ensure!(
                    !body.trim().is_empty()
                        && !body.contains('\0')
                        && body.len() <= MAX_TEXT_CHARS * 4,
                    "invalid attachment text"
                );
                composer
                    .suffix
                    .push_str(&format!("\n\n[Attached file: {name}]\n"));
                composer.suffix.push_str(body);
                composer.chip(name, "text");
            }
            "image" if fields.len() == 5 => {
                let frames =
                    images::snapshot(field(row, "data"), field(row, "mime"), image_count == 1)?;
                composer.pixels(name, frames);
            }
            _ => bail!("invalid inline attachment"),
        }
        ensure!(
            composer.suffix.chars().count() <= MAX_TEXT_CHARS,
            "inline attachments exceed the text budget"
        );
    }
    ensure!(composer.originals == image_count, "image budget exceeded");
    Ok(composer.finish(owner, text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_limit_counts_headers_and_unicode_scalars_without_truncation() -> Result<()> {
        let caption = "\n\n[Attached file: 例.md]\n";
        let body = "é".repeat(MAX_TEXT_CHARS - caption.chars().count());
        let row = json!({"name":"例.md","kind":"text","text":body,"inline_only":true});
        let input = compose(std::slice::from_ref(&row), "chat", "")?;
        assert_eq!(input.content, format!("{}{}", caption.trim_start(), body));
        assert!(compose(
            &[json!({"text":body+"x","kind":"text","name":"例.md","inline_only":true})],
            "chat",
            ""
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn path_and_legacy_rows_cannot_fall_through_to_another_mode() {
        let old = json!({"kind":"text","name":"a","text":"old"});
        let new = json!({"kind":"text","name":"b","text":"new","inline_only":true});
        let mut rows = json!([old, new]);
        for _ in 0..2 {
            assert!(ChatInput::requires_inline(&rows));
            assert!(compose(rows.as_array().unwrap(), "chat", "").is_err());
            rows.as_array_mut().unwrap().reverse();
        }
        let path = json!({"kind":"text","name":"c","inline_only":true,"path":"/unselected"});
        assert!(compose(&[path], "chat", "").is_err());
    }
}
