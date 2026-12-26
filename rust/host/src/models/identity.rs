use super::{ChatProfile, Endpoint};
use crate::credentials::subscription::google;
use crate::sessions::SessionStore;
use serde_json::{json, Value};

impl Endpoint {
    pub(super) fn api_key_adapter(self) -> Option<&'static str> {
        match self {
            Self::Cloud => Some("openai.chat_completions"),
            Self::Responses => Some("openai.responses"),
            Self::Anthropic => Some("anthropic.messages"),
            Self::Gemini => Some("gemini.generate_content"),
            Self::Local => None,
        }
    }
}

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
            Endpoint::Responses
                if self.builtin == Some(crate::credentials::subscription::CHATGPT) =>
            {
                super::chatgpt::ADAPTER
            }
            Endpoint::Responses if self.builtin == Some(super::builtin::CODEX) => {
                "openai_codex.responses"
            }
            Endpoint::Responses if self.is_xai_subscription() => "xai.responses",
            Endpoint::Gemini if self.builtin == Some(google::PROVIDER) => {
                "google_ai.generate_content"
            }
            endpoint => endpoint.api_key_adapter().unwrap_or(self.local_adapter),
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
            (crate::credentials::subscription::CHATGPT, Endpoint::Responses)
            | (super::builtin::CODEX, Endpoint::Responses)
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

    /// Opaque API-key slot for transient rate limiting only. Subscription
    /// principals are already part of the wire identity.
    pub fn cooldown_slot(&self) -> Option<[u8; 32]> {
        self.grant.as_ref().and_then(|grant| grant.cooldown_slot())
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
