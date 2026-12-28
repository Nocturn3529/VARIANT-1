use super::{ChatOptions, ChatProfile, Endpoint, ResponseError};
use crate::credentials::subscription::{google, CHATGPT, WORKSPACE, WORKSPACE_BASE};
use reqwest::header::HeaderValue;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(super) const CODEX: &str = "openai-codex";
pub(super) const CODEX_MODELS: &str =
    "https://chatgpt.com/backend-api/codex/models?client_version=1.0.0";
pub(super) const CODEX_RESPONSES: &str = "https://chatgpt.com/backend-api/codex/responses";
pub(super) const XAI: &str = "xai";
pub(super) const XAI_BASE: &str = "https://api.x.ai/v1";
pub(super) const XAI_RESPONSES: &str = "https://api.x.ai/v1/responses";

pub(super) fn xai_model(model: &str) -> bool {
    super::catalog::valid_name(model)
        && model.strip_prefix("grok-").is_some_and(|name| {
            name.bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

pub(super) fn codex_model(model: &str) -> bool {
    model.strip_prefix("gpt-").is_some_and(|name| {
        name.bytes().any(|b| b.is_ascii_alphanumeric())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    })
}

pub(super) struct Builtin {
    pub id: &'static str,
    pub base: &'static str,
    pub name: &'static str,
    pub reasoning: bool,
    pub vision: bool,
}

const fn provider(
    id: &'static str,
    base: &'static str,
    name: &'static str,
    reasoning: bool,
    vision: bool,
) -> Builtin {
    Builtin {
        id,
        base,
        name,
        reasoning,
        vision,
    }
}

pub(super) const SUBSCRIPTIONS: &[Builtin] = &[
    provider(CHATGPT, super::chatgpt::BASE, "ChatGPT", true, true),
    provider(
        google::PROVIDER,
        google::BASE,
        "Google AI (Antigravity)",
        true,
        true,
    ),
    provider(
        WORKSPACE,
        WORKSPACE_BASE,
        "OpenCode Go Workspace",
        true,
        true,
    ),
    provider(
        CODEX,
        "https://chatgpt.com/backend-api/codex",
        "OpenAI Codex (ChatGPT OAuth)",
        true,
        true,
    ),
    provider(
        "minimax-oauth",
        "https://api.minimax.io/anthropic",
        "MiniMax (OAuth)",
        true,
        false,
    ),
    provider(
        "minimax-oauth-cn",
        "https://api.minimaxi.com/anthropic",
        "MiniMax China (OAuth)",
        true,
        false,
    ),
];

pub(super) const PROVIDERS: &[Builtin] = &[
    provider(
        "anthropic",
        "https://api.anthropic.com",
        "Anthropic",
        true,
        true,
    ),
    provider("openai", "https://api.openai.com/v1", "OpenAI", true, true),
    provider(XAI, XAI_BASE, "xAI", true, true),
    provider(
        "nvidia",
        "https://integrate.api.nvidia.com/v1",
        "NVIDIA NIM",
        true,
        false,
    ),
    provider(
        "gemini",
        "https://generativelanguage.googleapis.com/v1beta",
        "Google Gemini",
        true,
        true,
    ),
    provider(
        "openrouter",
        "https://openrouter.ai/api/v1",
        "OpenRouter",
        true,
        true,
    ),
    provider(
        "deepseek",
        "https://api.deepseek.com/v1",
        "DeepSeek",
        true,
        false,
    ),
    provider(
        "fireworks",
        "https://api.fireworks.ai/inference/v1",
        "Fireworks AI",
        true,
        true,
    ),
    provider(
        "deepinfra",
        "https://api.deepinfra.com/v1/openai",
        "DeepInfra",
        true,
        true,
    ),
    provider(
        "nebius-token-factory",
        "https://api.tokenfactory.nebius.com/v1",
        "Nebius Token Factory",
        true,
        true,
    ),
    provider(
        "upstage",
        "https://api.upstage.ai/v1",
        "Upstage Solar",
        true,
        false,
    ),
    provider(
        "ai-gateway",
        "https://ai-gateway.vercel.sh/v1",
        "Vercel AI Gateway",
        true,
        true,
    ),
    provider(
        "tencent-tokenhub",
        "https://tokenhub.tencentmaas.com/v1",
        "Tencent TokenHub",
        false,
        false,
    ),
    provider(
        "tencent-tokenplan",
        "https://api.lkeap.cloud.tencent.com/plan/anthropic",
        "Tencent TokenPlan",
        true,
        false,
    ),
    provider(
        "alibaba",
        "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        "Alibaba DashScope",
        false,
        false,
    ),
    provider(
        "alibaba-cn",
        "https://dashscope.aliyuncs.com/compatible-mode/v1",
        "Alibaba DashScope (China)",
        false,
        false,
    ),
    provider(
        "alibaba-token-plan",
        "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1",
        "Alibaba Token Plan",
        false,
        false,
    ),
    provider(
        "alibaba-token-plan-cn",
        "https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1",
        "Alibaba Token Plan (China)",
        false,
        false,
    ),
    provider(
        "alibaba-coding-plan",
        "https://coding-intl.dashscope.aliyuncs.com/v1",
        "Alibaba Coding Plan",
        false,
        false,
    ),
    provider(
        "alibaba-coding-plan-cn",
        "https://coding.dashscope.aliyuncs.com/v1",
        "Alibaba Coding Plan (China)",
        false,
        false,
    ),
    provider(
        "commandcode",
        "https://api.commandcode.ai/provider/v1",
        "CommandCode",
        true,
        true,
    ),
    provider(
        "commandcode-anthropic",
        "https://api.commandcode.ai/provider/v1",
        "CommandCode (Anthropic)",
        true,
        true,
    ),
    provider(
        "arcee",
        "https://api.arcee.ai/api/v1",
        "Arcee AI",
        false,
        false,
    ),
    provider(
        "copilot",
        "https://api.githubcopilot.com",
        "GitHub Copilot",
        false,
        true,
    ),
    provider(
        "gmi",
        "https://api.gmi-serving.com/v1",
        "GMI Cloud",
        false,
        false,
    ),
    provider(
        "huggingface",
        "https://router.huggingface.co/v1",
        "Hugging Face",
        false,
        false,
    ),
    provider(
        "kilocode",
        "https://api.kilo.ai/api/gateway",
        "Kilo Gateway",
        false,
        true,
    ),
    provider(
        "kimi-coding",
        "https://api.moonshot.ai/v1",
        "Kimi Coding",
        true,
        false,
    ),
    provider(
        "kimi-coding-cn",
        "https://api.moonshot.cn/v1",
        "Kimi / Moonshot (China)",
        true,
        false,
    ),
    provider(
        "minimax",
        "https://api.minimax.io/anthropic",
        "MiniMax",
        true,
        false,
    ),
    provider(
        "minimax-cn",
        "https://api.minimaxi.com/anthropic",
        "MiniMax (China)",
        true,
        false,
    ),
    provider(
        "nous",
        "https://inference.nousresearch.com/v1",
        "Nous Portal",
        false,
        false,
    ),
    provider(
        "novita",
        "https://api.novita.ai/openai/v1",
        "Novita AI",
        false,
        false,
    ),
    provider(
        "opencode-zen",
        "https://opencode.ai/zen/v1",
        "OpenCode Zen",
        true,
        true,
    ),
    provider(
        "opencode-go",
        "https://opencode.ai/inference/go",
        "OpenCode Go",
        true,
        true,
    ),
    provider(
        "qwen",
        "https://portal.qwen.ai/v1",
        "Qwen Portal",
        false,
        false,
    ),
    provider(
        "stepfun",
        "https://api.stepfun.ai/step_plan/v1",
        "StepFun",
        false,
        false,
    ),
    provider(
        "xiaomi",
        "https://api.xiaomimimo.com/v1",
        "Xiaomi MiMo",
        true,
        false,
    ),
    provider("zai", "https://api.z.ai/api/paas/v4", "Z.AI", true, false),
];

fn wire(provider: &str, model: &str) -> Result<Endpoint, ResponseError> {
    match provider {
        "anthropic" | "minimax" | "minimax-cn" | "commandcode-anthropic" | "tencent-tokenplan" => {
            Ok(Endpoint::Anthropic)
        }
        "gemini" => Ok(Endpoint::Gemini),
        "opencode-go" | "opencode-zen" => {
            if model.starts_with("gpt-")
                || model.starts_with("grok-")
                || model.starts_with("muse-spark-")
                || matches!(
                    model,
                    "muse-ember-1.1-free" | "crouton-alpha-free" | "subq-savant-1.4-free"
                )
            {
                return Ok(Endpoint::Responses);
            }
            if model.starts_with("claude-")
                || matches!(
                    model,
                    "qwen3.8-flash"
                        | "qwen3.7-max"
                        | "qwen3.7-plus"
                        | "qwen3.6-plus"
                        | "qwen3.5-plus"
                        | "qwen4-max"
                        | "qwen4-max-free"
                )
                || (provider == "opencode-go"
                    && matches!(model, "qwen3.8-max" | "minimax-m3" | "minimax-m2.7"))
            {
                return Ok(Endpoint::Anthropic);
            }
            if model.starts_with("gemini-") {
                return Ok(Endpoint::Gemini);
            }
            Ok(Endpoint::Cloud)
        }
        _ => Ok(Endpoint::Cloud),
    }
}

impl ChatProfile {
    pub fn subscription_providers() -> impl Iterator<Item = &'static str> {
        SUBSCRIPTIONS.iter().map(|entry| entry.id)
    }

    pub fn subscription_name(provider: &str) -> Option<&'static str> {
        SUBSCRIPTIONS
            .iter()
            .find(|entry| entry.id == provider)
            .map(|entry| entry.name)
    }

    pub fn subscription_base(provider: &str) -> Option<&'static str> {
        SUBSCRIPTIONS
            .iter()
            .find(|entry| entry.id == provider)
            .map(|entry| entry.base)
    }

    pub fn subscription_default(provider: &str) -> Option<&'static str> {
        if matches!(provider, CHATGPT | WORKSPACE | google::PROVIDER) {
            return None;
        }
        Self::subscription_base(provider).map(|_| {
            if provider == CODEX {
                "gpt-5.3-codex-spark"
            } else {
                "MiniMax-M2.7"
            }
        })
    }

    pub fn xai_subscription(model: &str) -> Result<Self, ResponseError> {
        if !xai_model(model) {
            return Err(ResponseError::Configuration);
        }
        let mut profile = Self::new(Endpoint::Responses, XAI_BASE, model, None)?;
        profile.builtin = Some(XAI);
        Ok(profile)
    }

    pub fn is_xai_subscription(&self) -> bool {
        self.builtin == Some(XAI)
            && self.endpoint() == Endpoint::Responses
            && self.base_url() == XAI_BASE
            && self.url() == XAI_RESPONSES
            && xai_model(self.model())
    }

    pub(super) fn subscription(provider: &str, model: &str) -> Result<Self, ResponseError> {
        if provider == XAI {
            return Self::xai_subscription(model);
        }
        let entry = SUBSCRIPTIONS
            .iter()
            .find(|entry| entry.id == provider)
            .ok_or(ResponseError::Configuration)?;
        if !super::catalog::valid_name(model) {
            return Err(ResponseError::Configuration);
        }
        let mut profile = if provider == CHATGPT {
            if !super::chatgpt::slug(model) {
                return Err(ResponseError::Configuration);
            }
            let mut profile = Self::new(Endpoint::Responses, entry.base, model, None)?;
            profile
                .headers
                .insert("user-agent", HeaderValue::from_static("VARIANT-1"));
            profile
        } else if provider == google::PROVIDER {
            if !google::model(model) {
                return Err(ResponseError::Configuration);
            }
            let mut profile = Self::new(Endpoint::Gemini, google::BASE, model, None)?;
            profile.url = google::STREAM.into();
            profile
                .headers
                .insert("user-agent", HeaderValue::from_static(google::AGENT));
            profile
        } else if provider == WORKSPACE {
            let endpoint = wire("opencode-go", model)?;
            let suffix = match endpoint {
                Endpoint::Cloud | Endpoint::Responses => "openai/v1",
                Endpoint::Anthropic => "anthropic/v1",
                Endpoint::Gemini => "google/v1beta",
                Endpoint::Local => return Err(ResponseError::Configuration),
            };
            let mut profile =
                Self::new(endpoint, &format!("{WORKSPACE_BASE}/{suffix}"), model, None)?;
            profile
                .headers
                .insert("user-agent", HeaderValue::from_static("VARIANT-1"));
            profile
        } else if provider == CODEX {
            if !codex_model(model) {
                return Err(ResponseError::Configuration);
            }
            let mut profile = Self::new(Endpoint::Responses, entry.base, model, None)?;
            profile.url = CODEX_RESPONSES.to_owned();
            profile
                .headers
                .insert("originator", HeaderValue::from_static("VARIANT-1"));
            profile
                .headers
                .insert("user-agent", HeaderValue::from_static("VARIANT-1/0.1.0"));
            profile
        } else {
            Self::new(Endpoint::Anthropic, entry.base, model, None)?
        };
        profile.builtin = Some(entry.id);
        Ok(profile)
    }

    pub fn builtin_capabilities(id: &str) -> Option<(bool, bool)> {
        PROVIDERS
            .iter()
            .find(|profile| profile.id == id)
            .map(|profile| (profile.reasoning, profile.vision))
    }

    pub fn builtin_providers() -> impl Iterator<Item = &'static str> {
        PROVIDERS.iter().map(|row| row.id)
    }

    pub fn builtin_name(provider: &str) -> Option<&'static str> {
        PROVIDERS
            .iter()
            .find(|row| row.id == provider)
            .map(|row| row.name)
    }

    pub fn builtin_base(provider: &str) -> Option<&'static str> {
        PROVIDERS
            .iter()
            .find(|row| row.id == provider)
            .map(|row| row.base)
    }

    pub fn builtin_adapter(provider: &str, model: &str) -> Option<&'static str> {
        Self::builtin_base(provider)?;
        wire(provider, model).ok()?.api_key_adapter()
    }

    pub fn builtin(provider: &str, model: &str) -> Result<Self, ResponseError> {
        Self::resolve_builtin(provider, model, None)
    }

    pub fn builtin_loopback(
        provider: &str,
        model: &str,
        base_url: &str,
    ) -> Result<Self, ResponseError> {
        Self::resolve_builtin(provider, model, Some(base_url))
    }

    fn resolve_builtin(
        provider: &str,
        model: &str,
        local: Option<&str>,
    ) -> Result<Self, ResponseError> {
        let entry = PROVIDERS
            .iter()
            .find(|row| row.id == provider)
            .ok_or(ResponseError::Configuration)?;
        let (name, base) = (entry.id, entry.base);
        if model.trim() != model || model.is_empty() || model.chars().any(char::is_control) {
            return Err(ResponseError::Configuration);
        }
        let mut profile = Self::new(wire(name, model)?, local.unwrap_or(base), model, None)?;
        if local.is_some() && !profile.is_loopback() {
            return Err(ResponseError::Configuration);
        }
        if local.is_none() && matches!(provider, "deepinfra" | "zai") {
            profile.url = format!("{base}/chat/completions");
        }
        if local.is_none() && provider == "opencode-go" {
            // Keep the reviewed Go root as the credential boundary. Each wire
            // protocol has its own path under that root, separate from Zen.
            profile.url = match profile.endpoint() {
                Endpoint::Cloud => format!("{base}/openai/v1/chat/completions"),
                Endpoint::Responses => format!("{base}/openai/v1/responses"),
                Endpoint::Anthropic => format!("{base}/anthropic/v1/messages"),
                Endpoint::Gemini => {
                    format!("{base}/google/v1beta/models/{model}:streamGenerateContent?alt=sse")
                }
                Endpoint::Local => return Err(ResponseError::Configuration),
            };
        }
        profile.builtin = Some(name);
        match provider {
            "openrouter" => {
                profile.headers.insert(
                    "http-referer",
                    HeaderValue::from_static("https://variant1.local"),
                );
                profile
                    .headers
                    .insert("x-title", HeaderValue::from_static("VARIANT-1"));
            }
            "opencode-go" | "opencode-zen" => {
                profile
                    .headers
                    .insert("user-agent", HeaderValue::from_static("VARIANT-1"));
            }
            _ => (),
        }
        Ok(profile)
    }

    pub fn with_chat_cache(mut self, chat_id: &str) -> Result<Self, ResponseError> {
        if self.grant.is_some() {
            return Err(ResponseError::Configuration);
        }
        if self.builtin == Some(google::PROVIDER) {
            if chat_id.is_empty()
                || chat_id != chat_id.trim()
                || chat_id.chars().any(char::is_control)
                || self.google_chat.is_some()
            {
                return Err(ResponseError::Configuration);
            }
            self.google_chat = Some(format!(
                "{:x}",
                Sha256::digest(
                    format!("variant1.prompt-cache.v1\0durable_chat\0{chat_id}").as_bytes()
                )
            ));
            return Ok(self);
        }
        let name = match self.builtin {
            Some(CODEX) => "session_id",
            Some(XAI) => "x-grok-conv-id",
            Some("opencode-go" | "opencode-zen" | WORKSPACE) => "x-opencode-session",
            _ => return Ok(self),
        };
        let chat_id = chat_id.trim();
        if chat_id.is_empty() {
            return Err(ResponseError::Configuration);
        }
        let hash = format!(
            "{:x}",
            Sha256::digest(format!("variant1.prompt-cache.v1\0durable_chat\0{chat_id}").as_bytes())
        );
        let mut value = HeaderValue::from_str(&format!("variant1-pc-v1-{}", &hash[..40]))
            .map_err(|_| ResponseError::Configuration)?;
        value.set_sensitive(true);
        self.headers.insert(name, value);
        Ok(self)
    }

    pub(super) fn policy(&self) -> &'static str {
        if self.builtin == Some(google::PROVIDER) {
            return "gemini";
        }
        if self.builtin == Some(WORKSPACE) {
            return "opencode-go";
        }
        self.builtin.unwrap_or(match self.endpoint() {
            Endpoint::Anthropic => "anthropic",
            Endpoint::Gemini => "gemini",
            _ => "",
        })
    }

    pub(super) fn effort_policy(&self) -> super::efforts::Efforts<'_> {
        if let Some(workspace) = &self.workspace_reasoning {
            return workspace.policy();
        }
        if let Some(contract) = &self.contract {
            return contract.policy();
        }
        super::efforts::lookup(self.policy(), self.model())
    }

    pub fn reasoning_supported(&self) -> bool {
        self.effort_policy().known
    }

    pub fn reasoning_toggle(&self) -> bool {
        self.effort_policy().toggle
    }

    pub fn default_reasoning_enabled(&self) -> Option<bool> {
        self.effort_policy().default_enabled
    }

    pub fn with_reasoning_enabled(mut self, enabled: bool) -> Result<Self, ResponseError> {
        if !self.reasoning_toggle() || self.effort.is_some() {
            return Err(ResponseError::Configuration);
        }
        self.enabled = Some(enabled);
        Ok(self)
    }
}

fn minimum_openai(model: &str) -> Option<&'static str> {
    let model = model.to_ascii_lowercase();
    if super::profiles::matches(
        &model,
        &[
            "gpt-5.6-luna*",
            "gpt-5.5",
            "gpt-5.5-20*",
            "gpt-5.4",
            "gpt-5.4-20*",
            "gpt-5.4-mini*",
        ],
    ) {
        Some("none")
    } else if super::profiles::matches(
        &model,
        &[
            "gpt-6-astra*",
            "gpt-5.3-codex-spark*",
            "o1",
            "o1-20*",
            "o3",
            "o3-20*",
            "o3-mini*",
            "o4-mini*",
        ],
    ) {
        Some("low")
    } else {
        None
    }
}

fn sampling(payload: &mut Value, profile: &ChatProfile, options: &ChatOptions) {
    let model = profile.model().to_ascii_lowercase();
    let provider = profile.policy();
    let no_sampling = match provider {
        "openai" => super::profiles::matches(&model, &["gpt-5*", "o1*", "o3*", "o4*"]),
        "kimi-coding" | "kimi-coding-cn" | "alibaba-coding-plan" | "alibaba-coding-plan-cn" => true,
        "opencode-zen" | "opencode-go" => {
            model.starts_with("gpt-") || model.starts_with("muse-spark-")
        }
        _ => false,
    };
    let fields = payload.as_object_mut().unwrap();
    if !matches!(provider, "openai" | "xai" | "nvidia") {
        fields.remove("top_p");
    }
    if no_sampling {
        fields.remove("temperature");
        fields.remove("top_p");
        if provider == "openai" {
            fields.remove("max_tokens");
            fields.insert(
                "max_completion_tokens".to_owned(),
                json!(options.max_tokens),
            );
        }
    } else {
        fields.insert("temperature".to_owned(), json!(options.temperature));
    }
    if provider == "nvidia" {
        fields.remove("stream_options");
        let limit = options.reasoning_budget.unwrap_or(1024).max(0);
        fields.insert(
            "chat_template_kwargs".into(),
            json!({"enable_thinking":limit!=0}),
        );
        fields.insert("reasoning_budget".into(), json!(limit));
    }
}

pub(super) fn project(payload: &mut Value, profile: &ChatProfile, options: &ChatOptions) {
    if profile.builtin == Some(CHATGPT) {
        // Only send effort choices advertised for this specific account.
        let selected = if options.reasoning_budget == Some(0) {
            profile.reasoning_efforts().first().copied()
        } else {
            profile.effort.as_deref()
        };
        if let Some(level) = selected {
            payload["reasoning"]["effort"] = json!(level);
        }
        return;
    }
    if profile.endpoint() != Endpoint::Gemini && profile.policy() != CODEX {
        sampling(payload, profile, options);
    }
    let provider = profile.policy();
    let minimum = options.reasoning_budget == Some(0);
    if let Some(contract) = &profile.contract {
        contract.project(payload, profile, minimum);
        return;
    }
    let rule = profile.effort_policy();
    let effort = if minimum {
        let level = rule.levels.first().copied();
        match provider {
            "openai" | CODEX => minimum_openai(profile.model()).or(level),
            "openrouter" => profile
                .model()
                .strip_prefix("openai/")
                .and_then(minimum_openai)
                .or(Some("low")),
            _ => level,
        }
    } else {
        profile.effort.as_deref().or(rule.default)
    };
    if provider == CODEX {
        if let Some(level) = effort {
            payload["reasoning"]["effort"] = json!(level);
            if !matches!(level, "none" | "off") && (!minimum || options.ipython) {
                payload["reasoning"]["summary"] = json!("auto");
                payload["include"] = json!(["reasoning.encrypted_content"]);
            }
        }
        return;
    }
    if provider == "openrouter" {
        if effort == Some("off") {
            payload["reasoning"]["enabled"] = json!(false);
        } else if let Some(level) = effort {
            payload["reasoning"]["effort"] = json!(level);
        }
        if !minimum {
            if let Some(enabled) = profile.enabled {
                payload["reasoning"]["enabled"] = json!(enabled);
            }
        }
        return;
    }
    let enabled = if rule.toggle {
        if minimum {
            Some(false)
        } else {
            profile.enabled
        }
    } else if rule.levels.contains(&"off") {
        effort.map(|value| !matches!(value, "off" | "none"))
    } else {
        None
    };
    if let Some(enabled) = enabled {
        payload["thinking"]["type"] = json!(if !enabled {
            "disabled"
        } else if profile.model().starts_with("claude-") {
            "adaptive"
        } else {
            "enabled"
        });
        if !enabled {
            return;
        }
    }
    if let Some(level) = effort {
        match profile.endpoint() {
            Endpoint::Gemini => {
                payload["generationConfig"]["thinkingConfig"]["thinkingLevel"] = json!(level)
            }
            Endpoint::Responses => payload["reasoning"]["effort"] = json!(level),
            Endpoint::Anthropic => payload["output_config"]["effort"] = json!(level),
            _ => payload["reasoning_effort"] = json!(level),
        }
    }
}
