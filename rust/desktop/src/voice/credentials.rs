use super::{Channel, Settings, Value};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[cfg(test)]
mod tests;

pub const KEY_LIMIT: usize = 8192;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Capability {
    Stt,
    Tts,
}

impl Capability {
    pub fn title(self) -> &'static str {
        match self {
            Self::Tts => "Spoken replies",
            Self::Stt => "Transcription",
        }
    }
    pub fn channel(self, s: &Settings) -> &Channel {
        match self {
            Self::Tts => &s.tts.channel,
            Self::Stt => &s.stt,
        }
    }
}

pub(crate) fn fixed(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "openai" => "https://api.openai.com/v1",
        "groq" => "https://api.groq.com/openai/v1",
        "mistral" => "https://api.mistral.ai/v1",
        "xai" => "https://api.x.ai/v1",
        "elevenlabs" => "https://api.elevenlabs.io",
        "deepinfra" => "https://api.deepinfra.com/v1/openai",
        "gemini" => "https://generativelanguage.googleapis.com/v1beta",
        "minimax" => "https://api.minimax.io/v1/t2a_v2",
        _ => return None,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listing {
    schema: String,
    pub access: bool,
    pub items: Vec<Target>,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub capability: Capability,
    pub provider: String,
    pub destination: String,
    pub stored: bool,
    pub shared_provider: String,
}

#[derive(Clone, PartialEq)]
pub struct Edit {
    pub target: Target,
    pub clear: bool,
}

impl Listing {
    pub(super) fn parse(v: &Value, settings: &Settings) -> Option<Self> {
        if v["items"].as_array()?.len() > 13 {
            return None;
        }
        let listing = Self::deserialize(v).ok()?;
        let mut seen = HashSet::new();
        (listing.schema == "variant1.speech-credentials.v1"
            && (listing.access || listing.items.is_empty())
            && listing
                .items
                .iter()
                .all(|i| i.valid(settings) && seen.insert((i.capability, i.provider.as_str()))))
        .then_some(listing)
    }
}

impl Target {
    fn valid(&self, settings: &Settings) -> bool {
        let id = self.provider.as_str();
        let channel = self.capability.channel(settings);
        let Some(row) = channel.lookup(id) else {
            return false;
        };
        row.kind == "cloud"
            && row.destination == self.destination
            && fixed(id) == Some(self.destination.as_str())
            && self.shared_provider == if id == "elevenlabs" { "" } else { id }
            && match self.capability {
                Capability::Stt => !matches!(id, "gemini" | "minimax"),
                Capability::Tts => id != "groq",
            }
    }
    pub fn selected(&self, s: &Settings) -> bool {
        self.capability.channel(s).provider == self.provider
    }
}

impl Edit {
    pub fn action(&self) -> &'static str {
        if self.clear {
            "Clear key"
        } else if self.target.stored {
            "Replace key"
        } else {
            "Save key"
        }
    }
    pub fn ready(&self, key: &str) -> bool {
        if self.clear {
            self.target.stored && key.is_empty()
        } else {
            (1..=KEY_LIMIT).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic())
        }
    }
    fn operation(&self) -> &'static str {
        if self.clear { "clear" } else { "set" }
    }
    fn lookup<'a>(&self, s: &'a Settings) -> Option<&'a Target> {
        let listing = s.credentials.as_ref().filter(|l| l.access)?;
        listing.items.iter().find(|i| {
            i.capability == self.target.capability
                && i.provider == self.target.provider
                && i.destination == self.target.destination
        })
    }
    pub(super) fn allowed(&self, s: &Settings) -> bool {
        (!self.clear || self.target.stored) && self.lookup(s) == Some(&self.target)
    }
    pub(super) fn applied(&self, s: &Settings) -> bool {
        self.lookup(s).is_some_and(|i| i.stored != self.clear)
    }
    pub(super) fn fields(&self) -> Value {
        serde_json::json!({"operation":self.operation(),"capability":self.target.capability,"provider":self.target.provider,"destination":self.target.destination})
    }
    pub(super) fn accepts(&self, ack: &Value) -> bool {
        ack.as_object().is_some_and(|r| r.len() == 8)
            && self
                .fields()
                .as_object()
                .unwrap()
                .iter()
                .all(|(k, v)| &ack[k] == v)
    }
}
