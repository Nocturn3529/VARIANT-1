mod files;
mod images;
mod inline;
mod tabs;

use super::{trimmed, SessionHead, SessionStore};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::Path;

const MAX_FILES: usize = 8;
const MAX_ENVELOPE_BYTES: usize = 16 * 1024 * 1024;
const MAX_TEXT_CHARS: usize = 100_000;
const MAX_USER_IMAGES: usize = 4;
const MAX_MODEL_IMAGES: usize = 8;
const IMAGE_BUDGET: usize = 18_000_000;

pub struct ChatInput {
    pub display_text: String,
    pub attachments: Vec<Value>,
    pub content: Value,
    owner: String,
    referenced: bool,
}

fn field<'a>(item: &'a Value, key: &str) -> &'a str {
    item[key].as_str().unwrap_or_default()
}

fn label(raw: &str) -> String {
    let raw = trimmed(raw);
    let name = raw.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    if name.is_empty()
        || raw
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("data:"))
    {
        return "file".into();
    }
    name.chars()
        .take(200)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

pub(super) fn transient(block: &Value) -> bool {
    matches!(
        block["type"].as_str(),
        Some("image" | "image_url" | "input_image" | "input_file" | "document" | "file")
    ) || [
        "image_url",
        "data_b64",
        "image_b64",
        "file_data",
        "attachments",
    ]
    .iter()
    .any(|key| block.get(*key).is_some())
}

fn file_chip(name: &str, kind: &str) -> Value {
    let kind = match kind {
        "image" | "folder" | "path" => kind,
        _ => "text",
    };
    json!({"name":label(name),"kind":kind})
}

pub(super) fn metadata(source: &Value, data: &mut Value, stored: bool) {
    let mut files = Vec::new();
    let mut refs = Vec::new();
    for item in source["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .take(24)
    {
        let kind = field(item, "kind").trim().to_ascii_lowercase();
        if kind == "browser_tab" {
            if !stored && refs.len() < 8 {
                if let Some(tab) = tabs::reference(item) {
                    refs.push(tab);
                }
            }
        } else if !trimmed(field(item, "name")).is_empty() {
            files.push(file_chip(field(item, "name"), &kind));
        }
    }
    if stored {
        refs.extend(
            source["references"]
                .as_array()
                .into_iter()
                .flatten()
                .take(8)
                .filter_map(tabs::reference),
        );
    }
    if !files.is_empty() {
        data["attachments"] = Value::Array(files);
    }
    if !refs.is_empty() {
        data["references"] = Value::Array(refs);
    }
}

fn envelope<'a>(text: &str, raw: &'a Value) -> Result<&'a [Value]> {
    ensure!(text.len() <= 8 * 1024 * 1024, "message too large");
    if raw.is_null() {
        return Ok(&[]);
    }
    let rows = raw.as_array().context("attachments must be an array")?;
    ensure!(
        rows.len() <= MAX_FILES,
        "at most {MAX_FILES} attachments can be sent in one message"
    );
    let mut budget = MAX_ENVELOPE_BYTES - text.len();
    for row in rows {
        ensure!(row.is_object(), "each attachment must be an object");
        for key in [
            "path",
            "name",
            "kind",
            "type",
            "mime",
            "media_type",
            "data",
            "text",
        ] {
            if row[key].is_null() {
                continue;
            }
            let s = row[key]
                .as_str()
                .with_context(|| format!("attachment {key} must be text"))?;
            budget = budget
                .checked_sub(s.len())
                .context("attachments exceed message budget")?;
        }
        for key in ["kind", "type", "mime", "media_type"] {
            ensure!(field(row, key).len() <= 512, "invalid attachment type");
        }
        let path = trimmed(field(row, "path"));
        if !path.is_empty() {
            files::validate(path)?;
        }
    }
    Ok(rows)
}

fn display(labels: &[Value]) -> String {
    match labels {
        [] => "Attachment unavailable".into(),
        [file] if file["kind"] == "image" => format!("📷 {}", field(file, "name")),
        [file] => format!("Attached {}", field(file, "name")),
        files => {
            let titles: Vec<_> = files
                .iter()
                .take(3)
                .map(|item| field(item, "name"))
                .collect();
            let more = if files.len() > 3 {
                format!(" +{}", files.len() - 3)
            } else {
                String::new()
            };
            format!(
                "Attached {} files: {}{more}",
                files.len(),
                titles.join(", ")
            )
        }
    }
}

#[derive(Default)]
struct Composer {
    suffix: String,
    labels: Vec<Value>,
    images: Vec<Value>,
    originals: usize,
    b64_len: usize,
}

impl Composer {
    fn chip(&mut self, name: &str, kind: &str) {
        let chip = file_chip(name, kind);
        let key = field(&chip, "name").to_lowercase();
        if !self
            .labels
            .iter()
            .any(|row| row["kind"] == chip["kind"] && field(row, "name").to_lowercase() == key)
        {
            self.labels.push(chip);
        }
    }

    fn omit(&mut self, name: &str) {
        self.suffix.push_str(&format!(
            "\n\n[Attached image omitted: {name} (maximum {MAX_USER_IMAGES} images per message)]"
        ));
    }

    fn pixels(&mut self, name: &str, observations: Vec<images::Observation>) {
        if self.originals >= MAX_USER_IMAGES {
            self.omit(name);
            return;
        }
        let prior = self.images.len();
        let count = observations.len();
        for observation in observations {
            if self.images.len() >= MAX_MODEL_IMAGES
                || self.b64_len + observation.b64_len > IMAGE_BUDGET
            {
                break;
            }
            self.b64_len += observation.b64_len;
            self.images.push(observation.block);
        }
        if self.images.len() == prior {
            self.suffix.push_str(&format!(
                "\n\n[Attached image omitted: {name} (model image context budget exhausted)]"
            ));
            return;
        }
        self.originals += 1;
        self.suffix
            .push_str(&format!("\n\n[Attached image: {name}]"));
        self.chip(name, "image");
        if self.images.len() - prior < count {
            self.suffix.push_str(&format!(
                "\n[Image detail views omitted: {name} (model image context budget reached)]"
            ));
        }
    }

    fn attach(&mut self, row: &Value, root: &Path) -> Result<()> {
        let name = label(field(row, "name"));
        let alias = |key, other| {
            let first = field(row, key);
            trimmed(if first.is_empty() {
                field(row, other)
            } else {
                first
            })
            .to_ascii_lowercase()
        };
        let kind = alias("kind", "type");
        let mime = alias("mime", "media_type");
        let path = trimmed(field(row, "path"));
        let image = kind == "image" || mime.starts_with("image/");
        let text = matches!(kind.as_str(), "text" | "file")
            || mime.starts_with("text/")
            || matches!(mime.as_str(), "application/json" | "application/xml")
            || !row["text"].is_null();
        let tiles = self.images.is_empty();
        if image && self.originals >= MAX_USER_IMAGES {
            self.omit(&name);
            return Ok(());
        }
        let mut failure = None;
        if !path.is_empty() {
            match files::load(path, image, &mime, tiles)
                .context("unable to read the selected attachment safely")?
            {
                files::Loaded::Pixels(images) => {
                    self.pixels(&name, images);
                    return Ok(());
                }
                files::Loaded::File { name, kind, suffix } => {
                    self.suffix.push_str(&suffix);
                    self.chip(&name, kind);
                    return Ok(());
                }
                files::Loaded::Unavailable(why) => failure = Some(why),
            }
        }
        if image {
            match images::inline(field(row, "data"))
                .and_then(|raw| images::prepare(&raw, &mime, tiles))
            {
                Ok(images) => self.pixels(&name, images),
                Err(_) => self.suffix.push_str(&failure.unwrap_or_else(|| {
                    format!("\n\n[Attached image invalid or missing data: {name}]")
                })),
            }
        } else if text && !trimmed(field(row, "text")).is_empty() {
            let body = field(row, "text");
            if body.len() as u64 > files::INLINE {
                self.suffix.push_str(
                    &files::stage(root, &name, body)
                        .context("unable to verify the staged attachment")?,
                );
            } else {
                self.suffix
                    .push_str(&format!("\n\n[Attached file: {name}]\n{body}"));
            }
            self.chip(&name, "text");
        } else if let Some(why) = failure {
            self.suffix.push_str(&why);
        } else if text {
            let name = format!("{name} (empty)");
            self.suffix
                .push_str(&format!("\n\n[Attached file: {name}]"));
            self.chip(&name, "text");
        } else {
            self.suffix.push_str(&format!("\n\n[Attached file: {name} — binary types are not inlined; attach an image/text file or provide its readable local path.]"));
            self.chip(&name, "text");
        }
        Ok(())
    }

    fn finish(mut self, owner: &str, text: &str) -> ChatInput {
        let marker = "\n\n…(attachment text truncated at 100,000 characters total)";
        if self.suffix.chars().count() > MAX_TEXT_CHARS {
            self.suffix = self
                .suffix
                .chars()
                .take(MAX_TEXT_CHARS - marker.chars().count())
                .collect();
            self.suffix.truncate(self.suffix.trim_end().len());
            self.suffix.push_str(marker);
        }
        let composer = trimmed(text);
        let display_text = if composer.is_empty() && !self.suffix.is_empty() {
            display(&self.labels)
        } else {
            composer.into()
        };
        let mut model_text = composer.to_owned();
        model_text.push_str(if model_text.is_empty() {
            self.suffix.trim()
        } else {
            self.suffix.trim_end()
        });
        let content = if self.images.is_empty() {
            model_text.into()
        } else {
            let mut block = json!({"type":"text"});
            block["text"] = model_text.into();
            self.images.insert(0, block);
            Value::Array(self.images)
        };
        ChatInput {
            display_text,
            attachments: self.labels,
            content,
            owner: owner.to_owned(),
            referenced: false,
        }
    }
}

impl SessionStore {
    pub fn gateway_content(&self, turn: &crate::gateway::Turn) -> Result<Value> {
        let mut composer = Composer::default();
        turn.attachments.visit(|item, bytes| {
            let name = field(item, "name");
            let mime = field(item, "mime");
            if item["kind"] == "image" {
                if composer.originals >= MAX_USER_IMAGES {
                    composer.omit(name);
                } else if let Ok(pixels) = images::prepare(bytes, mime, composer.images.is_empty())
                {
                    composer.pixels(name, pixels);
                } else {
                    composer
                        .suffix
                        .push_str(&format!("\n\n[Attached image unavailable: {name}]"));
                }
            } else if let Some(body) = (bytes.len() as u64 <= files::INLINE)
                .then(|| std::str::from_utf8(bytes).ok())
                .flatten()
                .filter(|body| !body.contains('\0'))
            {
                composer
                    .suffix
                    .push_str(&format!("\n\n[Attached file: {name}]\n{body}"));
            } else {
                composer.suffix.push_str(&format!(
                    "\n\n[Attachment stored locally, contents unavailable in messaging: {name}]"
                ));
            }
        })?;
        Ok(composer.finish(&turn.ticket.session_id, &turn.text).content)
    }

    pub fn prepare_chat_input(
        &self,
        head: &SessionHead,
        text: &str,
        attachments: &Value,
    ) -> Result<ChatInput> {
        let rows = envelope(text, attachments)?;
        ensure!(self.head(&head.session_id)? == *head, "chat head changed");
        if ChatInput::requires_inline(attachments) {
            return inline::compose(rows, &head.session_id, text);
        }
        let mut composer = Composer::default();
        for row in rows {
            composer.attach(row, &self.attachment_root)?;
        }
        Ok(composer.finish(&head.session_id, text))
    }
}
