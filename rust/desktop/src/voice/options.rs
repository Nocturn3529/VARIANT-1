use super::{
    Instant, Panel, Settings, Stage, Value,
    credentials::{self, Capability},
    json, label, local_endpoint,
};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub capability: Capability,
    pub provider: String,
}

impl Target {
    pub fn fields(&self) -> &'static [&'static str] {
        match (self.capability, self.provider.as_str()) {
            (Capability::Stt, "local") => &["model_file", "language"],
            (Capability::Stt, "xai") => &["language"],
            (Capability::Stt, "elevenlabs") => &["model", "language"],
            (Capability::Stt, "openai" | "mistral" | "groq" | "deepinfra") => {
                &["model", "language", "base_url"]
            }
            (Capability::Tts, "piper") => &["model_path"],
            (Capability::Tts, "neutts") => &["model", "ref_audio", "ref_text", "device"],
            (Capability::Tts, "kittentts" | "elevenlabs") => &["voice", "model"],
            (Capability::Tts, "edge") => &["voice"],
            (Capability::Tts, "xai") => &["voice", "language"],
            (
                Capability::Tts,
                "kokoro" | "openai" | "mistral" | "deepinfra" | "minimax" | "gemini",
            ) => &["voice", "model", "base_url"],
            _ => &[],
        }
    }

    pub fn locked_endpoint(&self, s: &Settings) -> bool {
        self.capability == Capability::Tts
            && self.provider == s.tts.channel.provider
            && s.tts.enabled
    }

    fn valid(&self, name: &str, value: &str) -> bool {
        if !self.fields().contains(&name) || value.trim() != value || value.chars().any(|c| c.is_control() || matches!(c,'\u{ad}'|'\u{61c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')) { return false; }
        if value.is_empty() {
            return name != "device";
        }
        match name {
            "voice" => label(value) && !matches!(value, "." | ".."),
            "model" => {
                value.len() <= 192
                    && (self.provider != "gemini" || !value.contains('/'))
                    && value.split('/').all(|s| {
                        !matches!(s, "" | "." | "..")
                            && s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"._-:".contains(&b))
                    })
            }
            "language" => {
                value.len() <= 32
                    && value
                        .split('-')
                        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            }
            "model_file" => {
                value.ends_with(".bin")
                    && value.len() <= 255
                    && !value.starts_with('.')
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))
            }
            "model_path" | "ref_audio" | "ref_text" => {
                let path = std::path::Path::new(value);
                let allowed: &[&str] = match name {
                    "model_path" => &["onnx"],
                    "ref_audio" => &["wav", "flac", "m4a", "ogg", "mp3"],
                    _ => &["txt"],
                };
                value.len() <= 4096
                    && path.is_absolute()
                    && !value.starts_with("//")
                    && !value.starts_with(r"\\")
                    && !path
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                    && path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| allowed.iter().any(|x| e.eq_ignore_ascii_case(x)))
            }
            "device" => matches!(value, "cpu" | "cuda" | "mps"),
            "base_url" => {
                value.len() <= 256
                    && (local_endpoint(value) || credentials::fixed(&self.provider) == Some(value))
            }
            _ => false,
        }
    }

    pub fn available(&self, s: &Settings) -> bool {
        s.provider_options
            && !self.fields().is_empty()
            && self.capability.channel(s).lookup(&self.provider).is_some()
    }

    fn request(&self) -> Value {
        json!({"capability":self.capability,"provider":self.provider})
    }
}

#[derive(Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    pub capability: Capability,
    pub provider: String,
    pub fields: BTreeMap<String, String>,
}
impl Options {
    pub fn target(&self) -> Target {
        Target {
            capability: self.capability,
            provider: self.provider.clone(),
        }
    }
    pub(super) fn valid(&self, s: &Settings) -> bool {
        let target = self.target();
        target.available(s) && self.fields.iter().all(|(k, v)| target.valid(k, v))
    }
    pub(super) fn command(&self) -> (&'static str, Value) {
        (
            match self.capability {
                Capability::Tts => "tts_options",
                Capability::Stt => "stt_options",
            },
            json!({"provider":self.provider,"fields":self.fields}),
        )
    }
    pub fn changed(&self, s: &Settings) -> Option<Self> {
        let before = s.editor.as_ref()?;
        let mut edit = self.clone();
        edit.fields
            .retain(|key, value| before.fields.get(key) != Some(value));
        (!edit.fields.is_empty()).then_some(edit)
    }
    pub fn allowed(&self, s: &Settings) -> bool {
        self.valid(s)
            && !self.fields.is_empty()
            && s.editor.as_ref().is_some_and(|before| {
                before.target() == self.target()
                    && self.fields.keys().all(|k| before.fields.contains_key(k))
                    && self.changed(s).as_ref() == Some(self)
            })
            && self.fields.get("voice").is_none_or(|s| !s.is_empty())
            && (!self.fields.contains_key("base_url") || !self.target().locked_endpoint(s))
    }
    pub(super) fn applied(&self, s: &Settings) -> bool {
        s.editor.as_ref().is_some_and(|current| {
            current.target() == self.target()
                && self
                    .fields
                    .iter()
                    .all(|(name, value)| current.fields.get(name) == Some(value))
        })
    }
}

impl Panel {
    pub fn edit_provider(&mut self, target: Option<Target>, now: Instant) -> Option<Value> {
        if !matches!(self.stage, Stage::Ready)
            || target
                .as_ref()
                .is_some_and(|id| !self.state().is_some_and(|s| id.available(s)))
        {
            return None;
        }
        self.target = target;
        Some(self.read(now, None))
    }
    pub(super) fn query(&self, mut read: Value) -> Value {
        if let Some(target) = &self.target {
            read["editor"] = target.request();
        }
        read
    }
}
