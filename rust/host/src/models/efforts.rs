#[derive(Clone, Copy, Default)]
pub(super) struct Efforts<'a> {
    pub levels: &'a [&'static str],
    pub default: Option<&'static str>,
    pub toggle: bool,
    pub default_enabled: Option<bool>,
    pub known: bool,
}
const STANDARD: &[&str] = &["low", "medium", "high"];
const EXTENDED: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const MINIMAL: &[&str] = &["minimal", "low", "medium", "high"];
const LOW_HIGH_MAX: &[&str] = &["low", "high", "max"];
const OFF_EXTENDED: &[&str] = &["off", "low", "medium", "high", "xhigh", "max"];
const NONE_EXTENDED: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];

pub(super) fn lookup(provider: &str, model: &str) -> Efforts<'static> {
    let (levels, default, toggle, default_enabled): (&'static [&'static str], _, _, _) =
        match (provider, model) {
            (super::ollama::PROVIDER, _) => (&["low", "medium", "high", "max"], None, false, None),
            ("anthropic", "claude-opus-4-5" | "claude-opus-4-5-20251101") => {
                (STANDARD, None, false, None)
            }
            ("anthropic", "claude-sonnet-4-6" | "claude-opus-4-6") => {
                (&["off", "low", "medium", "high", "max"], None, false, None)
            }
            (
                "anthropic",
                "claude-opus-4-7" | "claude-opus-4-8" | "claude-opus-5" | "claude-sonnet-5",
            ) => (OFF_EXTENDED, None, false, None),
            ("anthropic", "claude-fable-5" | "claude-fable-5-1") => (EXTENDED, None, false, None),
            ("anthropic", "claude-fable-5-2" | "claude-sonnet-5-5") => {
                (EXTENDED, Some("high"), false, None)
            }
            ("anthropic", "claude-haiku-5-5") => (OFF_EXTENDED, Some("medium"), false, None),
            ("anthropic", "claude-opus-5-5") => (EXTENDED, Some("medium"), false, None),
            (super::builtin::CODEX, model) if model.starts_with("gpt-5.6") => {
                (EXTENDED, Some("max"), false, None)
            }
            (super::builtin::CODEX, _) => (
                &["low", "medium", "high", "xhigh"],
                Some("xhigh"),
                false,
                None,
            ),
            ("openai", "gpt-5.1") => (&["none", "low", "medium", "high"], None, false, None),
            ("openai", "gpt-5.2" | "gpt-5.4" | "gpt-5.4-mini" | "gpt-5.4-nano" | "gpt-5.5") => (
                &["none", "low", "medium", "high", "xhigh"],
                None,
                false,
                None,
            ),
            ("openai", "gpt-5.4-pro" | "gpt-5.5-pro") => {
                (&["medium", "high", "xhigh"], None, false, None)
            }
            (
                "openai",
                "gpt-5.6-luna" | "gpt-5.6-sol" | "gpt-5.6-terra" | "gpt-6-luna" | "gpt-6-sol",
            ) => (NONE_EXTENDED, None, false, None),
            (
                "openai",
                "gpt-6-astra" | "gpt-6.1-sol" | "gpt-6.2-astra" | "gpt-6.2-sol" | "gpt-6.3-astra",
            ) => (EXTENDED, None, false, None),
            ("openai", "o1" | "o3" | "o3-mini" | "o4-mini") => (STANDARD, None, false, None),
            ("xai", _) => (STANDARD, Some("low"), false, None),
            ("gemini", "gemini-3-flash-preview") => (MINIMAL, Some("high"), false, None),
            ("gemini", "gemini-3.1-flash-lite" | "gemini-3.5-flash-lite") => {
                (MINIMAL, Some("minimal"), false, None)
            }
            ("gemini", "gemini-3.5-flash") => (MINIMAL, None, false, None),
            ("gemini", "gemini-3-pro-preview") => (&["low", "high"], Some("high"), false, None),
            ("gemini", "gemini-3.6-flash") => (MINIMAL, Some("medium"), false, None),
            ("gemini", "gemini-3.1-pro-preview") => (STANDARD, Some("high"), false, None),
            ("gemini", "gemini-3.1-pro-preview-customtools" | "gemini-3.7-flash") => {
                (STANDARD, None, false, None)
            }
            ("gemini", "gemini-3.8-flash" | "gemini-4-argon" | "gemini-4-carbon") => {
                (STANDARD, Some("medium"), false, None)
            }
            ("gemini", "gemini-4-hydrogen" | "gemini-4-neon") => (
                &["low", "medium", "high", "xhigh"],
                Some("high"),
                false,
                None,
            ),
            ("gemini", "gemini-2.5-pro") => (&[], None, false, None),
            ("openrouter", _) => (
                &[
                    "off", "none", "minimal", "low", "medium", "high", "xhigh", "max",
                ],
                None,
                true,
                None,
            ),
            (
                "deepseek",
                "deepseek-flash"
                | "deepseek-v4-pro"
                | "deepseek-v4-flash"
                | "deepseek-v4-flash-vision-exp",
            ) => (&["off", "low", "high", "max"], Some("high"), false, None),
            ("upstage", _) => (STANDARD, Some("medium"), false, None),
            (
                "kimi-coding" | "kimi-coding-cn",
                "kimi-k3" | "kimi-k3.1-pro" | "kimi-k3.1-pro-highspeed",
            ) => (LOW_HIGH_MAX, Some("max"), false, None),
            ("kimi-coding" | "kimi-coding-cn", "kimi-k2.6") => (&[], None, true, Some(true)),
            ("kimi-coding" | "kimi-coding-cn", "kimi-k2.7-code" | "kimi-k2.7-code-highspeed") => {
                (&[], None, false, None)
            }
            ("opencode-zen", "kimi-k3.1-pro") => (LOW_HIGH_MAX, Some("max"), false, None),
            ("opencode-zen", "claude-haiku-5-5") => (OFF_EXTENDED, None, false, None),
            ("opencode-zen", "glm-5.2") => (&["high", "max"], None, false, None),
            (
                "opencode-zen",
                "glm-5.3" | "glm-5.3-flash" | "deepseek-v4-flash-free" | "glm-5.3-flash-free",
            ) => (LOW_HIGH_MAX, None, false, None),
            (
                "opencode-zen",
                "gpt-5.6-luna" | "gpt-6-luna" | "gpt-5.6-sol" | "gpt-5.6-terra" | "gpt-6-sol",
            ) => (NONE_EXTENDED, None, false, None),
            ("opencode-zen", "grok-4.7") => {
                (&["low", "medium", "high", "xhigh"], None, false, None)
            }
            (
                "opencode-zen",
                "gemini-4-argon"
                | "step-5-preview-free"
                | "claude-opus-4-5"
                | "gemini-3.1-pro"
                | "gemini-3.7-flash"
                | "gemini-3.8-flash"
                | "gemini-4-carbon",
            ) => (STANDARD, None, false, None),
            (
                "opencode-zen",
                "minimax-m3.1-flash-free"
                | "beam-free"
                | "cat-jam-free"
                | "gpt-6-astra"
                | "gpt-6.1-sol"
                | "gpt-6.2-astra"
                | "gpt-6.2-sol"
                | "gpt-6.3-astra"
                | "claude-opus-4-7"
                | "claude-opus-4-8"
                | "claude-opus-5"
                | "claude-sonnet-5"
                | "claude-sonnet-5-5"
                | "claude-opus-5-5"
                | "claude-fable-5"
                | "claude-fable-5-1"
                | "claude-fable-5-2",
            ) => (EXTENDED, None, false, None),
            ("opencode-zen", "muse-ember-1.1-free" | "crouton-alpha-free") => (
                &["minimal", "low", "medium", "high", "xhigh", "max"],
                None,
                false,
                None,
            ),
            ("opencode-zen", "subq-savant-1.4-free") => (LOW_HIGH_MAX, Some("high"), false, None),
            ("opencode-zen", "qwen3.8-flash" | "qwen3.8-max") => {
                (&["off", "low", "medium", "xhigh"], None, false, None)
            }
            (
                "opencode-zen",
                "longcat-2.5-free"
                | "longcat-2.5-preview-free"
                | "minimax-m3"
                | "glm-4.6"
                | "glm-4.7"
                | "glm-5"
                | "glm-5.1"
                | "kimi-k2.5"
                | "kimi-k2.5-free"
                | "kimi-k2.6",
            ) => (&[], None, true, None),
            (
                "opencode-zen",
                "minimax-m2.7" | "iceman-free" | "big-pickle" | "kimi-k2-thinking",
            ) => (&[], None, false, None),
            ("opencode-zen", "gpt-5.1") => (&["none", "low", "medium", "high"], None, false, None),
            (
                "opencode-zen",
                "gpt-5.2" | "gpt-5.4" | "gpt-5.4-mini" | "gpt-5.4-nano" | "gpt-5.5",
            ) => (
                &["none", "low", "medium", "high", "xhigh"],
                None,
                false,
                None,
            ),
            ("opencode-zen", "gpt-5.4-pro" | "gpt-5.5-pro") => {
                (&["medium", "high", "xhigh"], None, false, None)
            }
            ("opencode-zen", "deepseek-v4-pro") => (&["off", "high", "max"], None, false, None),
            (
                "opencode-zen",
                "deepseek-v4-flash"
                | "deepseek-v4-flash-vision-exp"
                | "deepseek-v4.1-flash"
                | "deepseek-v4.1-flash-free"
                | "kimi-k3",
            ) => (&["off", "low", "high", "max"], None, false, None),
            ("opencode-zen", "claude-opus-4-6" | "claude-sonnet-4-6") => {
                (&["low", "medium", "high", "max"], None, false, None)
            }
            (
                "opencode-zen",
                "gemini-3-flash"
                | "gemini-3.5-flash"
                | "gemini-3.5-flash-lite"
                | "gemini-3.6-flash",
            ) => (MINIMAL, None, false, None),
            ("opencode-zen", "gemini-4-hydrogen" | "gemini-4-neon") => (
                &["low", "medium", "high", "xhigh"],
                Some("high"),
                false,
                None,
            ),
            ("opencode-zen", "qwen4-max-free") => {
                (&["off", "low", "high", "xhigh"], None, false, None)
            }
            ("opencode-go", "kimi-k3.1-pro") => (LOW_HIGH_MAX, Some("max"), false, None),
            ("opencode-go", "claude-haiku-5-5") => (OFF_EXTENDED, None, false, None),
            ("opencode-go", "glm-5.2" | "deepseek-v4-pro") => (&["high", "max"], None, false, None),
            ("opencode-go", "glm-5.3" | "glm-5.3-flash" | "deepseek-v4.1-flash" | "glm-5.4") => {
                (LOW_HIGH_MAX, None, false, None)
            }
            ("opencode-go", "gpt-5.6-luna" | "gpt-6-luna") => (NONE_EXTENDED, None, false, None),
            ("opencode-go", "grok-4.7") => (&["low", "medium", "high", "xhigh"], None, false, None),
            (
                "opencode-go",
                "gemini-4-argon"
                | "step-5-preview-free"
                | "gemini-4-argon-contributor"
                | "step-5-preview",
            ) => (STANDARD, None, false, None),
            (
                "opencode-go",
                "minimax-m3.1-flash-free"
                | "beam-free"
                | "cat-jam-free"
                | "beam-contributor"
                | "space-bunny"
                | "minimax-m3.1-flash"
                | "step-5",
            ) => (EXTENDED, None, false, None),
            ("opencode-go", "muse-ember-1.1-free" | "crouton-alpha-free") => (
                &["minimal", "low", "medium", "high", "xhigh", "max"],
                None,
                false,
                None,
            ),
            ("opencode-go", "subq-savant-1.4-free") => (LOW_HIGH_MAX, Some("high"), false, None),
            ("opencode-go", "qwen3.8-flash" | "qwen3.8-max") => {
                (&["off", "low", "medium", "xhigh"], None, false, None)
            }
            (
                "opencode-go",
                "longcat-2.5-free"
                | "longcat-2.5-preview-free"
                | "minimax-m3"
                | "qwen3.7-plus"
                | "longcat-2.0"
                | "longcat-2.5",
            ) => (&[], None, true, None),
            (
                "opencode-go",
                "minimax-m2.7"
                | "iceman-contributor-free"
                | "hungerg-free"
                | "mimo-v2.5"
                | "mimo-v2.5-pro"
                | "mimo-v2.6-flash"
                | "mimo-v2.6-pro",
            ) => (&[], None, false, None),
            ("opencode-go", "kimi-k3") => (&["max"], None, false, None),
            ("opencode-go", "minimax-m4") => (EXTENDED, Some("max"), false, None),
            ("opencode-go", "hy3") => (&["none", "low", "high"], None, false, None),
            ("opencode-go", "hy4" | "hy4-preview" | "hy4-flash") => {
                (&["none", "high"], None, false, None)
            }
            ("opencode-go", "muse-spark-1.2-contributor" | "muse-spark-1.3-contributor") => (
                &["minimal", "low", "medium", "high", "xhigh"],
                None,
                false,
                None,
            ),
            ("opencode-go", "qwen4-max") => (&["off", "low", "high", "xhigh"], None, false, None),
            ("zai", "glm-4.5" | "glm-4.6" | "glm-4.7" | "glm-5" | "glm-5.1") => {
                (&[], None, true, Some(true))
            }
            ("zai", "glm-5.2") => (&["off", "high", "max"], Some("max"), false, None),
            ("zai", "glm-5.3" | "glm-5.3-flash" | "glm-5.4") => {
                (LOW_HIGH_MAX, Some("max"), false, None)
            }
            _ => return Efforts::default(),
        };
    Efforts {
        levels,
        default,
        toggle,
        default_enabled,
        known: true,
    }
}

pub(super) struct Workspace {
    levels: Vec<&'static str>,
    default: Option<&'static str>,
    toggle: bool,
    default_enabled: Option<bool>,
    known: bool,
}

impl Workspace {
    pub(super) fn from_row(row: &serde_json::Value) -> Option<Self> {
        let value = row.get("reasoning")?;
        let known = value["supported"] == true;
        let levels: Vec<_> = ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
            .into_iter()
            .filter(|&name| {
                known
                    && value["effort"]
                        .as_array()
                        .is_some_and(|list| list.iter().any(|v| v == name))
            })
            .collect();
        let toggle = known && value["toggle"] == true;
        let choice = &value["default"];
        let default = levels
            .iter()
            .copied()
            .find(|&name| choice["type"] == "effort" && choice["value"] == name);
        let default_enabled = if toggle && choice["type"] == "toggle" {
            choice["value"].as_bool()
        } else {
            None
        };
        Some(Self {
            levels,
            default,
            toggle,
            default_enabled,
            known,
        })
    }

    pub(super) fn policy(&self) -> Efforts<'_> {
        Efforts {
            levels: &self.levels,
            default: self.default,
            toggle: self.toggle,
            default_enabled: self.default_enabled,
            known: self.known,
        }
    }
}
