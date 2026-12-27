//! Checks tool arguments against the full server-side contract:
//! the subset `@valibot/to-json-schema` emits for these tools (object,
//! properties, required, additionalProperties, type, const, enum, items,
//! allOf, oneOf, anyOf, bounds, uniqueness, nonblank text and OCR conditionals).
//! Invalid arguments are refused before the tool runs.
use serde_json::Value;

pub fn validate(label: &str, value: &Value, schema: &Value) -> Result<(), String> {
    check(value, schema, "")
        .map_err(|detail| format!("{label} did not match its advertised schema: {detail}"))
}

fn kind_matches(kind: &str, value: &Value) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.as_f64().is_some_and(f64::is_finite),
        "integer" => value
            .as_f64()
            .is_some_and(|n| n.is_finite() && n.fract() == 0.0),
        _ => true,
    }
}

fn check(value: &Value, schema: &Value, path: &str) -> Result<(), String> {
    let Some(schema) = schema.as_object() else {
        return Ok(());
    };
    if let (Some(condition), Some(consequence)) = (schema.get("if"), schema.get("then"))
        && check(value, condition, path).is_ok()
    {
        check(value, consequence, path)?;
    }
    if let Some(parts) = schema.get("allOf").and_then(Value::as_array) {
        for part in parts {
            check(value, part, path)?;
        }
    }
    if let Some(pattern) = schema.get("pattern").and_then(Value::as_str) {
        if pattern != r"\S" {
            return Err(format!("{path}/ Unsupported pattern"));
        }
        if value.as_str().is_some_and(|s| s.trim().is_empty()) {
            return Err(format!("{path}/ Expected non-blank text"));
        }
    }
    if let Some(expected) = schema.get("const")
        && value != expected
    {
        return Err(format!("{path}/ Invalid type: Expected {expected}"));
    }
    if let Some(options) = schema.get("enum").and_then(Value::as_array)
        && !options.contains(value)
    {
        return Err(format!(
            "{path}/ Invalid option: Expected one of {}",
            schema["enum"]
        ));
    }
    match schema.get("type") {
        Some(Value::String(kind)) if !kind_matches(kind, value) => {
            return Err(format!("{path}/ Invalid type: Expected {kind}"));
        }
        Some(Value::Array(kinds))
            if !kinds
                .iter()
                .filter_map(Value::as_str)
                .any(|k| kind_matches(k, value)) =>
        {
            return Err(format!(
                "{path}/ Invalid type: Expected one of {}",
                schema["type"]
            ));
        }
        _ => {}
    }
    if let Some(number) = value.as_f64() {
        if schema
            .get("minimum")
            .and_then(Value::as_f64)
            .is_some_and(|m| number < m)
        {
            return Err(format!(
                "{path}/ Invalid value: Expected >= {}",
                schema["minimum"]
            ));
        }
        if schema
            .get("maximum")
            .and_then(Value::as_f64)
            .is_some_and(|m| number > m)
        {
            return Err(format!(
                "{path}/ Invalid value: Expected <= {}",
                schema["maximum"]
            ));
        }
    }
    for (key, alternatives) in [("oneOf", true), ("anyOf", false)] {
        if let Some(options) = schema.get(key).and_then(Value::as_array) {
            let mut first = None;
            let passing = options
                .iter()
                .filter(|option| match check(value, option, path) {
                    Ok(()) => true,
                    Err(error) => {
                        first.get_or_insert(error);
                        false
                    }
                })
                .count();
            if passing == 0 || (alternatives && passing > 1) {
                return Err(first.unwrap_or_else(|| format!("{path}/ Invalid type")));
            }
        }
    }
    if let (Some(object), true) = (value.as_object(), value.is_object()) {
        let properties = schema.get("properties").and_then(Value::as_object);
        for required in schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !object.contains_key(required) {
                let expected = properties
                    .and_then(|p| p.get(required)?.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("value");
                return Err(format!(
                    "{path}/{required} Missing field: Expected {expected}"
                ));
            }
        }
        for (key, item) in object {
            match properties.and_then(|p| p.get(key)) {
                Some(property) => check(item, property, &format!("{path}/{key}"))?,
                None => match schema.get("additionalProperties") {
                    Some(Value::Bool(false)) => {
                        let allowed = properties
                            .into_iter()
                            .flat_map(|p| p.keys())
                            .map(String::as_str)
                            .collect::<Vec<_>>()
                            .join(", ");
                        return Err(format!(
                            "{path}/{key} Unknown field `{key}`. Allowed: {allowed}."
                        ));
                    }
                    Some(extra @ Value::Object(_)) => check(item, extra, &format!("{path}/{key}"))?,
                    _ => {}
                },
            }
        }
    }
    if let Some(items) = value.as_array() {
        if let Some(min) = schema.get("minItems").and_then(Value::as_u64)
            && (items.len() as u64) < min
        {
            return Err(format!("{path}/ Expected at least {min} items"));
        }
        if let Some(max) = schema.get("maxItems").and_then(Value::as_u64)
            && items.len() as u64 > max
        {
            return Err(format!("{path}/ Expected at most {max} items"));
        }
        let unique = schema.get("uniqueItems") == Some(&Value::Bool(true));
        for (index, item) in items.iter().enumerate() {
            if unique && items[..index].contains(item) {
                return Err(format!("{path}/{index} Expected a unique item"));
            }
            if let Some(child) = schema.get("items") {
                check(item, child, &format!("{path}/{index}"))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strict_objects_refuse_extra_keys_and_wrong_types() {
        let schema = json!({"type": "object", "properties": {
            "page": {"type": "number"}, "tabId": {"type": "string"}},
            "required": ["page"], "additionalProperties": false});
        assert!(validate("t", &json!({"page": 3}), &schema).is_ok());
        assert!(
            validate("t", &json!({"page": "3"}), &schema)
                .unwrap_err()
                .contains("/page")
        );
        assert!(
            validate("t", &json!({"tabId": "a"}), &schema)
                .unwrap_err()
                .contains("/page")
        );
        assert!(
            validate("t", &json!({"page": 1, "path": "/etc"}), &schema)
                .unwrap_err()
                .contains("/path Unknown field `path`. Allowed: page, tabId.")
        );
    }
}
