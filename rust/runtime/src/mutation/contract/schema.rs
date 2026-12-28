use super::{canonical, error, get};
use anyhow::Result;
use serde_json::{json, Value};
use std::{
    cmp::Ordering,
    collections::{BTreeSet, HashSet},
};

pub fn valid_name(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && !matches!(
            name,
            "False"
                | "True"
                | "None"
                | "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "try"
                | "while"
                | "with"
                | "yield"
        )
}

pub fn public_schema(schema: &Value) -> Result<(Value, Value)> {
    let invalid = |message: &str| error("invalid_schema", message);
    if schema["type"] != "object" {
        return Err(invalid("mutation schema must be a JSON object schema"));
    }
    let properties = schema["properties"]
        .as_object()
        .ok_or_else(|| invalid("mutation schema properties must be an object"))?;
    if properties.len() > 32 {
        return Err(error(
            "schema_quota",
            "mutation schema exceeds 32 properties",
        ));
    }
    let mut required = BTreeSet::new();
    if !schema["required"].is_null() {
        for name in schema["required"]
            .as_array()
            .ok_or_else(|| invalid("required must be an array"))?
        {
            let name = name
                .as_str()
                .filter(|s| properties.contains_key(*s))
                .ok_or_else(|| invalid("schema required names must exist"))?;
            required.insert(name);
        }
    }
    let mut params = json!({});
    for (name, spec) in properties {
        if !valid_name(name) || name == "_deadline_ms" {
            return Err(error(
                "invalid_schema",
                format!("invalid mutation parameter name {name:?}"),
            ));
        }
        if !matches!(
            get(spec, "type"),
            "any" | "string" | "integer" | "number" | "boolean" | "array" | "object"
        ) {
            return Err(error(
                "invalid_schema",
                format!("unsupported type for {name:?}"),
            ));
        }
        params[name] = spec.clone();
        params[name]["required"] = json!(required.contains(name.as_str()));
    }
    let mut raw = schema.clone();
    raw["additionalProperties"] = json!(false);
    raw["required"] = json!(required);
    if canonical(raw.clone())?.len() > 16 * 1024 {
        return Err(error("schema_quota", "mutation schema exceeds 16384 bytes"));
    }
    Ok((raw, params))
}

pub fn atomic_schema_from_params(params: &Value) -> Value {
    fn normalize(spec: &mut Value) {
        if !spec.is_object() {
            *spec = json!({})
        }
        let kind = match get(spec, "type") {
            "" | "str" => "string",
            "int" => "integer",
            "float" => "number",
            "bool" => "boolean",
            "dict" => "object",
            "list" => "array",
            other => other,
        };
        spec["type"] = json!(kind);
        spec.as_object_mut().unwrap().remove("required");
        if spec["items"].is_object() {
            normalize(&mut spec["items"])
        }
        if let Some(fields) = spec.get_mut("properties").and_then(Value::as_object_mut) {
            fields.values_mut().for_each(normalize);
        }
    }
    let mut schema = json!({"type":"object","additionalProperties":false,"properties":{}});
    let mut required = BTreeSet::new();
    if let Some(fields) = params.as_object() {
        for (name, spec) in fields {
            if spec["required"] == true {
                required.insert(name);
            }
            let mut field = spec.clone();
            normalize(&mut field);
            schema["properties"][name] = field;
        }
    }
    schema["required"] = json!(required);
    schema
}

pub fn parameter_order(params: &Value, declared: &[String]) -> Vec<String> {
    let Some(fields) = params.as_object() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut order: Vec<_> = declared
        .iter()
        .filter(|s| fields.contains_key(*s) && seen.insert(*s))
        .cloned()
        .collect();
    let mut rest = fields
        .keys()
        .filter(|s| !seen.contains(*s))
        .cloned()
        .collect::<Vec<_>>();
    rest.sort();
    order.extend(rest);
    order
}

fn signature_order(signature: &str) -> Option<Vec<String>> {
    let left = signature.find('(')? + 1;
    let right = signature.rfind(')')?;
    let arguments = signature.get(left..right)?;
    let mut order = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    let mut quote = None;
    let mut escape = false;
    for (i, c) in arguments
        .char_indices()
        .chain(std::iter::once((arguments.len(), ',')))
    {
        if let Some(q) = quote {
            if escape {
                escape = false
            } else if c == '\\' {
                escape = true
            } else if c == q {
                quote = None
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.checked_sub(1)?,
            ',' if depth == 0 => {
                let raw = arguments[start..i].trim();
                start = i + 1;
                if raw.is_empty() || raw == "/" || raw.starts_with('*') {
                    continue;
                }
                let name = raw.split([':', '=']).next()?.trim();
                if !valid_name(name) {
                    return None;
                }
                order.push(name.to_owned());
            }
            _ => {}
        }
    }
    (quote.is_none() && depth == 0).then_some(order)
}

pub fn declared_parameter_order(params: &Value, signature: &str) -> Vec<String> {
    let Some(fields) = params.as_object() else {
        return Vec::new();
    };
    if let Some(order) = signature_order(signature) {
        if order.len() == fields.len() && parameter_order(params, &order) == order {
            return order;
        }
    }
    let mut names = fields.keys().cloned().collect::<Vec<_>>();
    names.sort_by_key(|name| params[name]["required"] != true);
    names
}

pub fn slot_parameter_order(slot: &Value, alias: &str, kind: &str) -> Vec<String> {
    let binding = if kind == "method" {
        slot["methods"].as_array().and_then(|rows| {
            rows.iter()
                .find(|row| row["alias"] == alias || row["name"] == alias)
        })
    } else {
        Some(
            slot["bindings"]
                .as_array()
                .and_then(|rows| rows.first())
                .unwrap_or(slot),
        )
    };
    binding
        .map(|row| declared_parameter_order(&row["params"], get(row, "signature")))
        .unwrap_or_default()
}

fn integer(value: &Value) -> Option<&str> {
    value
        .as_number()
        .map(|n| n.as_str())
        .filter(|s| !s.contains(['.', 'e', 'E']))
}

fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    if let (Some(a), Some(b)) = (integer(a), integer(b)) {
        let negative = a.starts_with('-');
        if negative != b.starts_with('-') {
            return Some(if negative {
                Ordering::Less
            } else {
                Ordering::Greater
            });
        }
        let order = a.len().cmp(&b.len()).then_with(|| a.cmp(b));
        return Some(if negative { order.reverse() } else { order });
    }
    a.as_f64()?.partial_cmp(&b.as_f64()?)
}

pub(super) fn equivalent(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(_), Value::Number(_)) => compare(a, b) == Some(Ordering::Equal),
        (Value::Array(xs), Value::Array(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| equivalent(x, y))
        }
        (Value::Object(xs), Value::Object(ys)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .all(|(k, v)| ys.get(k).is_some_and(|y| equivalent(v, y)))
        }
        _ => a == b,
    }
}

pub fn normalize_arguments(schema: &Value, args: &Value) -> Result<Value> {
    if !args.is_object() {
        return Err(error("invalid_arguments", "arguments must be an object"));
    }
    validate(schema, args, "arguments")?;
    Ok(args.clone())
}

fn validate(spec: &Value, value: &Value, path: &str) -> Result<()> {
    let fail = |reason: &str| error("invalid_arguments", format!("{path} {reason}"));
    let size = |n: usize, minimum: &str, maximum: &str| -> Result<()> {
        for key in [minimum, maximum] {
            if let Some(raw) = spec.get(key) {
                let bound = raw
                    .as_u64()
                    .or_else(|| raw.as_str().and_then(|s| s.parse().ok()))
                    .ok_or_else(|| fail("invalid size constraint"))?;
                if (key == minimum && (n as u64) < bound) || (key == maximum && (n as u64) > bound)
                {
                    return Err(fail(&format!("violates {key}={bound}")));
                }
            }
        }
        Ok(())
    };
    let kind = get(spec, "type").trim().to_lowercase();
    match kind.as_str() {
        "any" => {}
        "" | "string" => {
            let text = value.as_str().ok_or_else(|| fail("must be a string"))?;
            size(text.chars().count(), "minLength", "maxLength")?;
            let pattern = get(spec, "pattern");
            if !pattern.is_empty() {
                let re =
                    fancy_regex::Regex::new(pattern).map_err(|_| fail("invalid schema pattern"))?;
                if !re
                    .is_match(text)
                    .map_err(|_| fail("schema pattern limit exceeded"))?
                {
                    return Err(fail("does not match the required pattern"));
                }
            }
        }
        "integer" | "int" | "number" | "double" | "float" => {
            let valid = if matches!(kind.as_str(), "integer" | "int") {
                integer(value).is_some()
            } else {
                value.as_f64().is_some_and(f64::is_finite)
            };
            if !valid {
                return Err(fail(&format!("must be a finite {kind}")));
            }
            for field in ["minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum"] {
                if let Some(bound) = spec.get(field) {
                    let order =
                        compare(value, bound).ok_or_else(|| fail("invalid numeric bound"))?;
                    let violated = match field {
                        "minimum" => order.is_lt(),
                        "maximum" => order.is_gt(),
                        "exclusiveMinimum" => !order.is_gt(),
                        _ => !order.is_lt(),
                    };
                    if violated {
                        return Err(fail(&format!("violates {field}={bound}")));
                    }
                }
            }
        }
        "boolean" | "bool" => {
            if !value.is_boolean() {
                return Err(fail("must be a boolean"));
            }
        }
        "array" | "list" => {
            let items = value.as_array().ok_or_else(|| fail("must be an array"))?;
            size(items.len(), "minItems", "maxItems")?;
            if spec["items"].is_object() {
                for (index, item) in items.iter().enumerate() {
                    validate(&spec["items"], item, &format!("{path}[{index}]"))?
                }
            }
        }
        "object" | "dict" => {
            let fields = value.as_object().ok_or_else(|| fail("must be an object"))?;
            size(fields.len(), "minProperties", "maxProperties")?;
            let properties = &spec["properties"];
            if let Some(required) = spec["required"].as_array() {
                for field in required {
                    if !field.as_str().is_some_and(|key| fields.contains_key(key)) {
                        return Err(fail(&format!("missing required property {field}")));
                    }
                }
            }
            if spec["additionalProperties"] == false {
                for field in fields.keys() {
                    if properties.get(field).is_none() {
                        return Err(fail(&format!("unknown property {field}")));
                    }
                }
            }
            if let Some(properties) = properties.as_object() {
                for (field, child) in properties {
                    if let Some(item) = fields.get(field) {
                        // A supplied null is a value. Apply the child's type and
                        // enum, just as for array items. Only omission skips them.
                        validate(child, item, &format!("{path}.{field}"))?;
                    } else if child["required"] == true {
                        return Err(fail(&format!("missing required property {field}")));
                    }
                }
            }
        }
        _ => return Err(fail("unsupported schema type")),
    }
    if let Some(choices) = spec["enum"].as_array() {
        if !choices.is_empty() && !choices.iter().any(|entry| equivalent(entry, value)) {
            return Err(fail("not an allowed value"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omitted_and_explicit_null_follow_the_declared_type() -> Result<()> {
        let (schema, _) = public_schema(&json!({
            "type": "object",
            "properties": {
                "flag": {"type": "boolean", "default": false},
                "value": {"type": "any", "enum": [null, "sample"]},
                "nested": {"type": "object", "required": ["field"],
                           "properties": {"field": {"type": "any"}}}
            }
        }))?;
        for valid in [json!({}), json!({"value": null, "nested": {"field": null}})] {
            assert_eq!(normalize_arguments(&schema, &valid)?, valid);
        }
        for invalid in [
            json!({"flag": null}),
            json!({"nested": {}}),
            json!({"value": 0}),
        ] {
            assert!(normalize_arguments(&schema, &invalid).is_err());
        }
        Ok(())
    }

    #[test]
    fn enums_and_example_results_keep_booleans_distinct_from_numbers() {
        for (flag, number) in [(false, 0), (true, 1)] {
            let flags = json!({"rows": [{"value": flag}]});
            let numbers = json!({"rows": [{"value": number}]});
            let floats = json!({"rows": [{"value": f64::from(number)}]});
            let spec = json!({"type": "any", "enum": [numbers]});
            assert!(!equivalent(&flags, &numbers));
            assert!(!equivalent(&numbers, &flags));
            assert!(validate(&spec, &flags, "value").is_err());
            assert!(validate(&spec, &floats, "value").is_ok());
        }
    }
}
