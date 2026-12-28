//! Validate the supported, local subset of MCP input schemas before reserving
//! a receipt. Never fetch references or silently ignore unsupported assertions.
use anyhow::{bail, ensure, Context, Result};
use serde_json::{Number, Value};
use std::cmp::Ordering;
use std::collections::BTreeSet;

const INVALID: &str = "invalid or unsupported MCP schema";
const MISMATCH: &str = "arguments do not match the MCP schema";

fn integer(number: &Number) -> bool {
    !number.as_str().contains(['.', 'E', 'e'])
}

fn numeric_order(number: &Number, bound: &Number) -> Option<Ordering> {
    if integer(number) && integer(bound) {
        // JSON integers have no leading zeros. Compare their exact digits so
        // adjacent values above 2^53 do not round to the same float.
        fn sign_and_digits(number: &Number) -> (bool, &str) {
            let raw = number.as_str();
            (
                raw.starts_with('-') && raw != "-0",
                raw.trim_start_matches('-'),
            )
        }
        let (negative, n) = sign_and_digits(number);
        let (negative_bound, b) = sign_and_digits(bound);
        if negative != negative_bound {
            return Some(negative_bound.cmp(&negative));
        }
        let order = n.len().cmp(&b.len()).then_with(|| n.cmp(b));
        return Some(if negative { order.reverse() } else { order });
    }
    let finite = |n: &Number| {
        n.as_f64()
            .filter(|v| v.is_finite() && (!integer(n) || v.abs() < 9007199254740992.0))
    };
    finite(number)?.partial_cmp(&finite(bound)?)
}

fn matches(kind: &str, value: Option<&Value>) -> Result<bool> {
    let check = match kind {
        "string" => Value::is_string,
        "number" => Value::is_number,
        "integer" => |v: &Value| v.as_number().is_some_and(integer),
        "boolean" => Value::is_boolean,
        "null" => Value::is_null,
        "array" => Value::is_array,
        "object" => Value::is_object,
        _ => bail!(INVALID),
    };
    Ok(value.is_none_or(check))
}

fn validate(schema: &Value, value: Option<&Value>, depth: usize, budget: &mut usize) -> Result<()> {
    ensure!(depth <= 32 && *budget > 0, INVALID);
    *budget -= 1;
    if let Some(allowed) = schema.as_bool() {
        ensure!(allowed || value.is_none(), MISMATCH);
        return Ok(());
    }
    let fields = value.and_then(Value::as_object);
    let items = value.and_then(Value::as_array);
    let text = value.and_then(Value::as_str);
    for (key, spec) in schema.as_object().context(INVALID)? {
        match key.as_str() {
            "type" if spec.is_array() => {
                let mut seen = BTreeSet::new();
                let mut valid = false;
                for entry in spec.as_array().context(INVALID)? {
                    let kind = entry.as_str().context(INVALID)?;
                    ensure!(seen.insert(kind), INVALID);
                    valid |= matches(kind, value)?;
                }
                ensure!(valid, MISMATCH);
            }
            "type" => ensure!(matches(spec.as_str().context(INVALID)?, value)?, MISMATCH),
            "const" => ensure!(value.is_none_or(|v| v == spec), MISMATCH),
            "enum" => {
                let choices = spec.as_array().filter(|a| !a.is_empty()).context(INVALID)?;
                ensure!(value.is_none_or(|v| choices.contains(v)), MISMATCH);
            }
            "properties" => {
                for (name, child) in spec.as_object().context(INVALID)? {
                    validate(child, fields.and_then(|f| f.get(name)), depth + 1, budget)?;
                }
            }
            "required" => {
                let mut seen = BTreeSet::new();
                for name in spec.as_array().context(INVALID)? {
                    let name = name.as_str().context(INVALID)?;
                    ensure!(seen.insert(name), INVALID);
                    ensure!(
                        fields.is_none_or(|f| f.contains_key(name)),
                        "missing required MCP argument {name}"
                    );
                }
            }
            "additionalProperties" => validate(spec, None, depth + 1, budget)?,
            "items" => {
                validate(spec, None, depth + 1, budget)?;
                for item in items.into_iter().flatten() {
                    validate(spec, Some(item), depth + 1, budget)?;
                }
            }
            "minItems" | "maxItems" | "minLength" | "maxLength" | "minProperties"
            | "maxProperties" => {
                let bound = spec.as_u64().context(INVALID)?;
                let length = match &key[3..] {
                    "Items" => items.map(Vec::len),
                    "Length" => text.map(|s| s.chars().count()),
                    _ => fields.map(|f| f.len()),
                };
                if let Some(n) = length {
                    ensure!(
                        if key.starts_with("min") {
                            n as u64 >= bound
                        } else {
                            n as u64 <= bound
                        },
                        MISMATCH
                    );
                }
            }
            "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" => {
                let bound = spec.as_number().context(INVALID)?;
                ensure!(
                    integer(bound) || bound.as_f64().is_some_and(f64::is_finite),
                    INVALID
                );
                if let Some(number) = value.and_then(Value::as_number) {
                    let order = numeric_order(number, bound).context(MISMATCH)?;
                    let valid = match key.as_str() {
                        "minimum" => order.is_ge(),
                        "maximum" => order.is_le(),
                        "exclusiveMinimum" => order.is_gt(),
                        _ => order.is_lt(),
                    };
                    ensure!(valid, MISMATCH);
                }
            }
            "title" | "description" | "$schema" | "$comment" | "format" => {
                ensure!(spec.is_string(), INVALID)
            }
            "default" | "examples" | "deprecated" | "readOnly" | "writeOnly" => (),
            _ => bail!(INVALID),
        }
    }
    if let Some(fields) = fields {
        for (name, arg) in fields {
            if schema["properties"].get(name).is_none() {
                if let Some(extra) = schema.get("additionalProperties") {
                    validate(extra, Some(arg), depth + 1, budget)?;
                } else {
                    // Preserve the existing closed argument list for declared parameters.
                    ensure!(
                        !schema["properties"]
                            .as_object()
                            .is_some_and(|f| !f.is_empty()),
                        MISMATCH
                    );
                }
            }
        }
    }
    Ok(())
}

pub(super) fn tool(descriptor: &Value, arguments: &Value) -> Result<()> {
    let schema = match (
        descriptor.get("inputSchema"),
        descriptor.get("input_schema"),
    ) {
        (Some(schema), None) | (None, Some(schema)) => schema,
        _ => bail!(INVALID),
    };
    ensure!(schema["type"] == "object", INVALID);
    validate(schema, Some(arguments), 0, &mut 65_536)
}

pub(super) fn prompt(descriptor: &Value, arguments: &Value) -> Result<()> {
    let mut names = BTreeSet::new();
    if let Some(input) = descriptor.get("arguments") {
        for arg in input.as_array().context(INVALID)? {
            let name = super::required(arg, "name")?;
            ensure!(names.insert(name), INVALID);
            if let Some(required) = arg.get("required") {
                ensure!(
                    !required.as_bool().context(INVALID)? || arguments.get(name).is_some(),
                    MISMATCH
                );
            }
        }
    }
    ensure!(
        arguments.as_object().is_some_and(|args| args
            .iter()
            .all(|(k, v)| names.contains(k.as_str()) && v.is_string())),
        MISMATCH
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn integer_constraints_distinguish_adjacent_large_values() {
        let minus_zero: Number = serde_json::from_str("-0").unwrap();
        assert_eq!(
            numeric_order(&minus_zero, &Number::from(0)),
            Some(Ordering::Equal)
        );
        let n = 1_i64 << 53;
        for (test, bound, allowed, denied) in [
            ("maximum", n, n, n + 1),
            ("minimum", -n, -n, -n - 1),
            ("exclusiveMaximum", n + 1, n, n + 1),
            ("exclusiveMinimum", -n - 1, -n, -n - 1),
        ] {
            let spec = json!({"inputSchema":{"type":"object","properties":{"n":{"type":"integer", (test):bound}}}});
            assert!(tool(&spec, &json!({"n":allowed})).is_ok());
            assert!(tool(&spec, &json!({"n":denied})).is_err());
        }
    }

    #[test]
    fn invalid_schemas_and_nested_arguments_are_refused_before_dispatch() {
        let spec = json!({"inputSchema":{"type":"object","required":["rows"],"properties":{
            "rows":{"type":"array","items":{"type":"object","properties":{
                "flag":{"type":"boolean"},"n":{"type":"integer","minimum":1}},
                "required":["flag"],"additionalProperties":false}}
        }}});
        assert!(tool(&spec, &json!({"rows":[{"flag":true,"n":2}]})).is_ok());
        for bad in [
            json!(null),
            json!({}),
            json!({"flag":1}),
            json!({"flag":true,"n":0}),
            json!({"flag":true,"other":0}),
        ] {
            assert!(tool(&spec, &json!({"rows":[bad]})).is_err());
        }
        for bad in [
            json!({}),
            json!({"type":"object","required":[1]}),
            json!({"type":"object","properties":{"omitted":{"type":"bogus"}}}),
            json!({"type":"object","additionalProperties":1}),
            json!({"type":"object","$ref":"external"}),
        ] {
            assert!(tool(&json!({"inputSchema":bad}), &json!({})).is_err());
        }
    }
}
