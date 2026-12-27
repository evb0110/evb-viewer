//! Bounded page reads with continuation fields, ported from `mcpPageSelection.ts`.
use serde_json::{Map, Value};
use std::collections::BTreeSet;

pub const MAX_PAGES: usize = 50;
pub const MAX_SEARCH_PAGES: usize = 50_000;
struct Set {
    explicit: Vec<u64>,
    range: Option<(u64, u64)>,
}

fn parse(
    params: &Map<String, Value>,
    fallback: Option<u64>,
    count: Option<u64>,
) -> Result<Set, String> {
    let page = |v: &Value| {
        super::input::page_number(
            v.as_f64(),
            count.unwrap_or(i32::MAX as u64),
            "Page selection",
        )
    };
    let mut explicit = BTreeSet::new();
    if let Some(value) = params.get("pages") {
        let pages = value
            .as_array()
            .filter(|v| !v.is_empty())
            .ok_or("pages must be a nonempty list.")?;
        for value in pages {
            explicit.insert(page(value)?);
        }
    }
    let start = params.get("startPage").map(page).transpose()?;
    let end = params.get("endPage").map(page).transpose()?;
    let range = start.or(end).zip(end.or(start));
    if range.is_some_and(|(a, b)| a > b) {
        return Err("endPage must be greater than or equal to startPage.".into());
    }
    if explicit.is_empty()
        && range.is_none()
        && let Some(page) = fallback
    {
        explicit.insert(page.min(count.unwrap_or(u64::MAX)));
    }
    Ok(Set {
        explicit: explicit.into_iter().collect(),
        range,
    })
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

pub fn plan_read(
    params: &Map<String, Value>,
    fallback: Option<u64>,
    count: Option<u64>,
) -> Result<Plan, String> {
    let set = parse(params, fallback, count)?;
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
        return Ok(Plan { pages, fields });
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
        return Ok(Plan { pages, fields });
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
    Ok(Plan { pages, fields })
}

/// The pages a scoped search covers; empty means the whole document.
pub fn search_pages(params: &Map<String, Value>, count: Option<u64>) -> Result<Vec<u64>, String> {
    let set = parse(params, None, count)?;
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
    use serde_json::json;

    fn plan(params: Value, fallback: Option<u64>, count: Option<u64>) -> Value {
        let plan = plan_read(params.as_object().unwrap(), fallback, count).unwrap();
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
