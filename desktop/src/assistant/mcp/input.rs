//! Action input readers of `documentWorkspaceAgentInputs.ts` and `documentWorkspaceAgentPages.ts`:
//! a key is read only when it holds the type asked for.
use serde_json::{Map, Value};

pub fn has(input: &Map<String, Value>, key: &str) -> bool {
    input.contains_key(key)
}

/// `getAgentNumberInput`: a finite number, else none.
pub fn number(input: &Map<String, Value>, key: &str) -> Option<f64> {
    input.get(key)?.as_f64().filter(|n| n.is_finite())
}

pub fn boolean(input: &Map<String, Value>, key: &str) -> Option<bool> {
    input.get(key)?.as_bool()
}

/// `getAgentRawStringInput`.
pub fn raw_string<'a>(input: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    input.get(key)?.as_str()
}

/// `getAgentStringInput`: trimmed and not empty.
pub fn string<'a>(input: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    raw_string(input, key)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// `getAgentNullableStringInput`: `Some(None)` for an explicit null, the trimmed text for a string.
pub fn nullable_string(input: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match input.get(key)? {
        Value::Null => Some(None),
        Value::String(text) => Some(Some(text.trim().to_owned())),
        _ => None,
    }
}

/// `getAgentNumberArrayInput`: every item a finite number, else none.
pub fn number_array(input: &Map<String, Value>, key: &str) -> Option<Vec<f64>> {
    input
        .get(key)?
        .as_array()?
        .iter()
        .map(|v| v.as_f64().filter(|n| n.is_finite()))
        .collect()
}

/// `requireAgentPdfPageCount`.
pub fn require_pages(total: u64, id: &str) -> Result<u64, String> {
    if total == 0 {
        return Err(format!("{id} requires an open PDF document."));
    }
    Ok(total)
}

/// `normalizeAgentPageNumber`.
pub fn page_number(value: Option<f64>, total: u64, id: &str) -> Result<u64, String> {
    let count = require_pages(total, id)?;
    let Some(value) = value else {
        return Err(format!("{id} requires a valid one-based page number."));
    };
    if value.fract() != 0.0 {
        return Err(format!("{id} page must be a positive whole number."));
    }
    let page = value;
    if page < 1.0 || page > count as f64 {
        return Err(format!(
            "{id} page {} is outside the document.",
            js_number(page)
        ));
    }
    Ok(page as u64)
}

/// A number as JavaScript's `String(n)` writes it, for messages the TypeScript server formats.
pub fn js_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e21 {
        format!("{}", value as i64)
    } else {
        serde_json::Number::from_f64(value).map_or_else(|| value.to_string(), |n| n.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn readers_take_only_their_type_and_pages_stay_in_the_document() {
        let input = json!({"n": 2.9, "s": "  x ", "z": null, "a": [1, 2.5], "b": [1, "2"]});
        let input = input.as_object().unwrap();
        assert_eq!(number(input, "n"), Some(2.9));
        assert_eq!(number(input, "s"), None);
        assert_eq!(string(input, "s"), Some("x"));
        assert_eq!(nullable_string(input, "z"), Some(None));
        assert_eq!(number_array(input, "a"), Some(vec![1.0, 2.5]));
        assert_eq!(number_array(input, "b"), None);
        assert!(page_number(Some(2.9), 4, "x.y").is_err());
        assert_eq!(
            page_number(Some(5.0), 4, "x.y").unwrap_err(),
            "x.y page 5 is outside the document."
        );
        assert_eq!(
            page_number(Some(1.0), 0, "x.y").unwrap_err(),
            "x.y requires an open PDF document."
        );
        assert_eq!(js_number(0.25), "0.25");
        assert_eq!(js_number(-0.0), "0");
    }
}
