use super::{ChatOptions, Endpoint, ResponseError};
use serde_json::{json, Value};

pub(super) struct Efforts {
    pub levels: &'static [&'static str],
    pub default: Option<&'static str>,
}

pub(super) fn efforts(endpoint: Endpoint, model: &str) -> Efforts {
    const STANDARD: &[&str] = &["low", "medium", "high"];
    const TOGGLE: &[&str] = &["off", "low", "medium", "high", "xhigh", "max"];
    const EXTENDED: &[&str] = &["low", "medium", "high", "xhigh", "max"];
    const MINIMAL: &[&str] = &["minimal", "low", "medium", "high"];
    let (levels, default): (&'static [&'static str], _) = match (endpoint, model) {
        (Endpoint::Anthropic, "claude-opus-4-5" | "claude-opus-4-5-20251101") => (STANDARD, None),
        (Endpoint::Anthropic, "claude-sonnet-4-6" | "claude-opus-4-6") => {
            (&["off", "low", "medium", "high", "max"], None)
        }
        (
            Endpoint::Anthropic,
            "claude-opus-4-7" | "claude-opus-4-8" | "claude-opus-5" | "claude-sonnet-5",
        ) => (TOGGLE, None),
        (Endpoint::Anthropic, "claude-fable-5" | "claude-fable-5-1") => (EXTENDED, None),
        (Endpoint::Anthropic, "claude-fable-5-2" | "claude-sonnet-5-5") => (EXTENDED, Some("high")),
        (Endpoint::Anthropic, "claude-opus-5-5") => (EXTENDED, Some("medium")),
        (Endpoint::Anthropic, "claude-haiku-5-5") => (TOGGLE, Some("medium")),
        (Endpoint::Gemini, "gemini-3-flash-preview") => (MINIMAL, Some("high")),
        (Endpoint::Gemini, "gemini-3.1-flash-lite" | "gemini-3.5-flash-lite") => {
            (MINIMAL, Some("minimal"))
        }
        (Endpoint::Gemini, "gemini-3.5-flash") => (MINIMAL, None),
        (Endpoint::Gemini, "gemini-3.6-flash") => (MINIMAL, Some("medium")),
        (Endpoint::Gemini, "gemini-3-pro-preview") => (&["low", "high"], Some("high")),
        (Endpoint::Gemini, "gemini-3.1-pro-preview") => (STANDARD, Some("high")),
        (Endpoint::Gemini, "gemini-3.1-pro-preview-customtools" | "gemini-3.7-flash") => {
            (STANDARD, None)
        }
        (Endpoint::Gemini, "gemini-3.8-flash" | "gemini-4-argon" | "gemini-4-carbon") => {
            (STANDARD, Some("medium"))
        }
        (Endpoint::Gemini, "gemini-4-hydrogen" | "gemini-4-neon") => {
            (&["low", "medium", "high", "xhigh"], Some("high"))
        }
        _ => (&[], None),
    };
    Efforts { levels, default }
}

fn matches(model: &str, patterns: &[&str]) -> bool {
    patterns
        .iter()
        .any(|pattern| glob::Pattern::new(pattern).is_ok_and(|rule| rule.matches(model)))
}

fn anthropic_policy(payload: &mut Value, model: &str, options: &ChatOptions, effort: Option<&str>) {
    let model = model.to_ascii_lowercase();
    if !matches(
        &model,
        &[
            "claude-opus-4-7*",
            "claude-opus-4-8*",
            "claude-*-5*",
            "claude-mythos*",
        ],
    ) {
        payload["temperature"] = json!(options.temperature);
    }
    let rule = efforts(Endpoint::Anthropic, &model);
    let minimum = options.reasoning_budget == Some(0);
    let selected = if minimum {
        rule.levels.first().copied()
    } else {
        effort.or(rule.default)
    };
    if let Some(level) = selected {
        if rule.levels.contains(&"off") {
            payload["thinking"] = json!({"type":if level=="off"{"disabled"}else{"adaptive"}});
        }
        if level != "off" {
            payload["output_config"]["effort"] = json!(level);
        }
    }
    if minimum {
        if matches(&model, &["claude-mythos*", "claude-fable-5*"]) {
            payload["thinking"] = json!({"type":"adaptive"});
            payload["output_config"]["effort"] = json!("low");
        } else if matches(&model, &["claude-opus-5*", "claude-sonnet-5*"]) {
            payload["thinking"] = json!({"type":"disabled"});
            payload["output_config"]["effort"] = json!("low");
        } else if matches(&model, &["claude-*-4*", "claude-3-7*"]) {
            payload["thinking"] = json!({"type":"disabled"});
        }
    }
}

fn gemini_policy(config: &mut Value, model: &str, options: &ChatOptions, effort: Option<&str>) {
    let rule = efforts(Endpoint::Gemini, model);
    let selected = if options.reasoning_budget == Some(0) {
        let model = model.to_ascii_lowercase();
        if matches(&model, &["gemini-2.5-flash*", "gemini-2.5-pro*"]) {
            config["thinkingConfig"] =
                json!({"thinkingBudget":if model.starts_with("gemini-2.5-pro"){128}else{0}});
            return;
        }
        if matches(&model, &["gemini-3-flash*", "gemini-3.[156]-flash*"]) {
            Some("minimal")
        } else if matches(
            &model,
            &["gemini-3-pro*", "gemini-3.1-pro*", "gemini-3.[78]-flash*"],
        ) {
            Some("low")
        } else {
            rule.levels.first().copied()
        }
    } else {
        effort.or(rule.default)
    };
    if let Some(level) = selected {
        config["thinkingConfig"] = json!({"thinkingLevel":level});
    }
}

fn gemini_schema(schema: &mut Value) {
    if let Some(name) = schema["type"].as_str() {
        schema["type"] = json!(name.to_ascii_uppercase());
    }
    if let Some(fields) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for child in fields.values_mut() {
            gemini_schema(child);
        }
    }
    if let Some(items) = schema.get_mut("items") {
        gemini_schema(items);
    }
}

fn tool(endpoint: Endpoint) -> Result<Value, ResponseError> {
    let mut tool: Value = serde_json::from_str(include_str!("ipython.json"))
        .map_err(|_| ResponseError::Configuration)?;
    match endpoint {
        Endpoint::Cloud | Endpoint::Local => Ok(json!([tool])),
        Endpoint::Anthropic => {
            let function = &tool["function"];
            Ok(
                json!([{"name":function["name"],"description":function["description"],"input_schema":function["parameters"]}]),
            )
        }
        Endpoint::Gemini => {
            let mut function = tool["function"].take();
            let schema = &mut function["parameters"];
            schema
                .as_object_mut()
                .ok_or(ResponseError::Configuration)?
                .remove("additionalProperties");
            gemini_schema(schema);
            Ok(json!([{"functionDeclarations":[function]}]))
        }
    }
}

pub(super) fn prepare(
    endpoint: Endpoint,
    model: &str,
    options: &ChatOptions,
    messages: &[Value],
    llama_budget: Option<i64>,
    effort: Option<&str>,
) -> Result<Value, ResponseError> {
    let (system, history) = super::messages::render(messages, endpoint)?;
    let mut payload = match endpoint {
        Endpoint::Anthropic => {
            let mut payload = json!({"model":model,"messages":history,"stream":true,"max_tokens":options.max_tokens});
            if !system.is_empty() {
                payload["system"] = json!(system);
            }
            if options.json_mode {
                payload["output_config"] = json!({"format":{"type":"json_schema","schema":{"type":"object","additionalProperties":true}}});
            }
            anthropic_policy(&mut payload, model, options, effort);
            payload
        }
        Endpoint::Gemini => {
            let mut config = json!({"temperature":options.temperature,"topP":options.top_p,"maxOutputTokens":options.max_tokens});
            if options.json_mode && !options.ipython {
                config["responseMimeType"] = json!("application/json");
            }
            gemini_policy(&mut config, model, options, effort);
            let mut payload = json!({"contents":history,"generationConfig":config});
            if !system.is_empty() {
                payload["systemInstruction"] = json!({"parts":[{"text":system}]});
            }
            payload
        }
        Endpoint::Cloud | Endpoint::Local => {
            let mut payload = json!({
                "messages":history,"stream":true,"stream_options":{"include_usage":true},
                "max_tokens":options.max_tokens,"temperature":options.temperature,"top_p":options.top_p,
            });
            if !model.is_empty() {
                payload["model"] = json!(model);
            }
            if options.ipython {
                payload["tool_choice"] = json!("auto");
            } else if options.json_mode {
                payload["response_format"] = json!({"type":"json_object"});
            }
            if let Some(default) = llama_budget {
                let budget = options.reasoning_budget.unwrap_or(default);
                payload["reasoning_budget"] = json!(budget);
                if budget == 0 {
                    payload["chat_template_kwargs"] = json!({"enable_thinking":false});
                }
            }
            payload
        }
    };
    if options.ipython {
        payload["tools"] = tool(endpoint)?;
    }
    Ok(payload)
}
