//! The page-label plans and writes of `createDocumentAgentPageLabels.ts` (M23): proposals from
//! ranges, inclusive segments or explicit labels, with the changed-page diff, over the ranges the
//! document's metadata holds. Pure: the caller commits the next ranges as one undoable edit.
use super::{PageLabels, Segment};
use crate::history::metadata::{self, LabelRange};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const MAX_DIFF_SAMPLES: usize = 50;
/// `PAGE_LABEL_SMALL_COMPATIBILITY_MAX_PAGES`.
const SMALL: usize = 200;

fn number(input: &Map<String, Value>, key: &str) -> Option<f64> {
    input.get(key)?.as_f64().filter(|n| n.is_finite())
}

fn raw_string<'a>(input: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    input.get(key)?.as_str()
}

fn require_pages(total: u32, id: &str) -> Result<u32, String> {
    if total == 0 {
        return Err(format!("{id} requires an open PDF document."));
    }
    Ok(total)
}

fn page_number(value: Option<f64>, total: u32, id: &str) -> Result<u32, String> {
    require_pages(total, id)?;
    let Some(page) = value else {
        return Err(format!("{id} requires a valid one-based page number."));
    };
    let page = page.trunc();
    if page < 1.0 || page > f64::from(total) {
        return Err(format!(
            "{id} page {} is outside the document.",
            page as i64
        ));
    }
    Ok(page as u32)
}

fn segment(range: &LabelRange) -> Segment {
    Segment::from_range(range, usize::MAX)
}

fn range(start_page: u32, style: Option<&str>, prefix: &str, start_number: u64) -> LabelRange {
    LabelRange {
        start_page,
        style: style.map(str::to_owned),
        prefix: prefix.to_owned(),
        start_number,
    }
}

/// The range numbering `page` in normalized `ranges`.
fn range_for(ranges: &[LabelRange], page: u32) -> LabelRange {
    ranges[..ranges.partition_point(|r| r.start_page <= page)]
        .last()
        .cloned()
        .unwrap_or_else(|| range(1, Some("D"), "", 1))
}

fn default_ranges(total: u32) -> Vec<LabelRange> {
    metadata::normalize(&[range(1, Some("D"), "", 1)], total)
}

/// `normalizeAgentPageLabelStyle`.
fn style_input(value: Option<&Value>) -> Option<&'static str> {
    match value {
        Some(Value::Null) => None,
        Some(Value::String(text)) => match text.as_str() {
            "D" => Some("D"),
            "R" => Some("R"),
            "r" => Some("r"),
            "A" => Some("A"),
            "a" => Some("a"),
            other => match other.trim().to_lowercase().as_str() {
                "roman" | "roman-upper" | "uppercase-roman" => Some("R"),
                "roman-lower" | "lowercase-roman" => Some("r"),
                "letters" | "letters-upper" | "alpha" | "alpha-upper" | "uppercase-alpha" => {
                    Some("A")
                }
                "letters-lower" | "alpha-lower" | "lowercase-alpha" => Some("a"),
                "literal" | "none" | "prefix" | "" => None,
                _ => Some("D"),
            },
        },
        _ => Some("D"),
    }
}

/// `getStyleInput`: the first style alias the input sets.
fn style_value(input: &Map<String, Value>) -> Option<&Value> {
    ["style", "numberStyle", "format"]
        .iter()
        .find_map(|key| input.get(*key))
}

fn start_number(input: &Map<String, Value>, style: Option<&str>) -> u64 {
    let start = number(input, "startNumber")
        .or_else(|| number(input, "number"))
        .unwrap_or(1.0);
    // `toPositiveInt` then `admitPdfPageLabelStartNumber`.
    let start = if start >= 1.0 {
        start.trunc() as u64
    } else {
        1
    };
    metadata::admit_start_number(style, start)
}

/// `normalizePageLabelRangeInput`.
fn range_input(input: &Map<String, Value>, total: u32, id: &str) -> Result<LabelRange, String> {
    let literal = raw_string(input, "label");
    let explicit_style = ["style", "numberStyle", "format"]
        .iter()
        .any(|k| input.contains_key(*k));
    let explicit_prefix = input.contains_key("prefix");
    let bare_literal = !explicit_style && !explicit_prefix && literal.is_some();
    let style = if bare_literal {
        None
    } else {
        style_input(style_value(input))
    };
    let start = page_number(
        number(input, "page")
            .or_else(|| number(input, "pageNumber"))
            .or_else(|| number(input, "startPage")),
        total,
        id,
    )?;
    let prefix = if bare_literal {
        literal.unwrap_or_default()
    } else {
        raw_string(input, "prefix").unwrap_or_default()
    };
    Ok(range(start, style, prefix, start_number(input, style)))
}

fn end_input(input: &Map<String, Value>, start: u32, total: u32, id: &str) -> Result<u32, String> {
    let end = page_number(
        Some(
            number(input, "endPage")
                .or_else(|| number(input, "toPage"))
                .or_else(|| number(input, "lastPage"))
                .unwrap_or(f64::from(start)),
        ),
        total,
        id,
    )?;
    if end < start {
        return Err(format!(
            "{id} endPage must be greater than or equal to startPage."
        ));
    }
    Ok(end)
}

/// `replacePageLabelRanges`: each span in order, the page after it keeping its numbering.
fn replace_many(
    total: u32,
    ranges: &[LabelRange],
    edits: &[(u32, u32, LabelRange)],
) -> Vec<LabelRange> {
    let mut next = metadata::normalize(ranges, total);
    for (first, last, replacement) in edits {
        next = metadata::replace(total, &next, *first, *last, replacement);
    }
    next
}

/// `applySparsePageLabelUpdates`: a page whose text an update changes becomes a one-page literal,
/// and the page after it keeps its numbering.
fn sparse(
    total: u32,
    ranges: &[LabelRange],
    updates: impl IntoIterator<Item = (f64, String)>,
) -> Vec<LabelRange> {
    let current = metadata::normalize(ranges, total);
    let mut literals = BTreeMap::new();
    for (page, label) in updates {
        let page = page.trunc();
        if !page.is_finite() || page < 1.0 || page > f64::from(total) {
            continue;
        }
        let page = page as u32;
        if literals.contains_key(&page)
            || !segment(&range_for(&current, page)).matches(page as usize, &label, false)
        {
            literals.insert(page, label);
        }
    }
    // All pages at once: a replacement for each one would copy every range every time.
    let kept = |page: u32| !literals.contains_key(&page);
    let mut next: Vec<_> = current
        .iter()
        .filter(|range| kept(range.start_page))
        .cloned()
        .collect();
    for (&page, label) in &literals {
        next.push(range(page, None, label, 1));
        if page < total && kept(page + 1) {
            next.push(metadata::continued(
                &range_for(&current, page + 1),
                page + 1,
            ));
        }
    }
    metadata::normalize(&next, total)
}

/// `inferCandidates`: the literal, then decimal, roman and alphabetic readings of a label.
fn candidates(label: &str) -> Vec<LabelRange> {
    let line_break = |s: &str| s.contains(['\n', '\r', '\u{2028}', '\u{2029}']);
    let run_start = |inside: &dyn Fn(char) -> bool| {
        label
            .char_indices()
            .rev()
            .take_while(|(_, c)| inside(*c))
            .last()
            .map_or(label.len(), |(i, _)| i)
    };
    let mut out = vec![range(1, None, label, 1)];
    let start = run_start(&|c| c.is_ascii_digit());
    if start < label.len() && !line_break(&label[..start]) {
        let number = label[start..].parse::<f64>().unwrap_or(1.0);
        let number = if number.is_finite() && number >= 1.0 {
            number.trunc() as u64
        } else {
            1
        };
        out.push(range(1, Some("D"), &label[..start], number));
    }
    let start = run_start(&|c| "ivxlcdm".contains(c.to_ascii_lowercase()));
    let suffix = &label[start..];
    if let Some(value) = super::parse_roman(suffix)
        && !line_break(&label[..start])
    {
        let style = if suffix == suffix.to_lowercase() {
            "r"
        } else {
            "R"
        };
        out.push(range(1, Some(style), &label[..start], value));
    }
    let start = run_start(&|c| c.is_ascii_alphabetic());
    let suffix = &label[start..];
    if let Some(value) = super::parse_letters(suffix)
        && !line_break(&label[..start])
    {
        let style = if suffix == suffix.to_lowercase() {
            "a"
        } else {
            "A"
        };
        out.push(range(1, Some(style), &label[..start], value));
    }
    out
}

/// `derivePageLabelRangesFromLabels`: the fewest ranges that print exactly these labels.
fn derive(labels: &[String], total: u32) -> Vec<LabelRange> {
    if total == 0 {
        return Vec::new();
    }
    if labels.len() != total as usize {
        return vec![range(1, Some("D"), "", 1)];
    }
    let mut ranges = Vec::new();
    let mut index = 0;
    while index < labels.len() {
        let all = candidates(&labels[index]);
        let mut best = all[0].clone();
        let mut best_length = 1;
        let mut best_priority = u8::from(best.style.is_some());
        for candidate in &all {
            let seg = segment(candidate);
            if !seg.matches(1, &labels[index], false) {
                continue;
            }
            let mut length = 1;
            while index + length < labels.len()
                && seg.matches(1 + length, &labels[index + length], false)
            {
                length += 1;
            }
            let priority = u8::from(candidate.style.is_some());
            if length > best_length || (length == best_length && priority > best_priority) {
                best = candidate.clone();
                best_length = length;
                best_priority = priority;
            }
        }
        best.start_page = index as u32 + 1;
        ranges.push(best);
        index += best_length;
    }
    metadata::normalize(&ranges, total)
}

fn labels_of(value: &[Value]) -> Vec<String> {
    value
        .iter()
        .map(|label| label.as_str().unwrap_or_default().to_owned())
        .collect()
}

fn page_updates(updates: &[Value], total: u32, id: &str) -> Result<Vec<(f64, String)>, String> {
    updates
        .iter()
        .filter_map(Value::as_object)
        .map(|update| {
            let page = page_number(
                number(update, "page").or_else(|| number(update, "pageNumber")),
                total,
                id,
            )?;
            Ok((
                f64::from(page),
                raw_string(update, "label").unwrap_or_default().to_owned(),
            ))
        })
        .collect()
}

/// `applyExplicitLabelsToRanges`.
fn explicit(
    ranges: Vec<LabelRange>,
    input: &Map<String, Value>,
    total: u32,
    id: &str,
) -> Result<Vec<LabelRange>, String> {
    let mut ranges = ranges;
    let labels = input.get("labels").and_then(Value::as_array);
    if let Some(labels) = labels {
        let start = page_number(
            Some(
                number(input, "startPage")
                    .or_else(|| number(input, "page"))
                    .unwrap_or(1.0),
            ),
            total,
            id,
        )?;
        let count = labels.len().min((total - start + 1) as usize);
        let updates = labels[..count].iter().enumerate().map(|(i, label)| {
            (
                f64::from(start) + i as f64,
                label.as_str().unwrap_or_default().to_owned(),
            )
        });
        ranges = sparse(total, &ranges, updates.collect::<Vec<_>>());
    }
    let updates = input.get("updates").and_then(Value::as_array);
    if let Some(updates) = updates {
        ranges = sparse(total, &ranges, page_updates(updates, total, id)?);
    }
    if labels.is_none() && updates.is_none() && input.contains_key("label") {
        let page = page_number(
            number(input, "page").or_else(|| number(input, "pageNumber")),
            total,
            id,
        )?;
        let label = raw_string(input, "label").unwrap_or_default().to_owned();
        ranges = sparse(total, &ranges, [(f64::from(page), label)]);
    }
    Ok(ranges)
}

fn base(input: &Map<String, Value>, total: u32, current: &[LabelRange]) -> Vec<LabelRange> {
    let base = ["base", "baseLabels"].iter().find_map(|k| {
        raw_string(input, k)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    });
    match base {
        Some("default" | "physical") => default_ranges(total),
        _ => current.to_vec(),
    }
}

/// `createRangesFromPageLabelInput`.
fn proposal(
    input: &Map<String, Value>,
    total: u32,
    current: &[LabelRange],
    id: &str,
) -> Result<(&'static str, Vec<LabelRange>), String> {
    if let Some(Value::Array(ranges)) = input.get("ranges") {
        let ranges = ranges
            .iter()
            .filter_map(Value::as_object)
            .map(|r| range_input(r, total, id))
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(("ranges", metadata::normalize(&ranges, total)));
    }
    if let Some(Value::Array(segments)) = input.get("segments") {
        let edits = segments
            .iter()
            .filter_map(Value::as_object)
            .map(|s| {
                let replacement = range_input(s, total, id)?;
                let end = end_input(s, replacement.start_page, total, id)?;
                Ok((replacement.start_page, end, replacement))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let ranges = base(input, total, current);
        return Ok(("segments", replace_many(total, &ranges, &edits)));
    }
    let labels = input.get("labels").and_then(Value::as_array);
    if labels.is_some()
        || input.get("updates").is_some_and(Value::is_array)
        || input.contains_key("label")
    {
        let mut ranges = base(input, total, current);
        let start = number(input, "startPage")
            .or_else(|| number(input, "page"))
            .unwrap_or(1.0);
        match labels {
            Some(labels) if start == 1.0 && labels.len() == total as usize => {
                ranges = derive(&labels_of(labels), total);
                if input.get("updates").is_some_and(Value::is_array) || input.contains_key("label")
                {
                    let mut rest = input.clone();
                    rest.remove("labels");
                    ranges = explicit(ranges, &rest, total, id)?;
                }
            }
            _ => ranges = explicit(ranges, input, total, id)?,
        }
        return Ok(("labels", metadata::normalize(&ranges, total)));
    }
    Err(format!(
        "{id} requires input.ranges, input.segments, input.labels, input.updates, or input.label."
    ))
}

fn snapshot(ranges: &[LabelRange], total: u32, dirty: bool) -> Value {
    PageLabels::from_ranges(ranges, total as usize)
        .with_dirty(dirty)
        .agent_snapshot(total as usize)
}

/// The full label of `page` (`getLabelForOffset`).
fn full(range: &LabelRange, page: u32) -> String {
    segment(range)
        .parts(page as usize)
        .iter()
        .map(|(part, repeat)| part.repeat(*repeat as usize))
        .collect()
}

/// `createPageLabelDiff`.
fn diff(total: u32, before: &[LabelRange], after: &[LabelRange], small: bool) -> Value {
    let mut changed = Vec::new();
    let (mut count, mut first, mut last) = (0u64, None, None);
    let mut note = |page: u32, b: String, a: String, changed: &mut Vec<Value>| {
        count += 1;
        first.get_or_insert(page);
        last = Some(page);
        if changed.len() < MAX_DIFF_SAMPLES {
            changed.push(json!({"page": page, "before": b, "after": a}));
        }
    };
    if small {
        for page in 1..=total {
            let (b, a) = (
                full(&range_for(before, page), page),
                full(&range_for(after, page), page),
            );
            if b != a {
                note(page, b, a, &mut changed);
            }
        }
    } else {
        let mut bounds: Vec<u32> = [1, total + 1]
            .into_iter()
            .chain(before.iter().chain(after).map(|r| r.start_page))
            .collect();
        bounds.sort_unstable();
        bounds.dedup();
        for pair in bounds.windows(2) {
            let (start, end) = (pair[0], (pair[1] - 1).min(total));
            if end < start {
                continue;
            }
            let (b, a) = (range_for(before, start), range_for(after, start));
            if b.style == a.style
                && b.prefix == a.prefix
                && (b.style.is_none()
                    || b.start_number as i64 - i64::from(b.start_page)
                        == a.start_number as i64 - i64::from(a.start_page))
            {
                continue;
            }
            let (sb, sa) = (segment(&b), segment(&a));
            for page in start..=end {
                if sb.parts(page as usize) == sa.parts(page as usize) {
                    continue;
                }
                note(
                    page,
                    sb.display(page as usize),
                    sa.display(page as usize),
                    &mut changed,
                );
            }
        }
    }
    json!({
        "wouldChange": count > 0, "changedPageCount": count,
        "unchangedPageCount": u64::from(total).saturating_sub(count),
        "firstChangedPage": first, "lastChangedPage": last, "changedPages": changed,
    })
}

/// The labels a request reads or edits.
pub struct Labels<'a> {
    pub ranges: &'a [LabelRange],
    pub total: u32,
    pub dirty: bool,
}

/// `previewAgentPageLabelPlan`: the proposal, its snapshot and its diff, without the viewer's state
/// warnings (the native views always show the metadata's labels).
pub fn preview(
    labels: &Labels,
    input: &Map<String, Value>,
    id: &str,
) -> Result<(Vec<LabelRange>, Value), String> {
    let total = require_pages(labels.total, id)?;
    let current = metadata::normalize(labels.ranges, total);
    let (mode, next) = proposal(input, total, &current, id)?;
    let mut proposed = snapshot(&next, total, labels.dirty);
    let current_view = snapshot(&current, total, labels.dirty);
    if let Some(proposed) = proposed.as_object_mut() {
        proposed.remove("viewerState");
    }
    let small = current_view["labels"].is_array()
        && proposed["labels"].is_array()
        && total as usize <= SMALL;
    let plan = json!({
        "inputMode": mode,
        "ranges": proposed["ranges"],
        "diff": diff(total, &current, &next, small),
        "issues": proposed["issues"],
        "proposed": proposed,
        "currentViewerState": current_view["viewerState"],
    });
    Ok((next, plan))
}

/// The parse step a write runs before its dry run.
pub fn parse(id: &str, input: &Map<String, Value>, total: u32) -> Result<(), String> {
    match id {
        "page_labels.set_ranges" => {
            let Some(Value::Array(ranges)) = input.get("ranges") else {
                return Err(format!("{id} requires input.ranges."));
            };
            for range in ranges.iter().filter_map(Value::as_object) {
                range_input(range, total, id)?;
            }
        }
        "page_labels.apply_range" => {
            apply_range(input, total, &[], id)?;
        }
        "page_labels.set_labels" => {
            if input.get("labels").is_some_and(Value::is_array) {
                return Ok(());
            }
            if let Some(Value::Array(updates)) = input.get("updates") {
                page_updates(updates, total, id)?;
                return Ok(());
            }
            page_number(
                number(input, "page").or_else(|| number(input, "pageNumber")),
                total,
                id,
            )?;
        }
        _ => {}
    }
    Ok(())
}

/// `applyAgentPageLabelsToRange`.
fn apply_range(
    input: &Map<String, Value>,
    total: u32,
    current: &[LabelRange],
    id: &str,
) -> Result<Vec<LabelRange>, String> {
    let start = page_number(
        number(input, "startPage")
            .or_else(|| number(input, "page"))
            .or_else(|| number(input, "pageNumber")),
        total,
        id,
    )?;
    let end = page_number(
        Some(
            number(input, "endPage")
                .or_else(|| number(input, "toPage"))
                .unwrap_or(f64::from(start)),
        ),
        total,
        id,
    )?;
    if end < start {
        return Err(format!(
            "{id} endPage must be greater than or equal to startPage."
        ));
    }
    let style = style_input(style_value(input));
    let replacement = range(
        start,
        style,
        raw_string(input, "prefix").unwrap_or_default(),
        start_number(input, style),
    );
    Ok(metadata::replace(total, current, start, end, &replacement))
}

/// A page-label write: the next ranges and the fields its answer adds to the snapshot.
pub fn write(
    labels: &Labels,
    id: &str,
    input: &Map<String, Value>,
) -> Result<(Vec<LabelRange>, Map<String, Value>), String> {
    let total = labels.total;
    let current = metadata::normalize(labels.ranges, total);
    let mut extra = Map::new();
    let next = match id {
        "page_labels.apply_plan" => {
            let (next, plan) = preview(labels, input, id)?;
            extra.insert("plan".into(), plan);
            next
        }
        "page_labels.set_ranges" => {
            let Some(Value::Array(ranges)) = input.get("ranges") else {
                return Err(format!("{id} requires input.ranges."));
            };
            let ranges = ranges
                .iter()
                .filter_map(Value::as_object)
                .map(|r| range_input(r, total, id))
                .collect::<Result<Vec<_>, _>>()?;
            metadata::normalize(&ranges, total)
        }
        "page_labels.apply_range" => apply_range(input, total, &current, id)?,
        "page_labels.set_labels" => {
            require_pages(total, id)?;
            let mut ranges = current.clone();
            let labels_input = input.get("labels").and_then(Value::as_array);
            if let Some(raw) = labels_input {
                ranges = if raw.len() == total as usize {
                    derive(&labels_of(raw), total)
                } else {
                    let updates = raw
                        .iter()
                        .take(total as usize)
                        .enumerate()
                        .map(|(i, label)| {
                            (
                                (i + 1) as f64,
                                label.as_str().unwrap_or_default().to_owned(),
                            )
                        });
                    sparse(total, &ranges, updates.collect::<Vec<_>>())
                };
            }
            let updates = input.get("updates").and_then(Value::as_array);
            if let Some(updates) = updates {
                ranges = sparse(total, &ranges, page_updates(updates, total, id)?);
            }
            if labels_input.is_none() && updates.is_none() {
                let page = page_number(
                    number(input, "page").or_else(|| number(input, "pageNumber")),
                    total,
                    id,
                )?;
                let label = raw_string(input, "label").unwrap_or_default().to_owned();
                ranges = sparse(total, &ranges, [(f64::from(page), label)]);
            }
            ranges
        }
        "page_labels.clear" => default_ranges(total),
        _ => return Err(format!("Unsupported EVB agent action: {id}")),
    };
    Ok((next, extra))
}

/// The snapshot `page_labels.read` and every write answer with, for `ranges`.
pub fn read(ranges: &[LabelRange], total: u32, dirty: bool) -> Value {
    snapshot(ranges, total, dirty)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    fn labels_after(ranges: &[LabelRange], total: u32) -> Vec<String> {
        (1..=total)
            .map(|p| full(&range_for(ranges, p), p))
            .collect()
    }

    #[test]
    fn a_segment_preview_keeps_the_numbering_after_it_and_diffs_the_changed_pages() {
        let current = default_ranges(10);
        let labels = Labels {
            ranges: &current,
            total: 10,
            dirty: false,
        };
        let input =
            object(json!({"segments": [{"startPage": 1, "endPage": 3, "style": "roman-lower"}]}));
        let (next, plan) = preview(&labels, &input, "page_labels.preview").unwrap();
        assert_eq!(plan["inputMode"], "segments");
        assert_eq!(
            labels_after(&next, 10)[..5],
            ["i", "ii", "iii", "4", "5"].map(String::from)
        );
        assert_eq!(plan["diff"]["changedPageCount"], 3);
        assert_eq!(
            plan["diff"]["changedPages"][0],
            json!({"page": 1, "before": "1", "after": "i"})
        );
        assert_eq!(plan["proposed"]["summary"]["firstLabel"], "i");
        assert!(plan["proposed"].get("viewerState").is_none());
        assert_eq!(plan["currentViewerState"]["displayMode"], "physical-pages");
        let error = preview(&labels, &Map::new(), "page_labels.preview").unwrap_err();
        assert!(error.starts_with("page_labels.preview requires input.ranges"));
    }

    #[test]
    fn explicit_labels_derive_ranges_and_sparse_updates_stay_literal() {
        let current = default_ranges(6);
        let labels = Labels {
            ranges: &current,
            total: 6,
            dirty: false,
        };
        let all = object(json!({"labels": ["Cover", "i", "ii", "1", "2", "3"]}));
        let (next, plan) = preview(&labels, &all, "page_labels.preview").unwrap();
        assert_eq!(plan["inputMode"], "labels");
        assert_eq!(next.len(), 3);
        assert_eq!(
            labels_after(&next, 6),
            ["Cover", "i", "ii", "1", "2", "3"].map(String::from)
        );
        let (sparse_next, _) = write(
            &labels,
            "page_labels.set_labels",
            &object(json!({"updates": [{"page": 2, "label": "2"}, {"page": 4, "label": "A-4"}]})),
        )
        .unwrap();
        assert_eq!(
            labels_after(&sparse_next, 6),
            ["1", "2", "3", "A-4", "5", "6"].map(String::from)
        );
        let (single, _) = write(
            &labels,
            "page_labels.set_labels",
            &object(json!({"page": 1, "label": "Title"})),
        )
        .unwrap();
        assert_eq!(
            labels_after(&single, 3),
            ["Title", "2", "3"].map(String::from)
        );
    }

    #[test]
    fn labels_for_some_pages_are_the_same_as_one_replacement_after_another() {
        let mut seed = 7u32;
        let mut below = |limit: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) % limit
        };
        for case in 0..2_000 {
            let total = 1 + below(12);
            let ranges: Vec<_> = (0..below(5))
                .map(|_| {
                    let style = [None, Some("D"), Some("r"), Some("A")][below(4) as usize];
                    let start = match style {
                        Some(_) => u64::from(1 + below(4)),
                        None => 1,
                    };
                    let prefix = ["", "1", "A-"][below(3) as usize];
                    range(1 + below(total), style, prefix, start)
                })
                .collect();
            // Page 0 and pages past the end, neighbours, and pages named twice.
            let updates: Vec<_> = (0..below(10))
                .map(|_| {
                    let label = ["", "1", "2", "3", "A-1", "ii", "Cover"][below(7) as usize];
                    (below(total + 3), label.to_owned())
                })
                .collect();
            let current = metadata::normalize(&ranges, total);
            let mut edits: Vec<(u32, u32, LabelRange)> = Vec::new();
            for (page, label) in &updates {
                if !(1..=total).contains(page) {
                    continue;
                }
                let literal = range(*page, None, label, 1);
                if let Some(edit) = edits.iter_mut().find(|edit| edit.0 == *page) {
                    edit.2 = literal;
                } else if !segment(&range_for(&current, *page)).matches(
                    *page as usize,
                    label,
                    false,
                ) {
                    edits.push((*page, *page, literal));
                }
            }
            let next = sparse(
                total,
                &ranges,
                updates.iter().map(|(p, l)| (f64::from(*p), l.clone())),
            );
            assert_eq!(
                next,
                replace_many(total, &current, &edits),
                "case {case}: {total} pages, {current:?}, {updates:?}"
            );
        }
    }

    #[test]
    fn labels_for_many_pages_order_the_ranges_once() {
        let total = 2_500;
        let current = default_ranges(total);
        let updates = (1..=2_000).map(|page| (f64::from(page), format!("p{page}")));
        let before = metadata::NORMALIZED.get();
        let next = sparse(total, &current, updates);
        assert!(metadata::NORMALIZED.get() - before <= 2);
        assert_eq!(next.len(), 2_001);
        assert_eq!(full(&range_for(&next, 2_000), 2_000), "p2000");
        assert_eq!(full(&range_for(&next, 2_001), 2_001), "2001");
    }

    #[test]
    fn range_writes_validate_their_pages_and_clear_restores_the_ordinals() {
        let current = default_ranges(8);
        let labels = Labels {
            ranges: &current,
            total: 8,
            dirty: true,
        };
        let (next, _) = write(
            &labels,
            "page_labels.apply_range",
            &object(json!({"startPage": 3, "endPage": 4, "style": "A", "prefix": "App-"})),
        )
        .unwrap();
        assert_eq!(
            labels_after(&next, 8)[1..5],
            ["2", "App-A", "App-B", "5"].map(String::from)
        );
        assert_eq!(
            parse(
                "page_labels.apply_range",
                &object(json!({"startPage": 4, "endPage": 2})),
                8
            )
            .unwrap_err(),
            "page_labels.apply_range endPage must be greater than or equal to startPage."
        );
        assert_eq!(
            parse("page_labels.set_ranges", &object(json!({})), 8).unwrap_err(),
            "page_labels.set_ranges requires input.ranges."
        );
        let (ranges, _) = write(&labels, "page_labels.set_ranges",
            &object(json!({"ranges": [{"startPage": 1, "label": "Front"}, {"startPage": 2, "style": "D"}]}))).unwrap();
        assert_eq!(
            labels_after(&ranges, 3),
            ["Front", "1", "2"].map(String::from)
        );
        let changed = Labels {
            ranges: &ranges,
            total: 8,
            dirty: true,
        };
        let (cleared, _) = write(&changed, "page_labels.clear", &Map::new()).unwrap();
        assert_eq!(cleared, default_ranges(8));
        let read = read(&cleared, 8, true);
        assert_eq!(read["isDefault"], true);
        assert_eq!(read["dirty"], true);
    }

    #[test]
    fn a_large_document_diffs_by_range_formula() {
        let current = default_ranges(5000);
        let labels = Labels {
            ranges: &current,
            total: 5000,
            dirty: false,
        };
        let input = object(json!({"ranges": [{"startPage": 1, "style": "D", "startNumber": 3}]}));
        let (_, plan) = preview(&labels, &input, "page_labels.preview").unwrap();
        assert_eq!(plan["diff"]["changedPageCount"], 5000);
        assert_eq!(plan["diff"]["changedPages"].as_array().unwrap().len(), 50);
        assert_eq!(plan["diff"]["changedPages"][0]["after"], "3");
    }
}
