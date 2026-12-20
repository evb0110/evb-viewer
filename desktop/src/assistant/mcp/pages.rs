//! Bounded page reads with continuation fields, ported from `mcpPageSelection.ts`.
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

pub const MAX_PAGES: usize = 50;
pub const MAX_SEARCH_PAGES: usize = 50_000;
const MAX_PAGE: f64 = 2_147_483_647.0;

pub fn normalize(value: &Value, count: Option<u64>) -> Option<u64> {
    let number = value.as_f64().filter(|n| n.is_finite())?;
    let page = number.trunc().clamp(1.0, MAX_PAGE) as u64;
    Some(count.map_or(page, |count| page.min(count)))
}

struct Set {
    explicit: Vec<u64>,
    range: Option<(u64, u64)>,
}

fn parse(params: &Map<String, Value>, fallback: Option<u64>, count: Option<u64>) -> Set {
    let mut explicit = BTreeSet::new();
    for page in params
        .get("pages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(page) = normalize(page, count) {
            explicit.insert(page);
        }
    }
    let start = params.get("startPage").and_then(|v| normalize(v, count));
    let end = params.get("endPage").and_then(|v| normalize(v, count));
    let range = (start.is_some() || end.is_some()).then(|| {
        let a = start.or(end).unwrap_or(1);
        let b = end.or(start).unwrap_or(1);
        (a.min(b), a.max(b))
    });
    if explicit.is_empty()
        && range.is_none()
        && let Some(page) = fallback.and_then(|p| normalize(&json!(p), count))
    {
        explicit.insert(page);
    }
    Set {
        explicit: explicit.into_iter().collect(),
        range,
    }
}

fn requested(set: &Set) -> u64 {
    match set.range {
        None => set.explicit.len() as u64,
        Some((start, end)) => {
            end - start
                + 1
                + set
                    .explicit
                    .iter()
                    .filter(|p| **p < start || **p > end)
                    .count() as u64
        }
    }
}

fn take(set: &Set, limit: usize, after: u64) -> Vec<u64> {
    let mut result = Vec::new();
    let mut explicit = set
        .explicit
        .iter()
        .copied()
        .filter(|p| *p > after)
        .peekable();
    let mut cursor = set.range.map(|(start, _)| start.max(after + 1));
    let end = set.range.map_or(0, |(_, end)| end);
    while result.len() < limit {
        let next_explicit = explicit.peek().copied();
        let next_range = cursor.filter(|c| *c <= end);
        match (next_explicit, next_range) {
            (None, None) => break,
            (Some(e), r) if r.is_none_or(|r| e < r) => {
                result.push(e);
                explicit.next();
            }
            (e, Some(r)) => {
                result.push(r);
                if e == Some(r) {
                    explicit.next();
                }
                cursor = Some(r + 1);
            }
            _ => unreachable!(),
        }
    }
    result
}

pub struct Plan {
    pub pages: Vec<u64>,
    pub fields: Map<String, Value>,
}

pub fn plan_read(params: &Map<String, Value>, fallback: Option<u64>, count: Option<u64>) -> Plan {
    let set = parse(params, fallback, count);
    let total = requested(&set);
    let pages = take(&set, MAX_PAGES, 0);
    let remaining = total - pages.len() as u64;
    let mut fields = Map::new();
    fields.insert("requestedPageCount".into(), total.into());
    fields.insert("returnedPageCount".into(), pages.len().into());
    fields.insert("maxPagesPerRequest".into(), MAX_PAGES.into());
    if remaining == 0 {
        fields.insert("remainingPageCount".into(), 0.into());
        fields.insert("truncated".into(), false.into());
        return Plan { pages, fields };
    }
    fields.insert("remainingPageCount".into(), remaining.into());
    fields.insert("truncated".into(), true.into());
    let last = *pages.last().expect("some pages");
    let first_remaining = take(&set, 1, last)[0];
    let last_remaining = set
        .explicit
        .last()
        .copied()
        .unwrap_or(0)
        .max(set.range.map_or(0, |(_, e)| e));
    if last_remaining - first_remaining + 1 == remaining
        && (set.range.is_some() || remaining > MAX_PAGES as u64)
    {
        fields.insert("nextStartPage".into(), first_remaining.into());
        fields.insert("nextEndPage".into(), last_remaining.into());
        return Plan { pages, fields };
    }
    let rest = set
        .range
        .filter(|(_, end)| *end > last)
        .map(|(start, end)| (start.max(last + 1), end));
    if let Some((start, end)) = rest {
        fields.insert("nextStartPage".into(), start.into());
        fields.insert("nextEndPage".into(), end.into());
    }
    let next: Vec<u64> = set
        .explicit
        .iter()
        .copied()
        .filter(|p| *p > last && rest.is_none_or(|(s, e)| *p < s || *p > e))
        .collect();
    if !next.is_empty() {
        fields.insert("nextPages".into(), next.into());
    }
    Plan { pages, fields }
}

/// The pages a scoped search covers; empty means the whole document.
pub fn search_pages(params: &Map<String, Value>, count: Option<u64>) -> Result<Vec<u64>, String> {
    let set = parse(params, None, count);
    let total = requested(&set);
    if total == 0 || (count == Some(total) && total > MAX_PAGES as u64) {
        return Ok(Vec::new());
    }
    if total > MAX_SEARCH_PAGES as u64 {
        return Err(format!(
            "Too many pages requested for a scoped search; maximum is {MAX_SEARCH_PAGES} pages (omit pages/startPage/endPage to search the entire document)."
        ));
    }
    Ok(take(&set, total as usize, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(params: Value, fallback: Option<u64>, count: Option<u64>) -> Value {
        let plan = plan_read(params.as_object().unwrap(), fallback, count);
        let mut fields = plan.fields;
        fields.insert("pages".into(), plan.pages.into());
        Value::Object(fields)
    }

    #[test]
    fn continuation_fields_match_the_typescript_plan() {
        let v = plan(json!({"startPage": 1, "endPage": 120}), None, Some(500));
        assert_eq!(v["pages"].as_array().unwrap().len(), 50);
        assert_eq!(
            (v["nextStartPage"].as_u64(), v["nextEndPage"].as_u64()),
            (Some(51), Some(120))
        );
        assert_eq!(v["remainingPageCount"], 70);
        let pages: Vec<u64> = (1..=60).map(|p| p * 2).collect();
        let v = plan(json!({"pages": pages}), None, Some(500));
        assert_eq!(v["truncated"], true);
        assert_eq!(v["nextPages"].as_array().unwrap().len(), 10);
        assert!(v.get("nextStartPage").is_none());
        let v = plan(json!({}), Some(7), Some(4));
        assert_eq!(v["pages"], json!([4]));
        assert_eq!(v["truncated"], false);
        let v = plan(
            json!({"pages": [3, 200], "startPage": 10, "endPage": 70}),
            None,
            Some(300),
        );
        assert_eq!(v["pages"].as_array().unwrap()[..2], [json!(3), json!(10)]);
        assert_eq!(
            (v["nextStartPage"].as_u64(), v["nextEndPage"].as_u64()),
            (Some(59), Some(70))
        );
        assert_eq!(v["nextPages"], json!([200]));
    }
}
