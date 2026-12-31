//! The page-label plans and writes of `createDocumentAgentPageLabels.ts` (M23): proposals from
//! ranges, inclusive segments or explicit labels, with the changed-page diff, over the ranges the
//! document's metadata holds. Pure: the caller commits the next ranges as one undoable edit.
use super::{PageLabels, Segment};
use crate::history::metadata::{self, LabelRange};
use serde_json::{Map, Value, json};

const MAX_DIFF_SAMPLES: usize = 50;
/// `PAGE_LABEL_SMALL_COMPATIBILITY_MAX_PAGES`.
const SMALL: usize = 200;

fn number(input: &Map<String, Value>, keys: &[&str]) -> Result<Option<f64>, String> {
    let mut value = None;
    for key in keys {
        if let Some(raw) = input.get(*key) {
            let n = raw
                .as_f64()
                .ok_or_else(|| format!("{key} must be a number."))?;
            if value.is_some_and(|old| old != n) {
                return Err(format!("{key} conflicts with {}.", keys[0]));
            }
            value = Some(n);
        }
    }
    Ok(value)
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
    if page.fract() != 0.0 {
        return Err(format!("{id} page must be a positive whole number."));
    }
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
    ranges
        .iter()
        .rev()
        .find(|r| r.start_page <= page)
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

fn start_number(input: &Map<String, Value>, style: Option<&str>) -> Result<u64, String> {
    let start = number(input, &["startNumber", "number"])?.unwrap_or(1.);
    let max = metadata::max_start_number(style);
    if start.fract() != 0. || !(1.0..=max as f64).contains(&start) {
        return Err(format!(
            "startNumber must be a whole number from 1 to {max}."
        ));
    }
    Ok(start as u64)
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
        number(input, &["startPage", "page", "pageNumber"])?,
        total,
        id,
    )?;
    let prefix = if bare_literal {
        literal.unwrap_or_default()
    } else {
        raw_string(input, "prefix").unwrap_or_default()
    };
    Ok(range(start, style, prefix, start_number(input, style)?))
}

fn ranges_input(ranges: &[Value], total: u32, id: &str) -> Result<Vec<LabelRange>, String> {
    let mut ranges = ranges
        .iter()
        .map(|r| {
            range_input(
                r.as_object().ok_or("Expected a page label range.")?,
                total,
                id,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    ranges.sort_unstable_by_key(|r| r.start_page);
    if ranges
        .windows(2)
        .any(|pair| pair[0].start_page == pair[1].start_page)
    {
        return Err(format!("{id} ranges must start on distinct pages."));
    }
    Ok(ranges)
}

fn end_input(input: &Map<String, Value>, start: u32, total: u32, id: &str) -> Result<u32, String> {
    let end = page_number(
        number(input, &["endPage", "toPage", "lastPage"])?.or(Some(f64::from(start))),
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

/// `applySparsePageLabelUpdates`: a page whose text an update changes becomes a one-page literal.
fn sparse(
    total: u32,
    ranges: &[LabelRange],
    updates: impl IntoIterator<Item = (u32, String)>,
) -> Vec<LabelRange> {
    let current = metadata::normalize(ranges, total);
    let edits: Vec<_> = updates
        .into_iter()
        .filter_map(|(page, label)| {
            let owner = range_for(&current, page);
            (!segment(&owner).matches(page as usize, &label, false))
                .then(|| (page, page, range(page, None, &label, 1)))
        })
        .collect();
    replace_many(total, &current, &edits)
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

fn page_update(input: &Map<String, Value>, total: u32, id: &str) -> Result<(u32, String), String> {
    let page = page_number(number(input, &["page", "pageNumber"])?, total, id)?;
    let label = raw_string(input, "label")
        .ok_or_else(|| format!("{id} requires a label for page {page}."))?;
    Ok((page, label.to_owned()))
}

/// Collect all explicit sources before changing any label. Equal assignments are idempotent.
fn assignments(
    input: &Map<String, Value>,
    total: u32,
    id: &str,
) -> Result<Vec<(u32, String)>, String> {
    require_pages(total, id)?;
    let mut values = Vec::new();
    let array_origin = id != "page_labels.set_labels"
        && input.contains_key("labels")
        && !input.contains_key("label");
    let single = input.contains_key("label")
        || input.contains_key("pageNumber")
        || (input.contains_key("page") && !array_origin);
    if let Some(Value::Array(labels)) = input.get("labels") {
        // Older plans also used page as the array origin when there was no single label.
        let start = if array_origin {
            number(input, &["startPage", "page"])?
        } else {
            number(input, &["startPage"])?
        };
        let start = page_number(start.or(Some(1.)), total, id)?;
        if labels.len() > (total - start + 1) as usize {
            return Err(format!("{id} labels extend past the document."));
        }
        for (index, label) in labels.iter().enumerate() {
            values.push((
                start + index as u32,
                label
                    .as_str()
                    .ok_or("Expected a page label string.")?
                    .to_owned(),
            ));
        }
    }
    if let Some(Value::Array(updates)) = input.get("updates") {
        for update in updates {
            values.push(page_update(
                update.as_object().ok_or("Expected a page label update.")?,
                total,
                id,
            )?);
        }
    }
    if single || (!input.contains_key("labels") && !input.contains_key("updates")) {
        values.push(page_update(input, total, id)?);
    }
    values.sort_by_key(|(page, _)| *page);
    values.dedup();
    if let Some(pair) = values.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        return Err(format!(
            "{id} has conflicting labels for page {}.",
            pair[0].0
        ));
    }
    Ok(values)
}

fn explicit(
    input: &Map<String, Value>,
    total: u32,
    current: &[LabelRange],
    id: &str,
) -> Result<Vec<LabelRange>, String> {
    let values = assignments(input, total, id)?;
    if input
        .get("labels")
        .and_then(Value::as_array)
        .is_some_and(|labels| labels.len() == total as usize)
    {
        let labels: Vec<_> = values.into_iter().map(|(_, label)| label).collect();
        return Ok(derive(&labels, total));
    }
    Ok(sparse(total, current, values))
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
    let explicit_mode = ["labels", "updates", "label", "page", "pageNumber"]
        .iter()
        .any(|key| input.contains_key(*key));
    match (input.get("ranges"), input.get("segments"), explicit_mode) {
        (Some(Value::Array(ranges)), None, false) => {
            let ranges = ranges_input(ranges, total, id)?;
            Ok(("ranges", metadata::normalize(&ranges, total)))
        }
        (None, Some(Value::Array(segments)), false) => {
            let mut edits = segments
                .iter()
                .filter_map(Value::as_object)
                .map(|s| {
                    let replacement = range_input(s, total, id)?;
                    let end = end_input(s, replacement.start_page, total, id)?;
                    Ok((replacement.start_page, end, replacement))
                })
                .collect::<Result<Vec<_>, String>>()?;
            edits.sort_unstable_by_key(|edit| edit.0);
            if edits.windows(2).any(|pair| pair[0].1 >= pair[1].0) {
                return Err(format!("{id} segments must not overlap."));
            }
            let ranges = base(input, total, current);
            Ok(("segments", replace_many(total, &ranges, &edits)))
        }
        (None, None, true) => Ok((
            "labels",
            explicit(input, total, &base(input, total, current), id)?,
        )),
        (None, None, false) => Err(format!(
            "{id} requires input.ranges, input.segments, input.labels, input.updates, or input.label."
        )),
        _ => Err(format!("{id} requires exactly one page-label plan mode.")),
    }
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
    let mut plan = json!({
        "inputMode": mode,
        "ranges": proposed["ranges"],
        "diff": diff(total, &current, &next, small),
        "issues": proposed["issues"],
        "proposed": proposed,
        "currentViewerState": current_view["viewerState"],
    });
    if input
        .get("ranges")
        .and_then(Value::as_array)
        .is_some_and(|r| r.len() > next.len())
    {
        plan["normalization"] =
            "Merged continuous ranges. All requested folios are preserved.".into();
    }
    Ok((next, plan))
}

/// The parse step a write runs before its dry run.
pub fn parse(id: &str, input: &Map<String, Value>, total: u32) -> Result<(), String> {
    match id {
        "page_labels.set_ranges" => {
            let Some(Value::Array(ranges)) = input.get("ranges") else {
                return Err(format!("{id} requires input.ranges."));
            };
            ranges_input(ranges, total, id)?;
        }
        "page_labels.apply_range" => {
            apply_range(input, total, &[], id)?;
        }
        "page_labels.set_labels" => {
            assignments(input, total, id)?;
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
        number(input, &["startPage", "page", "pageNumber"])?,
        total,
        id,
    )?;
    let end = end_input(input, start, total, id)?;
    let style = style_input(style_value(input));
    let replacement = range(
        start,
        style,
        raw_string(input, "prefix").unwrap_or_default(),
        start_number(input, style)?,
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
            let ranges = ranges_input(ranges, total, id)?;
            metadata::normalize(&ranges, total)
        }
        "page_labels.apply_range" => apply_range(input, total, &current, id)?,
        "page_labels.set_labels" => explicit(input, total, &current, id)?,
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
    fn disjoint_and_equal_assignments_agree_across_label_routes() {
        let current = default_ranges(5);
        let labels = Labels {
            ranges: &current,
            total: 5,
            dirty: false,
        };
        let input = object(
            json!({"labels":["Cover","ii"],"updates":[{"page":2,"label":"ii"},{"page":4,"label":"D"}],"page":5,"label":"End"}),
        );
        for id in ["page_labels.set_labels", "page_labels.apply_plan"] {
            parse(id, &input, 5).unwrap();
            let (next, _) = write(&labels, id, &input).unwrap();
            assert_eq!(labels_after(&next, 5), ["Cover", "ii", "3", "D", "End"]);
        }
        let (next, _) = preview(&labels, &input, "page_labels.preview").unwrap();
        assert_eq!(labels_after(&next, 5), ["Cover", "ii", "3", "D", "End"]);
        let offset = object(json!({"startPage":3,"labels":["iii"],"pageNumber":1,"label":"Title"}));
        let (next, _) = preview(&labels, &offset, "page_labels.preview").unwrap();
        assert_eq!(labels_after(&next, 5), ["Title", "2", "iii", "4", "5"]);
    }

    #[test]
    fn conflicting_assignments_name_the_page_before_any_change() {
        let current = default_ranges(3);
        let labels = Labels {
            ranges: &current,
            total: 3,
            dirty: false,
        };
        let before = read(&current, 3, false);
        for input in [
            json!({"labels":["A","B"],"page":2,"label":"C"}),
            json!({"labels":["A","B","C"],"updates":[{"page":2,"label":"X"}]}),
            json!({"updates":[{"page":2,"label":"B"},{"pageNumber":2,"label":"X"}]}),
        ] {
            let input = object(input);
            for error in [
                parse("page_labels.set_labels", &input, 3).unwrap_err(),
                write(&labels, "page_labels.set_labels", &input).unwrap_err(),
                write(&labels, "page_labels.apply_plan", &input).unwrap_err(),
                preview(&labels, &input, "page_labels.preview").unwrap_err(),
            ] {
                assert!(error.contains("page 2"), "{error}");
            }
            assert_eq!(read(labels.ranges, 3, labels.dirty), before);
        }
    }

    #[test]
    fn invalid_labels_never_replace_the_current_numbering() {
        let current = default_ranges(4);
        let labels = Labels {
            ranges: &current,
            total: 4,
            dirty: false,
        };
        let before = read(&current, 4, false);
        for (id, input) in [
            (
                "page_labels.apply_plan",
                json!({"ranges":[{"startPage":1}],"segments":[{"startPage":2}]}),
            ),
            (
                "page_labels.apply_plan",
                json!({"labels":["a"],"updates":[{"page":1,"label":"b"}]}),
            ),
            ("page_labels.set_labels", json!({"page":2})),
            ("page_labels.set_labels", json!({"updates":[{"page":2}]})),
            ("page_labels.apply_plan", json!({"updates":[{"page":2}]})),
            (
                "page_labels.apply_plan",
                json!({"segments":[{"startPage":1,"endPage":2},{"startPage":2}]}),
            ),
            (
                "page_labels.set_ranges",
                json!({"ranges":[{"startPage":1},{"startPage":1}]}),
            ),
            (
                "page_labels.apply_range",
                json!({"startPage":1,"startNumber":0}),
            ),
            (
                "page_labels.apply_range",
                json!({"startPage":1,"startNumber":1.5}),
            ),
            (
                "page_labels.apply_range",
                json!({"startPage":1,"style":"R","startNumber":4000}),
            ),
            ("page_labels.apply_range", json!({"startPage":1,"page":2})),
            (
                "page_labels.apply_range",
                json!({"startPage":1,"endPage":2,"toPage":3}),
            ),
            ("page_labels.apply_range", json!({"startPage":1.5})),
            (
                "page_labels.apply_range",
                json!({"startPage":1,"endPage":2.5}),
            ),
        ] {
            let result = write(&labels, id, &object(input.clone()));
            assert!(result.is_err(), "{id} {input}");
            assert_eq!(read(labels.ranges, labels.total, labels.dirty), before);
        }
        let (next, _) = write(
            &labels,
            "page_labels.set_labels",
            &object(json!({"updates":[{"page":2,"label":""}]})),
        )
        .unwrap();
        assert_eq!(labels_after(&next, 4), ["1", "", "3", "4"]);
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
