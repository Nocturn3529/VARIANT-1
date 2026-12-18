use super::{contract, text};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::fmt::Write;

fn literal(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(num) => num.to_string(),
        Value::String(s) => {
            let quote = if s.contains('\'') && !s.contains('"') {
                '"'
            } else {
                '\''
            };
            let mut result = String::from(quote);
            for c in s.chars() {
                match c {
                    '\n' => result.push_str("\\n"),
                    '\r' => result.push_str("\\r"),
                    '\t' => result.push_str("\\t"),
                    c if c == quote || c == '\\' => {
                        result.push('\\');
                        result.push(c);
                    }
                    c if c.is_control() => {
                        let _ = write!(result, "\\x{:02x}", c as u32);
                    }
                    c => result.push(c),
                }
            }
            result.push(quote);
            result
        }
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(literal).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(fields) => format!(
            "{{{}}}",
            fields
                .iter()
                .map(|(key, item)| format!("{}: {}", literal(&json!(key)), literal(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

pub fn signature(alias: &str, params: &Value, order: &Value) -> String {
    let declared = order
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut names = contract::parameter_order(params, &declared);
    names.sort_by_key(|name| params[name]["required"] != true);
    let args = names
        .into_iter()
        .map(|name| {
            if params[&name]["required"] == true {
                name
            } else {
                format!("{name}={}", literal(&params[&name]["default"]))
            }
        })
        .collect::<Vec<_>>();
    format!("{}({})", alias, args.join(", "))
}

pub(super) fn invocation(slot: &Value, draft: &Value) -> Value {
    let root = if slot["methods"].as_array().is_some_and(|m| !m.is_empty()) {
        text(slot, "alias")
    } else {
        "tools"
    };
    let alias = text(draft, "alias");
    let call = signature(alias, &draft["params"], &draft["parameter_order"]);
    json!({
        "qualified_name":format!("{root}.{alias}"),"call":format!("{root}.{call}"),
        "category_id":draft["category_id"],"available":"next_cell"
    })
}

pub(super) fn examples(receipt: &Value) -> Result<Value> {
    let rows = receipt["results"]
        .as_array()
        .context("missing host mutation test results")?;
    let mut outcomes = Vec::new();
    let mut failures = Vec::new();
    for row in rows {
        let index = row["index"].as_u64().context("malformed test case index")?;
        let passed = row["ok"].as_bool().context("malformed test case report")?;
        outcomes.push(json!({"index":index,"ok":passed}));
        if !passed {
            let reason = &row["error"];
            let (code, message) = if reason.is_object() {
                (
                    reason["code"].as_str().unwrap_or("candidate_error"),
                    text(reason, "message"),
                )
            } else {
                (
                    "expected_mismatch",
                    "candidate return value did not equal expected",
                )
            };
            let message = message.chars().take(300).collect::<String>();
            failures.push(
                format!("case {index}: {code}: {message}")
                    .trim_end_matches([':', ' '])
                    .to_owned(),
            );
        }
    }
    Ok(
        json!({"cases":rows.len(),"passed":rows.len()-failures.len(),"failures":failures,"results":outcomes}),
    )
}
