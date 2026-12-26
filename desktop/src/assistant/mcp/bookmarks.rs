//! The bookmark reads, plans and writes of `createDocumentAgentBookmarks.ts`, over the outline the
//! document's metadata holds: the catalog's own entries (`IPdfBookmarkEntry`), so an entry the plan
//! does not touch keeps its destination, action and name. Pure: the caller reads the outline and
//! commits the result as one undoable metadata edit on the UI thread, in the step that checked it.
use super::input::{
    boolean, has, js_number, nullable_string, number, number_array, page_number, raw_string,
    require_pages,
};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

const MAX_ISSUE_COUNT: usize = 50;
const MAX_DIFF_SAMPLE_COUNT: usize = 50;
const MAX_STYLE_TARGET_PATHS: usize = 200;
const MIN_CHILDREN_SHARING_PARENT_DESTINATION: usize = 2;

type Path = Vec<usize>;

/// The outline a request reads or edits.
pub struct Outline<'a> {
    pub items: &'a [Value],
    pub total: u64,
    pub dirty: bool,
    /// `t('bookmarks.untitled')`.
    pub untitled: &'a str,
}

/// A write's next outline (`None`: nothing changes) and the fields its answer adds.
pub struct Write {
    pub next: Option<Vec<Value>>,
    pub extra: Map<String, Value>,
}

fn kids(entry: &Value) -> &[Value] {
    entry["items"].as_array().map_or(&[], Vec::as_slice)
}

fn kids_mut(entry: &mut Value) -> &mut Vec<Value> {
    if !entry["items"].is_array() {
        entry["items"] = json!([]);
    }
    entry["items"].as_array_mut().expect("items")
}

fn page_index(entry: &Value) -> Option<u64> {
    entry["pageIndex"].as_u64()
}

fn named(entry: &Value) -> Option<&str> {
    entry["namedDest"].as_str().filter(|s| !s.is_empty())
}

fn clamp_ratio(value: f64) -> f64 {
    value.clamp(0.0, 1.0)
}

/// `normalizeBookmarkPageYRatioValue`.
fn ratio_value(entry: &Value) -> Value {
    match (page_index(entry), entry["pageYRatio"].as_f64()) {
        (Some(_), Some(ratio)) if ratio.is_finite() => json!(clamp_ratio(ratio)),
        _ => Value::Null,
    }
}

fn push_issue(issues: &mut Vec<Value>, issue: Value) {
    if issue["severity"] == "error" || issues.len() < MAX_ISSUE_COUNT {
        issues.push(issue);
    }
}

/// `normalizeBookmarkPageIndex`.
fn page_index_input(
    input: &Map<String, Value>,
    total: u64,
    id: &str,
) -> Result<Option<u64>, String> {
    if let Some(page) = number(input, "page").or_else(|| number(input, "pageNumber")) {
        return Ok(Some(page_number(Some(page), total, id)? - 1));
    }
    let Some(index) = number(input, "pageIndex") else {
        return Ok(None);
    };
    let index = index.trunc();
    if index < 0.0 || index >= require_pages(total, id)? as f64 {
        return Err(format!(
            "{id} pageIndex {} is outside the document.",
            js_number(index)
        ));
    }
    Ok(Some(index as u64))
}

fn raw_ratio(input: &Map<String, Value>) -> Option<&Value> {
    ["pageYRatio", "yRatio", "pageAnchorRatio"]
        .into_iter()
        .find_map(|key| input.get(key))
}

/// `normalizeBookmarkPageYRatioInput`.
fn ratio_input(input: &Map<String, Value>, index: Option<u64>, id: &str) -> Result<Value, String> {
    if index.is_none() {
        return Ok(Value::Null);
    }
    match raw_ratio(input) {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(value) => match value.as_f64().filter(|v| v.is_finite()) {
            Some(ratio) => Ok(json!(clamp_ratio(ratio))),
            None => Err(format!(
                "{id} pageYRatio must be a finite number from 0 to 1 or null."
            )),
        },
    }
}

/// `normalizeBookmarkColor`: a lowercase six-digit hex colour, black being the default (null).
pub fn color(value: Option<&str>) -> Value {
    value
        .and_then(crate::shell::settings::normalize_hex_rgb_opt)
        .filter(|color| color != "#000000")
        .map_or(Value::Null, Value::String)
}

fn nullable_color(input: &Map<String, Value>, key: &str) -> Value {
    match nullable_string(input, key) {
        Some(Some(value)) => color(Some(&value)),
        _ => Value::Null,
    }
}

fn trimmed_named(input: &Map<String, Value>) -> Value {
    raw_string(input, "namedDest")
        .or_else(|| raw_string(input, "dest"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or(Value::Null, Into::into)
}

/// `normalizeBookmarkEntry`.
fn entry(input: &Map<String, Value>, outline: &Outline, id: &str) -> Result<Value, String> {
    let title = raw_string(input, "title")
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(outline.untitled);
    let index = page_index_input(input, outline.total, id)?;
    let raw_items = match input.get("items") {
        Some(Value::Array(items)) => Some(items),
        _ => input.get("children").and_then(Value::as_array),
    };
    let items = raw_items
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .map(|item| entry(item, outline, id))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "title": title,
        "pageIndex": index,
        "pageYRatio": ratio_input(input, index, id)?,
        "namedDest": trimmed_named(input),
        "bold": boolean(input, "bold").unwrap_or(false),
        "italic": boolean(input, "italic").unwrap_or(false),
        "color": nullable_color(input, "color"),
        "items": items,
    }))
}

/// `normalizeFlatBookmarkDepth`.
fn flat_depth(input: &Map<String, Value>) -> usize {
    if let Some(depth) = number(input, "depth") {
        return depth.trunc().max(0.0) as usize;
    }
    number(input, "level").map_or(0, |level| (level.trunc() - 1.0).max(0.0) as usize)
}

/// `buildBookmarkTreeFromFlatEntries`.
fn from_flat(
    entries: &[&Map<String, Value>],
    outline: &Outline,
    id: &str,
) -> Result<(Vec<Value>, Vec<Value>), String> {
    // Paths into `roots`, one per open depth.
    let mut roots: Vec<Value> = Vec::new();
    let mut stack: Vec<Path> = Vec::new();
    let mut issues = Vec::new();
    for (index, input) in entries.iter().enumerate() {
        let depth = flat_depth(input);
        let bookmark = entry(input, outline, id)?;
        let parent = depth.checked_sub(1).and_then(|d| stack.get(d).cloned());
        match (depth, parent) {
            (0, _) | (_, None) => {
                if depth > 0 {
                    let page = page_index(&bookmark).map(|p| p + 1);
                    push_issue(
                        &mut issues,
                        json!({"severity": "warning", "code": "flat_bookmark_missing_parent",
                            "message": format!("Flat bookmark \"{}\" at entry {} has depth {depth} without a parent; it was promoted to the root level.",
                                bookmark["title"].as_str().unwrap_or_default(), index + 1),
                            "page": page}),
                    );
                }
                roots.push(bookmark);
                stack = vec![vec![roots.len() - 1]];
            }
            (_, Some(parent_path)) => {
                let list = list_at_mut(&mut roots, &parent_path).expect("open parent");
                list.push(bookmark);
                let mut path = parent_path;
                path.push(list.len() - 1);
                stack.truncate(depth);
                stack.push(path);
            }
        }
    }
    Ok((roots, issues))
}

/// The children of the entry at `path`, or the top level for an empty path.
fn list_at_mut<'a>(items: &'a mut Vec<Value>, path: &[usize]) -> Option<&'a mut Vec<Value>> {
    let mut list = items;
    for &index in path {
        list = kids_mut(list.get_mut(index)?);
    }
    Some(list)
}

fn list_at<'a>(items: &'a [Value], path: &[usize]) -> Option<&'a [Value]> {
    let mut list = items;
    for &index in path {
        list = kids(list.get(index)?);
    }
    Some(list)
}

/// `normalizeBookmarkTreeInput`.
fn tree_input(
    input: &Map<String, Value>,
    outline: &Outline,
    id: &str,
) -> Result<(&'static str, Vec<Value>, Vec<Value>), String> {
    let first = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| input.get(*key).filter(|v| !v.is_null()))
            .and_then(Value::as_array)
    };
    // `??` takes the first present value even when it is not an array.
    let present = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| input.get(*key).filter(|v| !v.is_null()))
    };
    if present(&["bookmarks", "items", "tree"]).is_some_and(Value::is_array) {
        let items = first(&["bookmarks", "items", "tree"])
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
            .map(|item| entry(item, outline, id))
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(("nested", items, Vec::new()));
    }
    if present(&["entries", "flat", "outline"]).is_some_and(Value::is_array) {
        let entries: Vec<&Map<String, Value>> = first(&["entries", "flat", "outline"])
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
            .collect();
        let (items, issues) = from_flat(&entries, outline, id)?;
        return Ok(("flat", items, issues));
    }
    Err(format!(
        "{id} requires input.bookmarks, input.items, input.tree, input.entries, input.flat, or input.outline."
    ))
}

fn base_entry(entry: &Value, path: &[usize]) -> Map<String, Value> {
    let index = page_index(entry);
    let mut out = Map::new();
    out.insert("path".into(), json!(path));
    out.insert("depth".into(), (path.len() - 1).into());
    out.insert(
        "title".into(),
        entry["title"].as_str().unwrap_or_default().into(),
    );
    out.insert("pageIndex".into(), json!(index));
    out.insert("pageNumber".into(), json!(index.map(|p| p + 1)));
    out.insert("pageYRatio".into(), ratio_value(entry));
    out.insert("namedDest".into(), entry["namedDest"].clone());
    out.insert(
        "bold".into(),
        entry["bold"].as_bool().unwrap_or(false).into(),
    );
    out.insert(
        "italic".into(),
        entry["italic"].as_bool().unwrap_or(false).into(),
    );
    out.insert("color".into(), entry["color"].clone());
    out
}

fn nested(entry: &Value, path: &mut Path) -> Value {
    let mut out = base_entry(entry, path);
    let items = kids(entry)
        .iter()
        .enumerate()
        .map(|(index, child)| {
            path.push(index);
            let value = nested(child, path);
            path.pop();
            value
        })
        .collect::<Vec<_>>();
    out.insert("items".into(), items.into());
    Value::Object(out)
}

/// `flattenBookmarks`.
fn flatten(items: &[Value], base: &[usize]) -> Vec<Value> {
    fn visit(items: &[Value], path: &mut Path, out: &mut Vec<Value>) {
        for (index, entry) in items.iter().enumerate() {
            path.push(index);
            let mut flat = base_entry(entry, path);
            flat.insert("childCount".into(), kids(entry).len().into());
            out.push(Value::Object(flat));
            visit(kids(entry), path, out);
            path.pop();
        }
    }
    let mut out = Vec::new();
    visit(items, &mut base.to_vec(), &mut out);
    out
}

fn ratio_key(entry: &Value) -> String {
    let ratio = entry["pageYRatio"]
        .as_f64()
        .filter(|r| r.is_finite())
        .map_or(0.0, clamp_ratio);
    // `Number(normalized.toFixed(6))` as JavaScript prints it.
    let rounded = (ratio * 1e6).round() / 1e6;
    js_number(rounded)
}

/// `getBookmarkDestinationKey`.
fn destination_key(entry: &Value) -> Option<String> {
    if let Some(name) = named(entry) {
        return Some(format!("named:{name}"));
    }
    page_index(entry).map(|index| format!("page:{index}:{}", ratio_key(entry)))
}

/// `createBookmarkIssues`.
fn issues(items: &[Value], flat: &[Value]) -> Vec<Value> {
    let mut issues = Vec::new();
    for entry in flat {
        if entry["pageIndex"].is_null() && named(entry).is_none() {
            push_issue(
                &mut issues,
                json!({"severity": "warning", "code": "bookmark_without_destination",
                    "message": format!("Bookmark \"{}\" has no page or named destination.", entry["title"].as_str().unwrap_or_default()),
                    "path": entry["path"]}),
            );
        }
    }
    let mut previous: Option<u64> = None;
    for entry in flat {
        let Some(page) = entry["pageNumber"].as_u64() else {
            continue;
        };
        if let Some(before) = previous
            && page < before
        {
            push_issue(
                &mut issues,
                json!({"severity": "info", "code": "bookmark_page_order_decreases",
                    "message": format!("Bookmark \"{}\" points to page {page}, before the previous bookmark page {before}.", entry["title"].as_str().unwrap_or_default()),
                    "page": page, "path": entry["path"]}),
            );
        }
        previous = Some(page);
    }
    fn siblings(items: &[Value], path: &mut Path, issues: &mut Vec<Value>) {
        let key = |entry: &Value| {
            entry["title"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_lowercase()
        };
        let mut counts: HashMap<String, usize> = HashMap::new();
        for entry in items {
            *counts.entry(key(entry)).or_default() += 1;
        }
        for (index, entry) in items.iter().enumerate() {
            path.push(index);
            if counts[&key(entry)] > 1 {
                push_issue(
                    issues,
                    json!({"severity": "info", "code": "duplicate_sibling_bookmark_title",
                        "message": format!("Sibling bookmark title \"{}\" appears more than once.", entry["title"].as_str().unwrap_or_default()),
                        "path": path}),
                );
            }
            siblings(kids(entry), path, issues);
            path.pop();
        }
    }
    siblings(items, &mut Vec::new(), &mut issues);
    fn shared(items: &[Value], path: &mut Path, issues: &mut Vec<Value>) {
        for (index, parent) in items.iter().enumerate() {
            path.push(index);
            if let Some(key) = destination_key(parent) {
                let count = kids(parent)
                    .iter()
                    .filter(|child| destination_key(child).as_deref() == Some(&key))
                    .count();
                if count >= MIN_CHILDREN_SHARING_PARENT_DESTINATION {
                    push_issue(
                        issues,
                        json!({"severity": "error", "code": "bookmark_children_share_parent_destination",
                            "message": format!("{count} child bookmarks under \"{}\" point to the same destination as their parent. Locate each child heading with document.search/read_pages/capture_page_image and provide a distinct page or pageYRatio anchor, or omit those child bookmarks.", parent["title"].as_str().unwrap_or_default()),
                            "page": page_index(parent).map(|p| p + 1), "path": path}),
                    );
                }
            }
            shared(kids(parent), path, issues);
            path.pop();
        }
    }
    shared(items, &mut Vec::new(), &mut issues);
    issues
}

/// `createAgentBookmarkSnapshot`, without the revision.
pub fn snapshot(items: &[Value], dirty: bool) -> Map<String, Value> {
    let flat = flatten(items, &[]);
    let pages: Vec<u64> = flat
        .iter()
        .filter_map(|e| e["pageNumber"].as_u64())
        .collect();
    let summary = json!({
        "rootCount": items.len(),
        "totalCount": flat.len(),
        "maxDepth": flat.iter().filter_map(|e| e["depth"].as_u64()).max().unwrap_or(0),
        "destinationlessCount": flat.iter().filter(|e| e["pageIndex"].is_null() && named(e).is_none()).count(),
        "namedDestinationCount": flat.iter().filter(|e| named(e).is_some()).count(),
        "anchoredPageDestinationCount": flat.iter().filter(|e| !e["pageIndex"].is_null()
            && e["pageYRatio"].as_f64().is_some_and(|r| r > 0.0)).count(),
        "firstPageNumber": pages.iter().min(),
        "lastPageNumber": pages.iter().max(),
    });
    let mut out = Map::new();
    out.insert("count".into(), items.len().into());
    out.insert("dirty".into(), dirty.into());
    out.insert("summary".into(), summary);
    out.insert("issues".into(), issues(items, &flat).into());
    out.insert(
        "bookmarks".into(),
        items
            .iter()
            .enumerate()
            .map(|(index, entry)| nested(entry, &mut vec![index]))
            .collect::<Vec<_>>()
            .into(),
    );
    out.insert("flat".into(), flat.into());
    out
}

/// The bookmarks' revision (`getBookmarksRevision`): it changes whenever the outline does, so a path
/// read from one outline is never applied to another.
pub fn revision(items: &[Value]) -> u64 {
    // FNV-1a over the canonical JSON, kept within JavaScript's safe integers.
    let text = serde_json::to_string(items).unwrap_or_default();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash & ((1 << 53) - 1)
}

/// `createAgentBookmarkSnapshot` with its revision: what `bookmarks.read` and a write answer.
pub fn read(outline: &Outline) -> Map<String, Value> {
    let mut out = snapshot(outline.items, outline.dirty);
    out.insert("revision".into(), revision(outline.items).into());
    out
}

fn comparable(entry: &Value) -> Value {
    json!([
        entry["title"],
        entry["pageIndex"],
        entry["pageYRatio"],
        entry["namedDest"],
        entry["bold"],
        entry["italic"],
        entry["color"],
        entry["childCount"]
    ])
}

fn path_key(entry: &Value) -> String {
    entry["path"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(".")
}

/// `createBookmarkDiff`.
fn diff(current: &[Value], proposed: &[Value]) -> Value {
    let current_by: HashMap<String, &Value> = current.iter().map(|e| (path_key(e), e)).collect();
    let proposed_by: HashSet<String> = proposed.iter().map(path_key).collect();
    let (mut added, mut removed, mut updated) = (Vec::new(), Vec::new(), Vec::new());
    let (mut added_count, mut removed_count, mut updated_count) = (0, 0, 0);
    for entry in proposed {
        match current_by.get(&path_key(entry)) {
            None => {
                added_count += 1;
                if added.len() < MAX_DIFF_SAMPLE_COUNT {
                    added.push(entry.clone());
                }
            }
            Some(before) if comparable(before) != comparable(entry) => {
                updated_count += 1;
                if updated.len() < MAX_DIFF_SAMPLE_COUNT {
                    updated.push(json!({"path": entry["path"], "before": before, "after": entry}));
                }
            }
            Some(_) => {}
        }
    }
    for entry in current {
        if !proposed_by.contains(&path_key(entry)) {
            removed_count += 1;
            if removed.len() < MAX_DIFF_SAMPLE_COUNT {
                removed.push(entry.clone());
            }
        }
    }
    json!({
        "wouldChange": added_count > 0 || removed_count > 0 || updated_count > 0,
        "currentCount": current.len(), "proposedCount": proposed.len(),
        "addedCount": added_count, "removedCount": removed_count, "updatedCount": updated_count,
        "added": added, "removed": removed, "updated": updated,
    })
}

fn destination(entry: &Value) -> Value {
    json!([page_index(entry), named(entry), ratio_value(entry)])
}

// A heading's children can distinguish two otherwise identical headings.
// No private fields from the proposal participate in matching or reach the writer.
fn target_tree(entry: &Value) -> Value {
    json!([
        destination(entry),
        kids(entry).iter().map(target_tree).collect::<Vec<_>>()
    ])
}

fn preserve_sources(proposed: &mut [Value], current: &[Value]) -> Result<(), String> {
    const TRUSTED_FIELDS: [&str; 4] = [
        "originalDestination",
        "originalNamedDest",
        "originalAction",
        "_outlineId",
    ];
    // Reserve unique own targets before using descendants to distinguish repeated headings.
    // A title without a destination cannot identify a moved action.
    fn key(entry: &Value, subtree: bool) -> String {
        let title = entry["title"].as_str().unwrap_or_default().trim();
        let target = if subtree {
            target_tree(entry)
        } else {
            destination(entry)
        };
        json!([title, target]).to_string()
    }
    fn index<'a>(items: &'a [Value], out: &mut HashMap<String, Vec<&'a Value>>) {
        for entry in items {
            for subtree in [false, true] {
                out.entry(key(entry, subtree)).or_default().push(entry);
            }
            index(kids(entry), out);
        }
    }
    struct Matches<'a> {
        unique: HashMap<String, &'a Value>,
        reserved: HashSet<*const Value>,
        counts: HashMap<String, usize>,
        used: HashSet<*const Value>,
    }
    fn apply(items: &mut [Value], siblings: &[Value], matches: &mut Matches) {
        let same_size = items.len() == siblings.len();
        // These siblings belong to an already matched parent. The same link can
        // occur under several parents without being ambiguous within this one.
        let unchanged_group = same_size && flatten(items, &[]) == flatten(siblings, &[]);
        for (position, item) in items.iter_mut().enumerate() {
            let own = key(item, false);
            let tree = key(item, true);
            let matched = matches
                .unique
                .get(&own)
                .or_else(|| matches.unique.get(&tree))
                .copied()
                .or_else(|| {
                    siblings.get(position).filter(|old| {
                        if matches.reserved.contains(&std::ptr::from_ref(*old))
                            || destination(old) != destination(item)
                        {
                            return false;
                        }
                        if old["title"] == item["title"] {
                            return unchanged_group || matches.counts.get(&own) == Some(&1);
                        }
                        // A rename at the same position needs an unchanged target
                        // and no competing proposal for the original subtree.
                        (same_size || !kids(item).is_empty())
                            && (page_index(item).is_some()
                                || named(item).is_some()
                                || !kids(item).is_empty())
                            && target_tree(old) == target_tree(item)
                            && !matches.counts.contains_key(&key(old, true))
                    })
                })
                .filter(|entry| matches.used.insert(std::ptr::from_ref(*entry)));
            if let Some(old) = matched {
                for field in TRUSTED_FIELDS {
                    if let Some(value) = old.get(field) {
                        item[field] = value.clone();
                    }
                }
            }
            apply(kids_mut(item), matched.map_or(&[], kids), matches);
        }
    }
    let mut originals = HashMap::new();
    index(current, &mut originals);
    let mut proposals = HashMap::new();
    index(proposed, &mut proposals);
    let counts: HashMap<_, _> = proposals
        .into_iter()
        .map(|(k, entries)| (k, entries.len()))
        .collect();
    let mut unique = HashMap::new();
    for (identity, entries) in &originals {
        let [old] = entries.as_slice() else { continue };
        if counts.get(identity) == Some(&1)
            && (page_index(old).is_some()
                || named(old).is_some()
                || (!kids(old).is_empty() && *identity == key(old, true)))
        {
            unique.insert(identity.clone(), *old);
        }
    }
    let reserved = unique
        .values()
        .map(|old| std::ptr::from_ref(*old))
        .collect();
    let mut matches = Matches {
        unique,
        reserved,
        counts,
        used: HashSet::new(),
    };
    apply(proposed, current, &mut matches);
    for (identity, entries) in originals {
        if matches.counts.contains_key(&identity)
            && entries.iter().any(|old| {
                !matches.used.contains(&std::ptr::from_ref(*old))
                    && TRUSTED_FIELDS.iter().any(|field| !old[*field].is_null())
            })
        {
            return Err(
                "Ambiguous bookmark replacement. Move or edit the existing bookmark separately."
                    .into(),
            );
        }
    }
    Ok(())
}

/// `createAgentBookmarkPlan` and the preview's revision: the proposal, its diff and its issues.
pub fn plan(
    outline: &Outline,
    input: &Map<String, Value>,
    id: &str,
) -> Result<(Vec<Value>, Value), String> {
    require_pages(outline.total, id)?;
    let (mode, mut proposed, mut found) = tree_input(input, outline, id)?;
    let current = snapshot(outline.items, outline.dirty);
    let next = snapshot(&proposed, outline.dirty);
    found.extend(next["issues"].as_array().cloned().unwrap_or_default());
    let diff = diff(
        current["flat"].as_array().map_or(&[], Vec::as_slice),
        next["flat"].as_array().map_or(&[], Vec::as_slice),
    );
    let plan = json!({
        "inputMode": mode, "bookmarks": proposed, "proposed": next, "diff": diff,
        "issues": found, "revision": revision(outline.items),
    });
    if plan["diff"]["wouldChange"] == false {
        return Ok((outline.items.to_vec(), plan));
    }
    preserve_sources(&mut proposed, outline.items)?;
    Ok((proposed, plan))
}

/// `assertAgentBookmarkRevision`.
fn check_revision(
    outline: &Outline,
    input: &Map<String, Value>,
    id: &str,
    required: bool,
) -> Result<(), String> {
    let current = revision(outline.items);
    match number(input, "revision") {
        None if required => Err(format!(
            "{id} requires input.revision from bookmarks.read or the previous bookmark write (current revision {current})."
        )),
        Some(expected) if expected != current as f64 => Err(format!(
            "{id} refused: the bookmarks changed since revision {} (now {current}). Read them again.",
            js_number(expected)
        )),
        _ => Ok(()),
    }
}

fn entry_at<'a>(mut items: &'a [Value], path: &[usize]) -> Option<&'a Value> {
    let (last, parents) = path.split_last()?;
    for &index in parents {
        items = kids(items.get(index)?);
    }
    items.get(*last)
}

type BlockingKey = (String, String, Option<u64>);

fn blocking_keys(items: &[Value]) -> Vec<(BlockingKey, Value)> {
    let flat = flatten(items, &[]);
    issues(items, &flat)
        .into_iter()
        .filter(|issue| issue["severity"] == "error")
        .map(|issue| {
            let code = issue["code"].as_str().unwrap_or_default().to_owned();
            let title = path_value(&issue["path"])
                .and_then(|path| entry_at(items, &path))
                .and_then(|entry| entry["title"].as_str())
                .unwrap_or_default()
                .trim()
                .to_owned();
            let page = issue["page"].as_u64();
            ((code, title, page), issue)
        })
        .collect()
}

/// `assertAgentBookmarkChangeIsAllowed`: a write never adds an unsafe destination cluster.
fn check_change(outline: &Outline, proposed: &[Value], id: &str) -> Result<(), String> {
    let mut known: HashMap<BlockingKey, usize> = HashMap::new();
    for (key, _) in blocking_keys(outline.items) {
        *known.entry(key).or_default() += 1;
    }
    for (key, issue) in blocking_keys(proposed) {
        match known.get_mut(&key) {
            Some(count) if *count > 0 => *count -= 1,
            _ => {
                return Err(format!(
                    "{id} refused to apply unsafe bookmark destinations: {}",
                    issue["message"].as_str().unwrap_or_default()
                ));
            }
        }
    }
    Ok(())
}

fn path_input(input: &Map<String, Value>, key: &str) -> Option<Path> {
    number_array(input, key).map(|path| {
        path.into_iter()
            .map(|i| i.trunc().max(0.0) as usize)
            .collect()
    })
}

fn path_value(value: &Value) -> Option<Path> {
    value
        .as_array()?
        .iter()
        .map(|v| {
            v.as_f64()
                .filter(|n| n.is_finite())
                .map(|n| n.trunc().max(0.0) as usize)
        })
        .collect()
}

/// `getBookmarkLocationAtPath`: the list holding the entry, and its index there.
fn location<'a>(
    items: &'a mut Vec<Value>,
    path: Option<&[usize]>,
    id: &str,
) -> Result<(&'a mut Vec<Value>, usize), String> {
    let path = path
        .filter(|p| !p.is_empty())
        .ok_or_else(|| format!("{id} requires input.path."))?;
    let (index, parent) = path.split_last().expect("non-empty");
    let missing = || format!("{id} bookmark path was not found.");
    let list = list_at_mut(items, parent).ok_or_else(missing)?;
    if *index >= list.len() {
        return Err(missing());
    }
    Ok((list, *index))
}

/// `getAgentBookmarkPathListInput`.
fn path_list(input: &Map<String, Value>, id: &str, allow_none: bool) -> Result<Vec<Path>, String> {
    if let Some(Value::Array(raw)) = input.get("paths") {
        let paths = raw
            .iter()
            .map(|raw| {
                path_value(raw).filter(|p| !p.is_empty()).ok_or_else(|| {
                    format!("{id} requires each input.paths item to be a non-empty path array.")
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if paths.is_empty() {
            return Err(format!("{id} requires at least one bookmark path."));
        }
        return Ok(paths);
    }
    let raw = input
        .get("bookmarks")
        .filter(|v| !v.is_null())
        .or_else(|| input.get("items"));
    if let Some(Value::Array(items)) = raw {
        let paths = items
            .iter()
            .map(|item| {
                item.as_object()
                    .and_then(|item| path_input(item, "path"))
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| {
                        format!("{id} requires each input.items item to include a non-empty path.")
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if paths.is_empty() {
            return Err(format!("{id} requires at least one bookmark path."));
        }
        return Ok(paths);
    }
    if let Some(path) = path_input(input, "path").filter(|p| !p.is_empty()) {
        return Ok(vec![path]);
    }
    if allow_none {
        return Ok(Vec::new());
    }
    Err(format!(
        "{id} requires input.paths, input.items with path, or input.path."
    ))
}

fn has_path_or_ancestor(path: &[usize], keys: &HashSet<Path>) -> bool {
    (0..=path.len()).any(|len| keys.contains(&path[..len].to_vec()))
}

fn sorted_unique(mut paths: Vec<Path>) -> Vec<Path> {
    paths.sort();
    paths.dedup();
    paths
}

fn remove_paths(items: &[Value], removed: &HashSet<Path>, prefix: &mut Path) -> Vec<Value> {
    let mut out = Vec::new();
    for (index, entry) in items.iter().enumerate() {
        prefix.push(index);
        if !removed.contains(prefix) {
            let mut kept = entry.clone();
            kept["items"] = remove_paths(kids(entry), removed, prefix).into();
            out.push(kept);
        }
        prefix.pop();
    }
    out
}

/// Bold, italic and colour, each `None` when a style update leaves it.
type Style = (Option<bool>, Option<bool>, Option<Value>);

/// `getAgentBookmarkStyleUpdate`: bold, italic and colour, each `None` when not given.
fn style_update(input: &Map<String, Value>, id: &str) -> Result<Style, String> {
    let color = if has(input, "color") {
        match nullable_string(input, "color") {
            None => {
                return Err(format!(
                    "{id} color must be a hex color such as #336699 or null."
                ));
            }
            Some(None) => Some(Value::Null),
            Some(Some(value)) => {
                let Some(normalized) = crate::shell::settings::normalize_hex_rgb_opt(&value) else {
                    return Err(format!(
                        "{id} color must be a hex color such as #336699 or null."
                    ));
                };
                Some(if normalized == "#000000" {
                    Value::Null
                } else {
                    Value::String(normalized)
                })
            }
        }
    } else {
        None
    };
    let flag = |key: &str| -> Result<Option<bool>, String> {
        if !has(input, key) {
            return Ok(None);
        }
        boolean(input, key)
            .map(Some)
            .ok_or_else(|| format!("{id} {key} must be a boolean."))
    };
    Ok((flag("bold")?, flag("italic")?, color))
}

/// `resolveAgentBookmarkStyleTargetPaths`.
fn style_targets(
    items: &mut Vec<Value>,
    input: &Map<String, Value>,
    id: &str,
) -> Result<Vec<Path>, String> {
    let explicit = path_list(input, id, true)?;
    for path in &explicit {
        location(items, Some(path), id)?;
    }
    let mut selected = explicit;
    if has(input, "range") {
        let range = input["range"].as_object();
        let from = range
            .and_then(|r| r.get("from"))
            .and_then(path_value)
            .filter(|p| !p.is_empty());
        let to = range
            .and_then(|r| r.get("to"))
            .and_then(path_value)
            .filter(|p| !p.is_empty());
        let (Some(from), Some(to)) = (from, to) else {
            return Err(format!("{id} range requires from and to bookmark paths."));
        };
        let parent = &from[..from.len() - 1];
        if parent != &to[..to.len() - 1] {
            return Err(format!(
                "{id} range endpoints must be siblings under the same parent."
            ));
        }
        let (a, b) = (*from.last().expect("path"), *to.last().expect("path"));
        let (start, end) = (a.min(b), a.max(b));
        let len = list_at(items, parent)
            .ok_or_else(|| format!("{id} bookmark path was not found."))?
            .len();
        if end >= len {
            let outside = if end == a { &from } else { &to };
            return Err(format!(
                "{id} range endpoint {} is outside its parent.",
                json!(outside)
            ));
        }
        selected.extend((start..=end).map(|index| {
            let mut path = parent.to_vec();
            path.push(index);
            path
        }));
    }
    let depth = number(input, "depth")
        .map(|d| d.trunc().max(0.0) as usize)
        .or_else(|| number(input, "level").map(|l| (l.trunc() - 1.0).max(0.0) as usize));
    if let Some(depth) = depth {
        let scope = path_input(input, "parentPath").unwrap_or_default();
        let scoped: Vec<Value> = if scope.is_empty() {
            items.clone()
        } else {
            let (list, index) = location(items, Some(&scope), id)?;
            kids(&list[index]).to_vec()
        };
        selected.extend(
            flatten(&scoped, &scope)
                .iter()
                .filter(|e| e["depth"].as_u64() == Some(depth as u64))
                .filter_map(|e| path_value(&e["path"])),
        );
    }
    let selected = sorted_unique(selected);
    if selected.is_empty() {
        return Err(format!("{id} did not match any bookmarks."));
    }
    if boolean(input, "includeDescendants") != Some(true) {
        return Ok(selected);
    }
    let keys: HashSet<Path> = selected.into_iter().collect();
    Ok(flatten(items, &[])
        .iter()
        .filter_map(|e| path_value(&e["path"]))
        .filter(|path| has_path_or_ancestor(path, &keys))
        .collect())
}

fn entry_input(input: &Map<String, Value>) -> &Map<String, Value> {
    input
        .get("bookmark")
        .and_then(Value::as_object)
        .unwrap_or(input)
}

/// A bookmark write: its next outline and the fields it adds to the snapshot it answers with.
pub fn write(outline: &Outline, id: &str, input: &Map<String, Value>) -> Result<Write, String> {
    let mut items = outline.items.to_vec();
    let mut extra = Map::new();
    let next = match id {
        "bookmarks.apply_plan" | "bookmarks.set_tree" => {
            check_revision(outline, input, id, false)?;
            let (proposed, plan) = plan(outline, input, id)?;
            check_change(outline, &proposed, id)?;
            extra.insert("plan".into(), plan);
            if proposed == outline.items {
                return Ok(Write { next: None, extra });
            }
            proposed
        }
        "bookmarks.add" => {
            check_revision(outline, input, id, false)?;
            let parent = path_input(input, "parentPath").unwrap_or_default();
            let bookmark = entry(entry_input(input), outline, id)?;
            let list = list_at_mut(&mut items, &parent)
                .ok_or_else(|| format!("{id} bookmark path was not found."))?;
            let at = number(input, "index").map_or(list.len(), |i| {
                (i.trunc().max(0.0) as usize).min(list.len())
            });
            list.insert(at, bookmark);
            check_change(outline, &items, id)?;
            items
        }
        "bookmarks.add_batch" => {
            check_revision(outline, input, id, false)?;
            let shared_parent = path_input(input, "parentPath").unwrap_or_default();
            let raw = input
                .get("bookmarks")
                .filter(|v| !v.is_null())
                .or_else(|| input.get("items"));
            let Some(Value::Array(raw)) = raw else {
                return Err(format!("{id} requires input.bookmarks or input.items."));
            };
            // Every parent is found in the outline as it was; later parent paths shift
            // when an earlier insert lands in the same list at or before their index.
            let mut planned = Vec::new();
            for item in raw.iter().filter_map(Value::as_object) {
                let parent =
                    path_input(item, "parentPath").unwrap_or_else(|| shared_parent.clone());
                list_at(&items, &parent)
                    .ok_or_else(|| format!("{id} bookmark path was not found."))?;
                planned.push((parent, number(item, "index"), entry(item, outline, id)?));
            }
            for step in 0..planned.len() {
                let parent = planned[step].0.clone();
                let index = planned[step].1;
                let bookmark = std::mem::take(&mut planned[step].2);
                let list = list_at_mut(&mut items, &parent)
                    .ok_or_else(|| format!("{id} bookmark path was not found."))?;
                let at = index.map_or(list.len(), |i| {
                    (i.trunc().max(0.0) as usize).min(list.len())
                });
                list.insert(at, bookmark);
                for (later_parent, _, _) in &mut planned[step + 1..] {
                    if later_parent.len() > parent.len()
                        && later_parent[..parent.len()] == parent[..]
                        && later_parent[parent.len()] >= at
                    {
                        later_parent[parent.len()] += 1;
                    }
                }
            }
            check_change(outline, &items, id)?;
            items
        }
        "bookmarks.update" => {
            check_revision(outline, input, id, false)?;
            let path = path_input(input, "path");
            let changes = entry_input(input);
            let (list, index) = location(&mut items, path.as_deref(), id)?;
            let mut updated = list[index].clone();
            if has(changes, "title") {
                let title = raw_string(changes, "title")
                    .map(str::trim)
                    .filter(|t| !t.is_empty());
                updated["title"] = title.unwrap_or(outline.untitled).into();
            }
            let drop_original = |entry: &mut Value| {
                if let Value::Object(map) = entry {
                    map.remove("originalDestination");
                }
            };
            if ["page", "pageNumber", "pageIndex"]
                .iter()
                .any(|k| has(changes, k))
            {
                let page = page_index_input(changes, outline.total, id)?;
                updated["pageIndex"] = json!(page);
                updated["pageYRatio"] = ratio_input(changes, page, id)?;
                updated["namedDest"] = Value::Null;
                drop_original(&mut updated);
            } else if raw_ratio(changes).is_some() {
                updated["pageYRatio"] = ratio_input(changes, page_index(&updated), id)?;
                if page_index(&updated).is_some() {
                    updated["namedDest"] = Value::Null;
                    drop_original(&mut updated);
                }
            }
            if has(changes, "namedDest") || has(changes, "dest") {
                updated["namedDest"] = trimmed_named(changes);
                updated["pageIndex"] = Value::Null;
                updated["pageYRatio"] = Value::Null;
                drop_original(&mut updated);
            }
            for key in ["bold", "italic"] {
                if has(changes, key) {
                    updated[key] = boolean(changes, key).unwrap_or(false).into();
                }
            }
            if has(changes, "color") {
                updated["color"] = nullable_color(changes, "color");
            }
            let children = match changes.get("items") {
                Some(Value::Array(items)) => Some(items),
                _ => changes.get("children").and_then(Value::as_array),
            };
            if let Some(children) = children {
                let mut replacement = children
                    .iter()
                    .filter_map(Value::as_object)
                    .map(|item| entry(item, outline, id))
                    .collect::<Result<Vec<_>, _>>()?;
                preserve_sources(&mut replacement, kids(&updated))?;
                updated["items"] = replacement.into();
            }
            list[index] = updated;
            check_change(outline, &items, id)?;
            items
        }
        "bookmarks.delete" => {
            check_revision(outline, input, id, true)?;
            let path = path_input(input, "path");
            let (list, index) = location(&mut items, path.as_deref(), id)?;
            list.remove(index);
            items
        }
        "bookmarks.delete_batch" => {
            check_revision(outline, input, id, true)?;
            let paths = path_list(input, id, false)?;
            for path in &paths {
                location(&mut items, Some(path), id)?;
            }
            // Sorted, an ancestor comes before its descendants and removes them with it.
            let mut roots = HashSet::new();
            for path in sorted_unique(paths) {
                if !has_path_or_ancestor(&path, &roots) {
                    roots.insert(path);
                }
            }
            remove_paths(&items, &roots, &mut Vec::new())
        }
        "bookmarks.set_style" => {
            check_revision(outline, input, id, false)?;
            let targets = style_targets(&mut items, input, id)?;
            let (bold, italic, color) = style_update(input, id)?;
            let mut changed = 0;
            for path in &targets {
                let (list, index) = location(&mut items, Some(path), id)?;
                let entry = &mut list[index];
                let before = json!([entry["bold"], entry["italic"], entry["color"]]);
                if let Some(bold) = bold {
                    entry["bold"] = bold.into();
                }
                if let Some(italic) = italic {
                    entry["italic"] = italic.into();
                }
                if let Some(color) = &color {
                    entry["color"] = color.clone();
                }
                if json!([entry["bold"], entry["italic"], entry["color"]]) != before {
                    changed += 1;
                }
            }
            extra.insert("targetCount".into(), targets.len().into());
            extra.insert("changedCount".into(), changed.into());
            extra.insert(
                "targetPaths".into(),
                json!(
                    targets
                        .iter()
                        .take(MAX_STYLE_TARGET_PATHS)
                        .collect::<Vec<_>>()
                ),
            );
            extra.insert(
                "targetPathsTruncated".into(),
                (targets.len() > MAX_STYLE_TARGET_PATHS).into(),
            );
            if changed == 0 {
                return Ok(Write { next: None, extra });
            }
            items
        }
        _ => return Err(format!("Unsupported EVB agent action: {id}")),
    };
    Ok(Write {
        next: Some(next),
        extra,
    })
}

/// The parse step each write runs before its dry run (`createDocumentWorkspaceAgentParsers`).
pub fn parse(id: &str, input: &Map<String, Value>) -> Result<(), String> {
    match id {
        "bookmarks.add_batch" => {
            let raw = input
                .get("bookmarks")
                .filter(|v| !v.is_null())
                .or_else(|| input.get("items"));
            if !raw.is_some_and(Value::is_array) {
                return Err(format!("{id} requires input.bookmarks or input.items."));
            }
        }
        "bookmarks.update" | "bookmarks.delete" => {
            if number_array(input, "path").is_none_or(|p| p.is_empty()) {
                return Err(format!("{id} requires input.path."));
            }
        }
        "bookmarks.delete_batch" => {
            let non_empty_path = |value: &Value| {
                value.as_array().is_some_and(|path| {
                    !path.is_empty() && path.iter().all(|v| v.as_f64().is_some_and(f64::is_finite))
                })
            };
            if let Some(Value::Array(paths)) = input.get("paths") {
                if paths.is_empty() {
                    return Err(format!("{id} requires at least one bookmark path."));
                }
                if !paths.iter().all(non_empty_path) {
                    return Err(format!(
                        "{id} requires input.paths to contain non-empty path arrays."
                    ));
                }
            } else if input.get("items").is_some_and(Value::is_array)
                || input.get("bookmarks").is_some_and(Value::is_array)
            {
                let raw = input
                    .get("items")
                    .filter(|v| !v.is_null())
                    .or_else(|| input.get("bookmarks"));
                let Some(Value::Array(items)) =
                    raw.filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
                else {
                    return Err(format!("{id} requires at least one bookmark path."));
                };
                for item in items {
                    let Some(item) = item.as_object() else {
                        return Err(format!(
                            "{id} requires each input.items item to include a non-empty path."
                        ));
                    };
                    if number_array(item, "path").is_none_or(|p| p.is_empty()) {
                        return Err(format!("{id} requires input.path."));
                    }
                }
            } else if number_array(input, "path").is_none_or(|p| p.is_empty()) {
                return Err(format!(
                    "{id} requires input.paths, input.items with path, or input.path."
                ));
            }
        }
        "bookmarks.set_style" => {
            let selector = [
                "paths",
                "items",
                "bookmarks",
                "path",
                "range",
                "depth",
                "level",
            ];
            if !selector.iter().any(|k| has(input, k)) {
                return Err(format!(
                    "{id} requires input.paths, input.path, input.items, input.range, input.depth, or input.level."
                ));
            }
            if !["bold", "italic", "color"].iter().any(|k| has(input, k)) {
                return Err(format!(
                    "{id} requires at least one of input.bold, input.italic, or input.color."
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
fn titles(items: &[Value]) -> Vec<String> {
    flatten(items, &[])
        .iter()
        .map(|e| {
            format!(
                "{}:{}",
                path_key(e),
                e["title"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn outline(items: &[Value]) -> Outline<'_> {
        Outline {
            items,
            total: 20,
            dirty: false,
            untitled: "Untitled",
        }
    }

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    fn tree() -> Vec<Value> {
        vec![
            json!({"title": "One", "pageIndex": 0, "namedDest": null, "bold": false, "italic": false,
                "color": null, "items": [
                    {"title": "One.a", "pageIndex": 1, "namedDest": null, "bold": false, "italic": false,
                        "color": null, "items": [], "action": {"kind": "URI"}}]}),
            json!({"title": "Two", "pageIndex": 4, "namedDest": null, "bold": false, "italic": false,
                "color": null, "items": [],
                "originalDestination": {"kind": "XYZ", "sourceTarget": 4, "coordinates": [0, 700, null]}}),
        ]
    }

    #[test]
    fn repeated_contents_links_keep_their_own_parent_when_an_appendix_is_added() {
        let items = [("Part I", 1), ("Part II", 3)].map(|(title, page)| json!({
            "title":title, "pageIndex":page, "items":[
                {"title":"Contents","pageIndex":0,"items":[],"_outlineId":page,
                 "originalDestination":{"kind":"XYZ","sourceTarget":0,"coordinates":[null,null,null]}}
            ]
        }));
        let o = outline(&items);
        let mut input = read(&o);
        let rows = input.get_mut("bookmarks").unwrap().as_array_mut().unwrap();
        rows.push(json!({"title":"Appendix","pageIndex":4}));
        rows[0]["items"][0]["_outlineId"] = json!(3);
        let (_, preview) = plan(&o, &input, "bookmarks.preview_tree").unwrap();
        assert_eq!(preview["diff"]["addedCount"], 1);
        for id in ["bookmarks.set_tree", "bookmarks.apply_plan"] {
            let next = write(&o, id, &input).unwrap().next.unwrap();
            for i in 0..2 {
                let link = &next[i]["items"][0];
                let old = &items[i]["items"][0];
                assert_eq!(link["_outlineId"], old["_outlineId"]);
                assert_eq!(link["originalDestination"], old["originalDestination"]);
            }
            assert!(next[2].get("_outlineId").is_none());
        }
        // Putting both indistinguishable links under one parent is not a safe positional match.
        let rows = input.get_mut("bookmarks").unwrap().as_array_mut().unwrap();
        let moved = rows[0]["items"].as_array_mut().unwrap().remove(0);
        rows[1]["items"].as_array_mut().unwrap().push(moved);
        for id in [
            "bookmarks.preview_tree",
            "bookmarks.set_tree",
            "bookmarks.apply_plan",
        ] {
            assert!(plan(&o, &input, id).unwrap_err().contains("Ambiguous"));
        }
    }

    #[test]
    fn a_moved_bookmark_has_priority_over_a_same_position_rename() {
        let items = vec![
            json!({"title":"Part","pageIndex":0,"items":[],"_outlineId":7}),
            json!({"title":"Other","pageIndex":2,"items":[],"_outlineId":8}),
        ];
        let input = object(json!({"bookmarks":[
            {"title":"Preface","pageIndex":0},
            {"title":" Part ","pageIndex":0,"items":[{"title":"Intro","pageIndex":1}]}
        ]}));
        let next = write(&outline(&items), "bookmarks.set_tree", &input)
            .unwrap()
            .next
            .unwrap();
        assert!(next[0].get("_outlineId").is_none());
        assert_eq!(next[1]["_outlineId"], 7);
    }

    #[test]
    fn moved_bookmark_with_first_child_keeps_fit_without_binding_the_preface() {
        let items = vec![
            json!({"title":"Part","pageIndex":0,"items":[],"_outlineId":7,
            "originalDestination":{"kind":"Fit","sourceTarget":{"num":3,"gen":0},"coordinates":[]}}),
        ];
        let o = outline(&items);
        let mut input = read(&o);
        let rows = input.get_mut("bookmarks").unwrap().as_array_mut().unwrap();
        rows[0]["items"] = json!([{"title":"Intro","pageIndex":1}]);
        rows.insert(0, json!({"title":"Preface","pageIndex":0,"_outlineId":7}));
        for id in ["bookmarks.set_tree", "bookmarks.apply_plan"] {
            let next = write(&o, id, &input).unwrap().next.unwrap();
            assert_eq!(
                next[1]["originalDestination"],
                items[0]["originalDestination"]
            );
            assert_eq!(next[1]["_outlineId"], 7);
            assert!(next[0].get("_outlineId").is_none());
            assert!(next[1]["items"][0].get("_outlineId").is_none());
        }
    }

    #[test]
    fn ambiguous_bookmark_replacement_cannot_discard_a_web_action() {
        let items = vec![json!({"title":"Web","originalAction":{"kind":"URI"},"items":[]})];
        let o = outline(&items);
        let mut input = read(&o);
        input
            .get_mut("bookmarks")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .insert(0, json!({"title":"Preface","pageIndex":0}));
        for id in ["bookmarks.set_tree", "bookmarks.apply_plan"] {
            assert!(write(&o, id, &input).is_err());
        }
    }

    #[test]
    fn bookmark_plan_keeps_trusted_links_and_never_binds_an_insert_from_input() {
        let items = vec![
            json!({"title":"Web","originalAction":{"kind":"URI"},"_outlineId":[[9,0],0],"items":[]}),
            json!({"title":"Part","_outlineId":[[9,0],1],"items":[{"title":"Intro","pageIndex":0,"items":[]}]}),
            json!({"title":"Part","_outlineId":[[9,0],3],"items":[{"title":"Intro","pageIndex":1,"items":[]}]}),
        ];
        let o = outline(&items);
        let mut input = read(&o);
        let (_, preview) = plan(&o, &input, "bookmarks.preview_tree").unwrap();
        assert_eq!(preview["diff"]["wouldChange"], false);
        for id in ["bookmarks.apply_plan", "bookmarks.set_tree"] {
            assert!(write(&o, id, &input).unwrap().next.is_none());
        }
        let rows = input.get_mut("bookmarks").unwrap().as_array_mut().unwrap();
        rows[1]["title"] = "Part I".into();
        rows[1]["_outlineId"] = json!([[99, 0], 99]);
        rows.push(
            json!({"title":"New","pageIndex":8,"_outlineId":0,"originalAction":{"kind":"URI"}}),
        );
        let result = write(&o, "bookmarks.apply_plan", &input).unwrap();
        assert!(!result.extra["plan"].to_string().contains("_outlineId"));
        let next = result.next.unwrap();
        assert_eq!(next[0]["originalAction"], items[0]["originalAction"]);
        for i in 0..3 {
            assert_eq!(next[i]["_outlineId"], items[i]["_outlineId"]);
        }
        assert!(next[3].get("_outlineId").is_none() && next[3].get("originalAction").is_none());
    }

    #[test]
    fn a_preview_normalizes_flat_entries_and_diffs_by_path_without_changing_anything() {
        let items = tree();
        let input = object(json!({"entries": [
            {"title": " One ", "page": 1}, {"title": "One.a", "level": 2, "page": 2},
            {"title": "Orphan", "depth": 3, "page": 3}, {"title": "Two", "page": 5, "pageYRatio": 1.5}]}));
        let (proposed, planned) = plan(&outline(&items), &input, "bookmarks.preview_tree").unwrap();
        assert_eq!(planned["inputMode"], "flat");
        assert_eq!(
            titles(&proposed),
            ["0:One", "0.0:One.a", "1:Orphan", "2:Two"]
        );
        assert_eq!(planned["issues"][0]["code"], "flat_bookmark_missing_parent");
        assert_eq!(planned["diff"]["addedCount"], 1);
        assert_eq!(planned["diff"]["updatedCount"], 1);
        assert_eq!(planned["diff"]["added"][0]["path"], json!([2]));
        assert_eq!(planned["proposed"]["flat"][3]["pageYRatio"], 1.0);
        assert_eq!(planned["revision"], revision(&items));
        // An unchanged entry keeps the destination the catalog read; a moved one does not.
        let same = object(json!({"bookmarks": [{"title": "Two", "pageIndex": 4}]}));
        let (kept, _) = plan(&outline(&items), &same, "bookmarks.preview_tree").unwrap();
        assert_eq!(kept[0]["originalDestination"]["kind"], "XYZ");
        let error = plan(&outline(&items), &Map::new(), "bookmarks.preview_tree").unwrap_err();
        assert!(error.starts_with("bookmarks.preview_tree requires input.bookmarks"));
        let outside = object(json!({"items": [{"title": "X", "page": 21}]}));
        assert_eq!(
            plan(&outline(&items), &outside, "bookmarks.preview_tree").unwrap_err(),
            "bookmarks.preview_tree page 21 is outside the document."
        );
    }

    #[test]
    fn an_update_by_path_keeps_the_rest_of_the_entry_and_checks_the_revision() {
        let items = tree();
        let o = outline(&items);
        let input = object(
            json!({"path": [0, 0], "title": "Renamed", "bold": true, "color": "#F00",
            "revision": revision(&items)}),
        );
        let next = write(&o, "bookmarks.update", &input).unwrap().next.unwrap();
        assert_eq!(next[0]["items"][0]["title"], "Renamed");
        assert_eq!(next[0]["items"][0]["color"], "#ff0000");
        assert_eq!(next[0]["items"][0]["action"]["kind"], "URI");
        assert_eq!(next[0]["items"][0]["pageIndex"], 1);
        let moved = write(
            &o,
            "bookmarks.update",
            &object(json!({"path": [1], "page": 7})),
        )
        .unwrap();
        let moved = moved.next.unwrap();
        assert_eq!(moved[1]["pageIndex"], 6);
        assert!(moved[1].get("originalDestination").is_none());
        let stale = object(json!({"path": [0], "title": "X", "revision": 7}));
        let error = write(&o, "bookmarks.update", &stale).err().unwrap();
        assert!(
            error.starts_with("bookmarks.update refused: the bookmarks changed since revision 7")
        );
        let missing = write(&o, "bookmarks.update", &object(json!({"path": [5]})))
            .err()
            .unwrap();
        assert_eq!(missing, "bookmarks.update bookmark path was not found.");
    }

    #[test]
    fn deletes_need_the_revision_and_collapse_nested_paths() {
        let items = tree();
        let o = outline(&items);
        let error = write(&o, "bookmarks.delete", &object(json!({"path": [0]})))
            .err()
            .unwrap();
        assert!(error.starts_with("bookmarks.delete requires input.revision"));
        let input = object(json!({"paths": [[0, 0], [0], [1]], "revision": revision(&items)}));
        let next = write(&o, "bookmarks.delete_batch", &input)
            .unwrap()
            .next
            .unwrap();
        assert!(next.is_empty());
    }

    #[test]
    fn writes_refuse_new_children_sharing_their_parents_destination() {
        let items = tree();
        let o = outline(&items);
        let input = object(json!({"parentPath": [1], "items": [
            {"title": "a", "page": 5}, {"title": "b", "page": 5}]}));
        let error = write(&o, "bookmarks.add_batch", &input).err().unwrap();
        assert!(error.starts_with(
            "bookmarks.add_batch refused to apply unsafe bookmark destinations: 2 child bookmarks under \"Two\""
        ));
        let anchored = object(json!({"parentPath": [1], "items": [
            {"title": "a", "page": 5, "pageYRatio": 0.3}, {"title": "b", "page": 5, "pageYRatio": 0.6}]}));
        let next = write(&o, "bookmarks.add_batch", &anchored)
            .unwrap()
            .next
            .unwrap();
        assert_eq!(titles(&next)[3..], ["1.0:a".to_owned(), "1.1:b".to_owned()]);
    }

    #[test]
    fn style_selects_by_depth_and_reports_no_change_without_an_edit() {
        let items = tree();
        let o = outline(&items);
        let write1 = write(
            &o,
            "bookmarks.set_style",
            &object(json!({"depth": 0, "italic": true})),
        )
        .unwrap();
        assert_eq!(write1.extra["targetCount"], 2);
        assert_eq!(write1.extra["changedCount"], 2);
        let unchanged = write(
            &o,
            "bookmarks.set_style",
            &object(json!({"path": [0], "bold": false})),
        )
        .unwrap();
        assert!(unchanged.next.is_none());
        let bad = write(
            &o,
            "bookmarks.set_style",
            &object(json!({"path": [0], "color": "red"})),
        )
        .err();
        assert_eq!(
            bad.unwrap(),
            "bookmarks.set_style color must be a hex color such as #336699 or null."
        );
        assert!(
            write(
                &o,
                "bookmarks.set_style",
                &object(json!({"path": [0], "color": "#+12345"})),
            )
            .is_err()
        );
        let short = write(
            &o,
            "bookmarks.set_style",
            &object(json!({"path": [0], "color": " #aBc "})),
        )
        .unwrap();
        assert_eq!(short.next.unwrap()[0]["color"], "#aabbcc");
        let black = write(
            &o,
            "bookmarks.set_style",
            &object(json!({"path": [0], "color": "#000"})),
        )
        .unwrap();
        assert!(black.next.is_none());
        assert!(parse("bookmarks.set_style", &object(json!({"bold": true}))).is_err());
    }

    #[test]
    fn the_snapshot_counts_and_flags_like_the_typescript_one() {
        let items = vec![
            json!({"title": "A", "pageIndex": 3, "items": [], "bold": false, "italic": false, "color": null, "namedDest": null}),
            json!({"title": "a", "pageIndex": 1, "pageYRatio": 0.25, "items": [], "bold": false, "italic": false, "color": null, "namedDest": null}),
            json!({"title": "N", "pageIndex": null, "namedDest": "chap", "items": [], "bold": false, "italic": false, "color": null}),
            json!({"title": "Z", "pageIndex": null, "namedDest": null, "items": [], "bold": false, "italic": false, "color": null}),
        ];
        let snap = snapshot(&items, true);
        assert_eq!(snap["summary"]["destinationlessCount"], 1);
        assert_eq!(snap["summary"]["namedDestinationCount"], 1);
        assert_eq!(snap["summary"]["anchoredPageDestinationCount"], 1);
        assert_eq!(snap["summary"]["firstPageNumber"], 2);
        let codes: BTreeSet<&str> = snap["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["code"].as_str().unwrap())
            .collect();
        assert_eq!(
            codes,
            BTreeSet::from([
                "bookmark_without_destination",
                "bookmark_page_order_decreases",
                "duplicate_sibling_bookmark_title"
            ])
        );
        assert_eq!(color(Some("#000")), Value::Null);
    }

    #[test]
    fn add_batch_shifts_later_parent_paths_after_earlier_inserts_without_panicking() {
        let items = tree();
        let o = outline(&items);

        // Insert a new root chapter at index 0, then add children under the original [0] ("One")
        // and under the original [0, 0] ("One.a"). Neither must land under "Preface" or panic.
        let input = object(json!({
            "items": [
                {"title": "Preface", "page": 1, "parentPath": [], "index": 0},
                {"title": "One.b", "page": 3, "parentPath": [0]},
                {"title": "One.a.i", "page": 4, "parentPath": [0, 0]}
            ]
        }));
        let next = write(&o, "bookmarks.add_batch", &input)
            .unwrap()
            .next
            .unwrap();
        assert_eq!(
            titles(&next),
            [
                "0:Preface",
                "1:One",
                "1.0:One.a",
                "1.0.0:One.a.i",
                "1.1:One.b",
                "2:Two"
            ]
        );

        // Insert inside [0] at index 0, then add a child under the original [0, 0] ("One.a").
        let nested = object(json!({
            "items": [
                {"title": "One.0", "page": 1, "parentPath": [0], "index": 0},
                {"title": "Under One.a", "page": 2, "parentPath": [0, 0]}
            ]
        }));
        let next = write(&o, "bookmarks.add_batch", &nested)
            .unwrap()
            .next
            .unwrap();
        assert_eq!(
            titles(&next),
            [
                "0:One",
                "0.0:One.0",
                "0.1:One.a",
                "0.1.0:Under One.a",
                "1:Two"
            ]
        );
    }

    #[test]
    fn unrelated_preexisting_bookmark_issue_does_not_block_inserting_at_start() {
        // Chapter 1 already has 2 children pointing to page 1 (same destination as parent).
        let items = vec![json!({
            "title": "Chapter 1",
            "pageIndex": 0,
            "namedDest": null,
            "bold": false,
            "italic": false,
            "color": null,
            "items": [
                {"title": "Sec 1", "pageIndex": 0, "namedDest": null, "bold": false, "italic": false, "color": null, "items": []},
                {"title": "Sec 2", "pageIndex": 0, "namedDest": null, "bold": false, "italic": false, "color": null, "items": []}
            ]
        })];
        let o = outline(&items);

        // Inserting an unrelated chapter at index 0 shifts Chapter 1 to [1] and must be allowed.
        let added = write(
            &o,
            "bookmarks.add",
            &object(json!({"title": "Cover", "page": 1, "parentPath": [], "index": 0})),
        )
        .unwrap()
        .next
        .unwrap();
        assert_eq!(
            titles(&added),
            ["0:Cover", "1:Chapter 1", "1.0:Sec 1", "1.1:Sec 2"]
        );

        // Adding a SECOND broken "Chapter 1" on page 1 must still be refused (multiset count).
        let dup = write(
            &o,
            "bookmarks.add",
            &object(json!({
                "title": "Chapter 1",
                "page": 1,
                "parentPath": [],
                "items": [
                    {"title": "A", "page": 1},
                    {"title": "B", "page": 1}
                ]
            })),
        );
        assert!(dup.is_err());
    }
}
