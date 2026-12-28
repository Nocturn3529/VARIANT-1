use super::{ChatOptions, ChatProfile, Endpoint, ResponseError};
use serde_json::{json, Value};

pub(super) fn matches(model: &str, patterns: &[&str]) -> bool {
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
    let rule = super::efforts::lookup("anthropic", &model);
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
    let rule = super::efforts::lookup("gemini", model);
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
        Endpoint::Responses => {
            let mut function = tool["function"].take();
            function["type"] = json!("function");
            function["strict"] = json!(false);
            Ok(Value::Array(vec![function]))
        }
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
    profile: &ChatProfile,
    options: &ChatOptions,
    messages: &[Value],
) -> Result<Value, ResponseError> {
    let endpoint = profile.endpoint();
    let model = profile.model();
    let effort = profile.effort.as_deref();
    let llama_budget = profile.llama_budget;
    let (system, history) = super::messages::render(messages, endpoint)?;
    let mut payload = match endpoint {
        Endpoint::Responses => {
            if history.is_empty() {
                return Err(ResponseError::InvalidMessages);
            }
            let has_images = history
                .iter()
                .any(|row| row["content"][0]["type"] == "input_image");
            let codex = profile.builtin == Some(super::builtin::CODEX);
            let plan = profile.builtin == Some(crate::credentials::subscription::CHATGPT);
            let mut payload = json!({"model":model,"stream":true});
            if codex {
                let cache = profile
                    .headers
                    .get("session_id")
                    .and_then(|key| key.to_str().ok())
                    .ok_or(ResponseError::Configuration)?;
                payload["prompt_cache_key"] = json!(cache);
            } else {
                payload["max_output_tokens"] = json!(options.max_tokens);
            }
            if profile.builtin == Some(super::builtin::XAI) {
                if !profile.is_xai_subscription()
                    || !profile.headers.contains_key("x-grok-conv-id")
                    || profile.grant.as_ref().is_some_and(|grant| {
                        grant
                            .principal
                            .as_deref()
                            .is_none_or(|id| id.trim().is_empty())
                    })
                {
                    return Err(ResponseError::Configuration);
                }
                payload["top_p"] = json!(options.top_p);
            }
            payload["input"] = Value::Array(history);
            if codex || plan || has_images {
                payload["store"] = json!(false);
            }
            if !system.is_empty() {
                payload["instructions"] = json!(system);
            }
            if options.ipython {
                payload["tool_choice"] = json!("auto");
                if codex {
                    payload["parallel_tool_calls"] = json!(true);
                }
            } else if options.json_mode {
                payload["text"] = json!({"format":{"type":"json_object"}});
            }
            payload
        }
        Endpoint::Anthropic => {
            let mut payload = json!({"model":model,"stream":true,"max_tokens":options.max_tokens});
            payload["messages"] = Value::Array(history);
            if !system.is_empty() {
                payload["system"] = json!(system);
            }
            if options.json_mode {
                if profile.policy() != "anthropic" {
                    return Err(ResponseError::Configuration);
                }
                payload["output_config"] = json!({"format":{"type":"json_schema","schema":{"type":"object","additionalProperties":true}}});
            }
            if profile.policy() == "anthropic" {
                anthropic_policy(&mut payload, model, options, effort);
            }
            payload
        }
        Endpoint::Gemini => {
            let mut config = json!({"temperature":options.temperature,"topP":options.top_p,"maxOutputTokens":options.max_tokens});
            if options.json_mode && !options.ipython {
                config["responseMimeType"] = json!("application/json");
            }
            if profile.policy() == "gemini" {
                gemini_policy(&mut config, model, options, effort);
            }
            let mut payload = json!({"generationConfig":config});
            payload["contents"] = Value::Array(history);
            if !system.is_empty() {
                payload["systemInstruction"] = json!({"parts":[{"text":system}]});
            }
            payload
        }
        Endpoint::Cloud | Endpoint::Local => {
            let mut payload = json!({
                "stream":true,"stream_options":{"include_usage":true},
                "max_tokens":options.max_tokens,"temperature":options.temperature,"top_p":options.top_p,
            });
            payload["messages"] = Value::Array(history);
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
    if !matches!(profile.policy(), "" | "anthropic" | "gemini") {
        super::builtin::project(&mut payload, profile, options);
    }
    if options.ipython {
        payload["tools"] = tool(endpoint)?;
        // Only the built-in Anthropic route opts into caching. End the
        // prefix at the static tool schema, before system and chat content.
        if endpoint == Endpoint::Anthropic && profile.builtin == Some("anthropic") {
            payload["tools"][0]["cache_control"] = json!({"type":"ephemeral"});
        }
    }
    Ok(payload)
}
