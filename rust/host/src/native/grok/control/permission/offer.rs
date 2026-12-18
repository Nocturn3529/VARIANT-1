use super::super::super::sessions::id;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use zeroize::Zeroizing;

pub(super) struct Offer {
    pub rpc: Value,
    pub tool: Zeroizing<String>,
    pub options: Vec<Value>,
}

fn visible(value: &str) -> bool {
    !value.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{00ad}' | '\u{034f}' | '\u{061c}' |
        '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}' | '\u{180e}' | '\u{200b}'..='\u{200f}' |
        '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    })
}

fn label(value: &Value) -> Result<&str> {
    let s = value.as_str().context("missing label")?;
    ensure!(
        !s.is_empty() && s.len() <= 128 && s.trim() == s && visible(s),
        "invalid label"
    );
    Ok(s)
}

impl Offer {
    pub fn parse(row: &Value, session: &str) -> Result<Self> {
        let rpc = &row["id"];
        let params = &row["params"];
        ensure!(
            row["method"] == "session/request_permission"
                && (rpc.as_i64().is_some() || rpc.as_str().is_some_and(id))
                && row.get("result").is_none()
                && row.get("error").is_none()
                && params["sessionId"] == session
                && params["_meta"].get("isReplay").is_none_or(|v| v == false),
            "unexpected permission request"
        );
        let call = &params["toolCall"];
        label(&call["title"])?;
        let tool = Zeroizing::new(serde_json::to_string(call)?);
        ensure!(
            tool.len() <= 4096 && visible(&tool),
            "unreviewable tool call"
        );
        let choices = params["options"]
            .as_array()
            .filter(|v| v.len() <= 16)
            .context("invalid options")?;
        let mut ids = HashSet::new();
        let mut kinds = HashSet::new();
        let mut options = Vec::new();
        for option in choices {
            let key = option["optionId"].as_str().context("missing option ID")?;
            ensure!(
                id(key) && !key.starts_with('-') && ids.insert(key),
                "invalid option ID"
            );
            let kind = match option["kind"].as_str() {
                Some(k @ ("allow_once" | "reject_once")) => k,
                Some("allow_always" | "reject_always") => continue,
                _ => anyhow::bail!("unknown option"),
            };
            ensure!(kinds.insert(kind), "duplicate choice");
            options.push(json!({"optionId":key,"kind":kind,"name":label(&option["name"])?}));
        }
        ensure!(!options.is_empty(), "no temporary choices");
        Ok(Self {
            rpc: rpc.clone(),
            tool,
            options,
        })
    }
}
