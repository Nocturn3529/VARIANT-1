use super::{ChatProfile, Endpoint};
use crate::credentials::subscription::google;
use crate::sessions::SessionStore;
use serde_json::{json, Value};

impl ChatProfile {
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn api_style(&self) -> &'static str {
        match self.endpoint() {
            Endpoint::Local => "",
            Endpoint::Cloud | Endpoint::Responses => "openai",
            Endpoint::Anthropic => "anthropic",
            Endpoint::Gemini => "gemini",
        }
    }

    pub fn adapter(&self) -> &'static str {
        match self.endpoint() {
            Endpoint::Local => self.local_adapter,
            Endpoint::Cloud => "openai.chat_completions",
            Endpoint::Responses if self.builtin == Some(super::builtin::CODEX) => {
                "openai_codex.responses"
            }
            Endpoint::Responses if self.is_xai_subscription() => "xai.responses",
            Endpoint::Responses => "openai.responses",
            Endpoint::Anthropic => "anthropic.messages",
            Endpoint::Gemini if self.builtin == Some(google::PROVIDER) => {
                "google_ai.generate_content"
            }
            Endpoint::Gemini => "gemini.generate_content",
        }
    }

    pub fn wire_transport(&self) -> &'static str {
        if self.builtin == Some(google::PROVIDER) {
            "cloud_code_assist"
        } else if self.endpoint() == Endpoint::Responses {
            "responses"
        } else {
            ""
        }
    }

    pub fn wire_identity(&self, provider: &str, account_id: &str) -> String {
        let account_id = self
            .grant
            .as_ref()
            .and_then(|grant| grant.principal.as_deref())
            .unwrap_or(account_id);
        let adapter = match (provider, self.endpoint()) {
            (super::builtin::CODEX, Endpoint::Responses)
            | (super::builtin::XAI, Endpoint::Responses)
            | ("anthropic", Endpoint::Anthropic)
            | (google::PROVIDER, Endpoint::Gemini)
            | ("gemini", Endpoint::Gemini)
            | ("hermes", Endpoint::Cloud)
            | (_, Endpoint::Local) => self.adapter(),
            (_, Endpoint::Anthropic) => "anthropic.*",
            (_, Endpoint::Gemini) => "gemini.*",
            (_, Endpoint::Cloud | Endpoint::Responses) => "openai.*",
        };
        SessionStore::wire_identity(
            self.api_style(),
            adapter,
            self.base_url(),
            account_id.trim(),
            self.wire_transport(),
        )
    }

    pub fn projection_route(&self, provider: &str, account_id: &str) -> Value {
        json!({
            "mode":if self.endpoint()==Endpoint::Local {"local"} else {"cloud"},
            "provider":provider,
            "model":self.model(),
            "wire_identity":self.wire_identity(provider, account_id),
        })
    }
}
