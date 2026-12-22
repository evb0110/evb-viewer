//! The Bookmarks tab of the sidebar (M18, section 9.2 "Bookmarks", C7), after `PdfOutline.vue`:
//! the document's outline as the history holds it (or a DjVu document's read-only outline), one row
//! per visible entry in a virtualized `uniform_list`. A row takes the view to its page and saved
//! `pageYRatio`; the panel creates, renames, removes, moves and nests PDF entries as undoable
//! metadata edits of the shared document, so a linked view shows them at once (ED09).
//!
//! Keyboard reach: Up, Down, Home and End walk the rows (scrolling the selected row into view),
//! Enter goes to the destination, Right and Left expand and collapse, F2 renames, Delete removes,
//! Insert adds an entry for the current page after the selected one (or at the root), Alt+Up and
//! Alt+Down move it among its siblings, Alt+Right nests it under the one before, Alt+Left takes it
//! out a level. The "Add top-level bookmark" button always appends to the root regardless of
//! selection. An entry keeps its catalog destination, action and style unless the reader changes
//! them; a selected thumbnail never retargets one.
//!
//! D28: no drag and drop, no bold, italic or colour controls (an entry keeps its own), no multiple
//! selection; the same moves are on the keyboard and the buttons.
use super::{Source, Viewer};
use crate::{
    field::{self, Field},
    shell::{settings::Settings, theme::Theme},
};
use gpui::{
    AnyElement, ClickEvent, Context, Focusable, KeyDownEvent, MouseButton, MouseDownEvent, Role,
    ScrollStrategy, SharedString, UniformListScrollHandle, Window, div, prelude::*, px,
    uniform_list,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// A path of child indexes from the top level to one entry.
pub(super) type Path = Vec<usize>;

/// Which bookmark a pending rename or an open menu choice means, so that an external outline
/// edit (linked view, undo/redo, agent) cannot hand it to another one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BookmarkIdentity {
    /// The entry as captured, with its destination, action and children.
    entry: Value,
    /// Its 0-based place among entries identical to it, in tree order.
    nth: usize,
    /// How many were identical to it.
    identical: usize,
    /// No other entry shared its own fields, so it stays itself when only its children change.
    unique: bool,
}

#[derive(Clone)]
pub(super) struct RenameState {
    pub path: Path,
    pub field: gpui::Entity<Field>,
    target: BookmarkIdentity,
}

/// External PDF bookmark action parsed from preserved `originalAction`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ExternalAction {
    Uri(String),
    GoToR(Option<String>),
    Launch(Option<String>),
}

/// One visible row in the virtualized outline list.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    path: Path,
    depth: usize,
    title: String,
    page: Option<u64>,
    page_y_ratio: Option<f64>,
    external_action: Option<ExternalAction>,
    children: bool,
    bold: bool,
    italic: bool,
    color: Option<gpui::Rgba>,
}

/// Cached page-to-bookmark lookup matching Stable's `createBookmarkPageIndex`.
#[derive(Clone, Debug, Default)]
struct PageIndex {
    /// Every path's page index in the full tree (including collapsed descendants).
    pages_by_path: BTreeMap<Path, Option<u64>>,
    /// Sorted unique page indices present in the outline.
    sorted_pages: Vec<u64>,
    /// Winning bookmark path per page index (shallowest, or latest at equal depth).
    winner_by_page: BTreeMap<u64, Path>,
}

impl PageIndex {
    fn build(items: &[Value]) -> Self {
        fn walk(
            items: &[Value],
            prefix: &mut Path,
            pages_by_path: &mut BTreeMap<Path, Option<u64>>,
            winners: &mut BTreeMap<u64, (Path, usize)>,
        ) {
            let depth = prefix.len();
            for (index, item) in items.iter().enumerate() {
                prefix.push(index);
                let page = item["pageIndex"].as_u64();
                pages_by_path.insert(prefix.clone(), page);
                if let Some(page) = page {
                    // Nearest preceding page wins; later equal-page candidates win unless
                    // a child inherits the page of the parent that names the section.
                    let replace = match winners.get(&page) {
                        None => true,
                        Some((_, existing_depth)) => depth <= *existing_depth,
                    };
                    if replace {
                        winners.insert(page, (prefix.clone(), depth));
                    }
                }
                if let Some(kids) = item["items"].as_array()
                    && !kids.is_empty()
                {
                    walk(kids, prefix, pages_by_path, winners);
                }
                prefix.pop();
            }
        }
        let mut pages_by_path = BTreeMap::new();
        let mut winners = BTreeMap::new();
        walk(items, &mut Vec::new(), &mut pages_by_path, &mut winners);
        let sorted_pages: Vec<u64> = winners.keys().copied().collect();
        let winner_by_page = winners
            .into_iter()
            .map(|(page, (path, _))| (page, path))
            .collect();
        Self {
            pages_by_path,
            sorted_pages,
            winner_by_page,
        }
    }

    fn resolve_active(&self, current_page_one_based: usize, sticky: Option<&Path>) -> Option<Path> {
        let page_index = current_page_one_based.saturating_sub(1) as u64;
        if let Some(active) = sticky
            && self.pages_by_path.get(active).copied().flatten() == Some(page_index)
        {
            return Some(active.clone());
        }
        let pos = match self.sorted_pages.binary_search(&page_index) {
            Ok(i) => i,
            Err(0) => return None,
            Err(i) => i - 1,
        };
        let page = self.sorted_pages[pos];
        self.winner_by_page.get(&page).cloned()
    }

    fn active_path_set(
        &self,
        current_page_one_based: usize,
        sticky: Option<&Path>,
    ) -> BTreeSet<Path> {
        let mut set = BTreeSet::new();
        if let Some(active) = self.resolve_active(current_page_one_based, sticky) {
            for len in 1..=active.len() {
                set.insert(active[..len].to_vec());
            }
        }
        set
    }
}

/// Cached flattened rows and tree fingerprint for one `(document_id, revision)` snapshot.
struct OutlineCache {
    source_key: (u64, u64),
    tree: Vec<Value>,
    /// Every entry with children.
    parents: BTreeSet<Path>,
    /// What `Outline::collapsed` and `rows` were derived from.
    shown_for: (DisplayMode, BTreeSet<Path>, BTreeSet<Path>),
    rows: Arc<Vec<Row>>,
    page_index: PageIndex,
}

/// The panel's own state, kept with the tab's sidebar.
pub(super) struct Outline {
    pub selected: Option<Path>,
    /// The entries shown closed, derived from `display`, `expanded` and the current page.
    collapsed: BTreeSet<Path>,
    pub rename: Option<RenameState>,
    /// The view the reader last chose.
    display: DisplayMode,
    /// Branches the reader opened by hand (Stable's `expandedIds`).
    expanded: BTreeSet<Path>,
    pub scroll: UniformListScrollHandle,
    /// Stable's bookmark Edit Mode (`DocumentBookmarkToolbar.vue`): off in read mode,
    /// where right-click does nothing; on when editing bookmarks and opening the outline menu.
    pub edit_mode: bool,
    /// Last explicitly activated bookmark path on the current page (for equal-page tie breaking).
    active: Option<Path>,
    /// The `(document_id, edits_generation)` produced by this panel's own `edit_outline`, so
    /// external edits (Undo/Redo, linked view, agent) can be distinguished from local ones.
    local_source_key: Option<(u64, u64)>,
    cache: Option<OutlineCache>,
}

impl Outline {
    /// Drops the branches opened by hand, when their paths no longer mean the same entries.
    pub(super) fn forget_opened(&mut self) {
        self.expanded.clear();
    }
}

impl Default for Outline {
    fn default() -> Self {
        Self {
            selected: None,
            collapsed: BTreeSet::new(),
            rename: None,
            display: DisplayMode::default(),
            expanded: BTreeSet::new(),
            scroll: UniformListScrollHandle::new(),
            edit_mode: false,
            active: None,
            local_source_key: None,
            cache: None,
        }
    }
}

/// A structural edit applied by this panel, used to remap opened paths (SB-B4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum EditOp {
    Add { inserted: Path },
    Rename,
    Remove { removed: Path },
    Shift { path: Path, down: bool },
    Indent { from: Path, to: Path },
    Outdent { from: Path, to: Path },
}

/// Remaps a set of paths through one local edit so opened branches survive edits (SB-B4).
pub(super) fn remap_paths(collapsed: &BTreeSet<Path>, op: &EditOp) -> BTreeSet<Path> {
    let mut out = BTreeSet::new();
    match op {
        EditOp::Rename => return collapsed.clone(),
        EditOp::Add { inserted } => {
            let Some((&inserted_idx, parent)) = inserted.split_last() else {
                return collapsed.clone();
            };
            for path in collapsed {
                let mut next = path.clone();
                if next.len() > parent.len()
                    && next[..parent.len()] == *parent
                    && next[parent.len()] >= inserted_idx
                {
                    next[parent.len()] += 1;
                }
                out.insert(next);
            }
        }
        EditOp::Remove { removed } => {
            let Some((&removed_idx, parent)) = removed.split_last() else {
                return collapsed.clone();
            };
            for path in collapsed {
                if path.starts_with(removed) {
                    continue;
                }
                let mut next = path.clone();
                if next.len() > parent.len()
                    && next[..parent.len()] == *parent
                    && next[parent.len()] > removed_idx
                {
                    next[parent.len()] -= 1;
                }
                out.insert(next);
            }
        }
        EditOp::Shift { path, down } => {
            let Some((&a, parent)) = path.split_last() else {
                return collapsed.clone();
            };
            let b = if *down {
                a + 1
            } else {
                match a.checked_sub(1) {
                    Some(prev) => prev,
                    None => return collapsed.clone(),
                }
            };
            for p in collapsed {
                let mut next = p.clone();
                if next.len() > parent.len() && next[..parent.len()] == *parent {
                    if next[parent.len()] == a {
                        next[parent.len()] = b;
                    } else if next[parent.len()] == b {
                        next[parent.len()] = a;
                    }
                }
                out.insert(next);
            }
        }
        EditOp::Indent { from, to } => {
            let Some((&from_idx, parent)) = from.split_last() else {
                return collapsed.clone();
            };
            for p in collapsed {
                if p.starts_with(from) {
                    let mut next = to.clone();
                    next.extend_from_slice(&p[from.len()..]);
                    out.insert(next);
                } else {
                    let mut next = p.clone();
                    if next.len() > parent.len()
                        && next[..parent.len()] == *parent
                        && next[parent.len()] > from_idx
                    {
                        next[parent.len()] -= 1;
                    }
                    out.insert(next);
                }
            }
        }
        EditOp::Outdent { from, to } => {
            if from.len() < 2 {
                return collapsed.clone();
            }
            let parent = &from[..from.len() - 1];
            let grandparent = &from[..from.len() - 2];
            let p_idx = parent[parent.len() - 1];
            let c_idx = from[from.len() - 1];
            for p in collapsed {
                if p.starts_with(from) {
                    let mut next = to.clone();
                    next.extend_from_slice(&p[from.len()..]);
                    out.insert(next);
                } else {
                    let mut next = p.clone();
                    if next.len() > parent.len()
                        && next[..parent.len()] == *parent
                        && next[parent.len()] > c_idx
                    {
                        next[parent.len()] -= 1;
                    } else if next.len() > grandparent.len()
                        && next[..grandparent.len()] == *grandparent
                        && next[grandparent.len()] > p_idx
                    {
                        next[grandparent.len()] += 1;
                    }
                    out.insert(next);
                }
            }
        }
    }
    out
}

fn entry_at<'a>(items: &'a [Value], path: &[usize]) -> Option<&'a Value> {
    let (&first, rest) = path.split_first()?;
    let mut entry = items.get(first)?;
    for &index in rest {
        entry = entry["items"].as_array()?.get(index)?;
    }
    Some(entry)
}

fn entry_mut<'a>(items: &'a mut [Value], path: &[usize]) -> Option<&'a mut Value> {
    let (&first, rest) = path.split_first()?;
    let mut entry = items.get_mut(first)?;
    for &index in rest {
        entry = entry["items"].as_array_mut()?.get_mut(index)?;
    }
    Some(entry)
}

/// The list holding the entry at `path`: the top level or a parent's `items`.
fn siblings_mut<'a>(items: &'a mut Vec<Value>, path: &[usize]) -> Option<&'a mut Vec<Value>> {
    match path.split_last()?.1 {
        [] => Some(items),
        parent => entry_mut(items, parent)?["items"].as_array_mut(),
    }
}

fn page_y_ratio(item: &Value) -> Option<f64> {
    item["pageYRatio"]
        .as_f64()
        .filter(|r| r.is_finite())
        .map(|r| r.clamp(0.0, 1.0))
}

fn read_action_dict_entry<'a>(dict: &'a [Value], key: &str) -> Option<&'a Value> {
    dict.iter().find_map(|entry| {
        let pair = entry.as_array()?;
        (pair.len() == 2 && pair[0].as_str() == Some(key)).then_some(&pair[1])
    })
}

fn read_action_name(value: &Value) -> Option<&str> {
    value.as_object()?.get("name")?.as_str()
}

fn read_action_string(value: &Value) -> Option<String> {
    let obj = value.as_object()?;
    let raw_bytes = obj
        .get("literal")
        .or_else(|| obj.get("hex"))
        .and_then(Value::as_array)?;
    let mut bytes = Vec::with_capacity(raw_bytes.len());
    for byte in raw_bytes {
        let n = byte.as_u64()?;
        if n > 255 {
            return None;
        }
        bytes.push(n as u8);
    }
    if bytes.len() >= 2 && bytes[0] == 0xfe && bytes[1] == 0xff {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        return Some(String::from_utf16_lossy(&units));
    }
    if bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] == 0xfe {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return Some(String::from_utf16_lossy(&units));
    }
    match String::from_utf8(bytes) {
        Ok(s) => Some(s),
        Err(err) => Some(err.into_bytes().into_iter().map(char::from).collect()),
    }
}

fn read_file_spec_target(value: &Value) -> Option<String> {
    if let Some(direct) = read_action_string(value) {
        let trimmed = direct.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    let dict = value.as_object()?.get("dict")?.as_array()?;
    for key in ["UF", "F", "Unix", "DOS", "Mac"] {
        if let Some(entry) = read_action_dict_entry(dict, key)
            && let Some(candidate) = read_action_string(entry)
        {
            let trimmed = candidate.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn read_launch_target(dict: &[Value]) -> Option<String> {
    if let Some(f) = read_action_dict_entry(dict, "F")
        && let Some(target) = read_file_spec_target(f)
    {
        return Some(target);
    }
    for key in ["Win", "Unix", "Mac"] {
        if let Some(entry) = read_action_dict_entry(dict, key)
            && let Some(target) = read_file_spec_target(entry)
        {
            return Some(target);
        }
    }
    None
}

/// Classifies a preserved PDF bookmark `originalAction` dictionary, matching Stable's
/// `resolveBookmarkExternalAction`. `GoToR` and `Launch` stay inert; `URI` stays inert until
/// Track A's `selection::external_url` helper lands on `main` (handoff 8).
pub(super) fn resolve_external_action(action: Option<&Value>) -> Option<ExternalAction> {
    let dict = action?.as_object()?.get("dict")?.as_array()?;
    let kind = read_action_name(read_action_dict_entry(dict, "S")?)?;
    match kind {
        "URI" => {
            let raw = read_action_string(read_action_dict_entry(dict, "URI")?)?;
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| ExternalAction::Uri(trimmed.to_owned()))
        }
        "GoToR" => Some(ExternalAction::GoToR(
            read_action_dict_entry(dict, "F").and_then(read_file_spec_target),
        )),
        "Launch" => Some(ExternalAction::Launch(read_launch_target(dict))),
        _ => None,
    }
}

/// Every entry of the tree in order, with its path.
fn walk_entries<'a>(items: &'a [Value], prefix: &mut Path, out: &mut Vec<(Path, &'a Value)>) {
    for (index, item) in items.iter().enumerate() {
        prefix.push(index);
        out.push((prefix.clone(), item));
        if let Some(kids) = item["items"].as_array() {
            walk_entries(kids, prefix, out);
        }
        prefix.pop();
    }
}

/// Whether two entries agree in everything but their children.
fn same_fields(a: &Value, b: &Value) -> bool {
    let (Some(a), Some(b)) = (a.as_object(), b.as_object()) else {
        return false;
    };
    let fields =
        |x: &serde_json::Map<String, Value>| x.len() - usize::from(x.contains_key("items"));
    fields(a) == fields(b)
        && a.iter()
            .all(|(key, value)| key == "items" || b.get(key) == Some(value))
}

fn capture_identity(items: &[Value], target_path: &[usize]) -> Option<BookmarkIdentity> {
    let mut all = Vec::new();
    walk_entries(items, &mut Vec::new(), &mut all);
    let &(_, entry) = all.iter().find(|(path, _)| path == target_path)?;
    let identical: Vec<&Path> = all
        .iter()
        .filter(|(_, other)| *other == entry)
        .map(|(path, _)| path)
        .collect();
    Some(BookmarkIdentity {
        entry: entry.clone(),
        nth: identical.iter().position(|path| *path == target_path)?,
        identical: identical.len(),
        unique: all
            .iter()
            .filter(|(_, other)| same_fields(other, entry))
            .count()
            == 1,
    })
}

/// Where the captured bookmark is now, or `None` when the tree no longer tells it apart
/// (§7 C7 Second review).
fn relocate_identity(items: &[Value], id: &BookmarkIdentity) -> Option<Path> {
    let mut all = Vec::new();
    walk_entries(items, &mut Vec::new(), &mut all);
    let mut identical: Vec<Path> = all
        .iter()
        .filter(|(_, other)| **other == id.entry)
        .map(|(path, _)| path.clone())
        .collect();
    if identical.len() == id.identical {
        return Some(identical.swap_remove(id.nth));
    }
    let mut alike = all
        .into_iter()
        .filter(|(_, other)| same_fields(other, &id.entry));
    match (alike.next(), alike.next()) {
        (Some((path, _)), None) if id.unique => Some(path),
        _ => None,
    }
}

/// The paths of the entries above `path`.
fn ancestors(path: &[usize]) -> impl Iterator<Item = Path> + '_ {
    (1..path.len()).map(|len| path[..len].to_vec())
}

/// Collects every path in `items` that has at least one child.
fn all_parent_paths(items: &[Value]) -> BTreeSet<Path> {
    fn walk(items: &[Value], prefix: &mut Path, out: &mut BTreeSet<Path>) {
        for (index, item) in items.iter().enumerate() {
            prefix.push(index);
            if let Some(kids) = item["items"].as_array()
                && !kids.is_empty()
            {
                out.insert(prefix.clone());
                walk(kids, prefix, out);
            }
            prefix.pop();
        }
    }
    let mut out = BTreeSet::new();
    walk(items, &mut Vec::new(), &mut out);
    out
}

/// An entry's colour as `#rrggbb`, as Stable's `normalizeBookmarkColor` reads it. Black is
/// the PDF default for outline entries, so it means none and the row follows the theme.
fn shown_color(item: &Value) -> Option<String> {
    let value = item["color"].as_str()?.trim().to_ascii_lowercase();
    let digits = value.strip_prefix('#')?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let color = match digits.len() {
        3 => digits.chars().fold("#".to_owned(), |mut out, digit| {
            out.extend([digit, digit]);
            out
        }),
        6 => value,
        _ => return None,
    };
    (color != "#000000").then_some(color)
}

/// The visible rows of `items`: an entry's children show unless it is collapsed.
fn rows(items: &[Value], collapsed: &BTreeSet<Path>) -> Vec<Row> {
    fn walk(items: &[Value], prefix: &mut Path, collapsed: &BTreeSet<Path>, out: &mut Vec<Row>) {
        for (index, item) in items.iter().enumerate() {
            prefix.push(index);
            let kids = item["items"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            let page = item["pageIndex"].as_u64();
            let external_action = if page.is_none() && item["namedDest"].is_null() {
                resolve_external_action(item.get("originalAction"))
            } else {
                None
            };
            out.push(Row {
                path: prefix.clone(),
                depth: prefix.len() - 1,
                title: item["title"].as_str().unwrap_or_default().to_owned(),
                page,
                page_y_ratio: page.and_then(|_| page_y_ratio(item)),
                external_action,
                children: !kids.is_empty(),
                bold: item["bold"].as_bool().unwrap_or(false),
                italic: item["italic"].as_bool().unwrap_or(false),
                color: shown_color(item)
                    .and_then(|color| gpui::Rgba::try_from(color.as_str()).ok()),
            });
            if !collapsed.contains(prefix) {
                walk(kids, prefix, collapsed, out);
            }
            prefix.pop();
        }
    }
    let mut out = Vec::new();
    walk(items, &mut Vec::new(), collapsed, &mut out);
    out
}

/// A new entry for zero-based `page` at the page top, matching Stable (`pageYRatio: 0`).
fn new_entry(title: &str, page: u32) -> Value {
    json!({
        "title": title,
        "pageIndex": page,
        "pageYRatio": 0.0,
        "namedDest": null,
        "bold": false,
        "italic": false,
        "color": null,
        "items": []
    })
}

/// Result of an outline edit: the new selection (`None` when the last root is removed) and the
/// structural `EditOp` for remapping collapse state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EditOutcome {
    pub selected: Option<Path>,
    pub op: EditOp,
}

/// The outline edits. Each returns `Some(EditOutcome)` when it applied, or `None` when the tree
/// is unchanged.
pub(super) mod edit {
    use super::*;

    /// Adds `entry` after `after`, or at the end of the top level when `after` is `None` or empty.
    pub fn add(
        items: &mut Vec<Value>,
        after: Option<&[usize]>,
        entry: Value,
    ) -> Option<EditOutcome> {
        let added = match after.filter(|p| !p.is_empty()) {
            Some(path) => {
                let index = *path.last()? + 1;
                siblings_mut(items, path)?.insert(index, entry);
                let mut added = path.to_vec();
                *added.last_mut()? = index;
                added
            }
            None => {
                items.push(entry);
                vec![items.len() - 1]
            }
        };
        Some(EditOutcome {
            selected: Some(added.clone()),
            op: EditOp::Add { inserted: added },
        })
    }

    /// Adds `entry` immediately before `before`.
    pub fn add_before(
        items: &mut Vec<Value>,
        before: &[usize],
        entry: Value,
    ) -> Option<EditOutcome> {
        let index = *before.last()?;
        let siblings = siblings_mut(items, before)?;
        if index > siblings.len() {
            return None;
        }
        siblings.insert(index, entry);
        let inserted = before.to_vec();
        Some(EditOutcome {
            selected: Some(inserted.clone()),
            op: EditOp::Add { inserted },
        })
    }

    /// Appends `entry` as the last child of `parent`.
    pub fn add_child(items: &mut [Value], parent: &[usize], entry: Value) -> Option<EditOutcome> {
        let node = entry_mut(items, parent)?;
        let obj = node.as_object_mut()?;
        let children = obj
            .entry("items")
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()?;
        children.push(entry);
        let mut inserted = parent.to_vec();
        inserted.push(children.len() - 1);
        Some(EditOutcome {
            selected: Some(inserted.clone()),
            op: EditOp::Add { inserted },
        })
    }

    /// Toggles a boolean style flag (`"bold"` or `"italic"`) on the bookmark at `path`.
    pub fn toggle_flag(items: &mut [Value], path: &[usize], flag: &str) -> Option<EditOutcome> {
        let entry = entry_mut(items, path)?;
        let current = entry[flag].as_bool().unwrap_or(false);
        entry[flag] = Value::Bool(!current);
        Some(EditOutcome {
            selected: Some(path.to_vec()),
            op: EditOp::Rename,
        })
    }

    /// Sets or clears the bookmark's `"color"` field.
    pub fn set_color(
        items: &mut [Value],
        path: &[usize],
        color: Option<&str>,
    ) -> Option<EditOutcome> {
        let entry = entry_mut(items, path)?;
        let next = match color {
            Some(c) => Value::String(c.to_owned()),
            None => Value::Null,
        };
        if entry["color"] == next {
            return None;
        }
        entry["color"] = next;
        Some(EditOutcome {
            selected: Some(path.to_vec()),
            op: EditOp::Rename,
        })
    }

    pub fn rename(items: &mut [Value], path: &[usize], title: &str) -> Option<EditOutcome> {
        let entry = entry_mut(items, path)?;
        if entry["title"] == title {
            return None;
        }
        entry["title"] = title.into();
        // The source spelling of a renamed entry no longer applies.
        if let Value::Object(entry) = entry {
            entry.remove("originalNamedDest");
        }
        Some(EditOutcome {
            selected: Some(path.to_vec()),
            op: EditOp::Rename,
        })
    }

    /// Removes the entry and its children; selection goes to the next sibling, else previous, else
    /// the parent, or `None` when the last top-level entry is deleted.
    pub fn remove(items: &mut Vec<Value>, path: &[usize]) -> Option<EditOutcome> {
        let index = *path.last()?;
        let siblings = siblings_mut(items, path)?;
        if index >= siblings.len() {
            return None;
        }
        siblings.remove(index);
        let mut next = path.to_vec();
        let selected = if siblings.is_empty() {
            next.pop();
            (!next.is_empty()).then_some(next)
        } else {
            *next.last_mut()? = index.min(siblings.len() - 1);
            Some(next)
        };
        Some(EditOutcome {
            selected,
            op: EditOp::Remove {
                removed: path.to_vec(),
            },
        })
    }

    /// Moves the entry one place among its siblings.
    pub fn shift(items: &mut Vec<Value>, path: &[usize], down: bool) -> Option<EditOutcome> {
        let index = *path.last()?;
        let siblings = siblings_mut(items, path)?;
        let other = if down {
            index + 1
        } else {
            index.checked_sub(1)?
        };
        if other >= siblings.len() {
            return None;
        }
        siblings.swap(index, other);
        let mut moved = path.to_vec();
        *moved.last_mut()? = other;
        Some(EditOutcome {
            selected: Some(moved),
            op: EditOp::Shift {
                path: path.to_vec(),
                down,
            },
        })
    }

    /// Nests the entry as the last child of the sibling before it.
    pub fn indent(items: &mut Vec<Value>, path: &[usize]) -> Option<EditOutcome> {
        let index = *path.last()?;
        let before = index.checked_sub(1)?;
        let siblings = siblings_mut(items, path)?;
        let entry = siblings.remove(index);
        let target = siblings[before]["items"].as_array_mut();
        let Some(target) = target else {
            siblings.insert(index, entry);
            return None;
        };
        target.push(entry);
        let mut nested = path.to_vec();
        *nested.last_mut()? = before;
        nested.push(target.len() - 1);
        Some(EditOutcome {
            selected: Some(nested.clone()),
            op: EditOp::Indent {
                from: path.to_vec(),
                to: nested,
            },
        })
    }

    /// Takes the entry out of its parent, right after it.
    pub fn outdent(items: &mut Vec<Value>, path: &[usize]) -> Option<EditOutcome> {
        if path.len() < 2 {
            return None;
        }
        let parent = &path[..path.len() - 1];
        let entry = siblings_mut(items, path)?.remove(*path.last()?);
        let parent_index = *parent.last()?;
        siblings_mut(items, parent)?.insert(parent_index + 1, entry);
        let mut out = parent.to_vec();
        *out.last_mut()? = parent_index + 1;
        Some(EditOutcome {
            selected: Some(out.clone()),
            op: EditOp::Outdent {
                from: path.to_vec(),
                to: out,
            },
        })
    }
}

fn text(cx: &gpui::App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

enum OutlineSource<'a> {
    /// Editable PDF outline (when `items` is `Some`).
    Pdf {
        key: (u64, u64),
        items: Option<&'a [Value]>,
        ready: bool,
    },
    /// Read-only DjVu outline (SB-B3).
    Djvu {
        key: (u64, u64),
        items: &'a [Value],
    },
    None,
}

impl Viewer {
    fn outline_source(&self) -> OutlineSource<'_> {
        let Some(document) = self.document.as_ref() else {
            return OutlineSource::None;
        };
        match &document.source {
            Source::Djvu(view) => OutlineSource::Djvu {
                key: (document.id, 0),
                items: view.outline.as_slice(),
            },
            Source::Pdf(_) => {
                let Some(edits) = document.edits.as_ref() else {
                    return OutlineSource::Pdf {
                        key: (document.id, 0),
                        items: None,
                        ready: false,
                    };
                };
                OutlineSource::Pdf {
                    key: (document.id, edits.generation()),
                    items: edits.metadata().bookmarks.as_deref(),
                    ready: edits.ready(),
                }
            }
        }
    }

    fn outline(&mut self) -> Option<&mut Outline> {
        self.tab
            .sidebar
            .as_mut()
            .map(|sidebar| &mut sidebar.outline)
    }

    /// Reconciles the outline cache and state against the current document revision.
    /// Returns `(visible_rows, active_path_set, is_djvu)` when the outline is available.
    fn sync_outline(&mut self) -> Option<(Arc<Vec<Row>>, BTreeSet<Path>, bool)> {
        let (source_key, is_djvu, owned_items) =
            match self.outline_source() {
                OutlineSource::Djvu { key, items } => {
                    let needs_rebuild = self.tab.sidebar.as_ref().is_none_or(|s| {
                        s.outline.cache.as_ref().is_none_or(|c| c.source_key != key)
                    });
                    (key, true, needs_rebuild.then(|| items.to_vec()))
                }
                OutlineSource::Pdf {
                    key,
                    items: Some(items),
                    ..
                } => {
                    let needs_rebuild = self.tab.sidebar.as_ref().is_none_or(|s| {
                        s.outline.cache.as_ref().is_none_or(|c| c.source_key != key)
                    });
                    (key, false, needs_rebuild.then(|| items.to_vec()))
                }
                OutlineSource::Pdf { items: None, .. } | OutlineSource::None => {
                    if let Some(outline) = self.outline() {
                        outline.cache = None;
                    }
                    return None;
                }
            };

        let page = self.page;
        let outline = self.outline()?;
        if let Some(items) = owned_items {
            let previous_tree = outline.cache.as_ref().map(|c| &c.tree);
            let tree_changed = previous_tree.is_some_and(|prev| prev != &items);
            let doc_changed = outline
                .cache
                .as_ref()
                .is_some_and(|c| c.source_key.0 != source_key.0);
            let was_local = outline.local_source_key == Some(source_key);
            if was_local {
                outline.local_source_key = None;
            }

            if doc_changed {
                outline.selected = None;
                outline.rename = None;
                outline.active = None;
                outline.expanded.clear();
                outline.display = DisplayMode::default();
            } else if tree_changed && !was_local {
                // External outline edit (Undo/Redo, linked view, or agent MCP):
                // keep a pending rename attached to its moved bookmark (§7 C7), otherwise
                // drop a stale positional selection (SB-B6).
                if let Some(rename) = outline.rename.as_mut() {
                    if let Some((new_path, target)) = relocate_identity(&items, &rename.target)
                        .and_then(|path| Some((path.clone(), capture_identity(&items, &path)?)))
                    {
                        rename.path = new_path.clone();
                        rename.target = target;
                        outline.selected = Some(new_path);
                    } else {
                        outline.rename = None;
                        outline.selected = None;
                    }
                } else {
                    outline.selected = None;
                }
                // Keep only opened paths that still name a parent node in the new tree.
                let valid_parents = all_parent_paths(&items);
                outline.expanded.retain(|path| valid_parents.contains(path));
                if outline
                    .active
                    .as_ref()
                    .is_some_and(|p| entry_at(&items, p).is_none())
                {
                    outline.active = None;
                }
            }

            if tree_changed || outline.cache.is_none() || doc_changed {
                let page_index = PageIndex::build(&items);
                outline.cache = Some(OutlineCache {
                    source_key,
                    parents: all_parent_paths(&items),
                    tree: items,
                    shown_for: Default::default(),
                    rows: Default::default(),
                    page_index,
                });
            } else if let Some(cache) = outline.cache.as_mut() {
                // Only non-bookmark edits (e.g. annotations) bumped the generation: keep state.
                cache.source_key = source_key;
            }
        }

        let cache = outline.cache.as_mut()?;
        let active_paths = cache
            .page_index
            .active_path_set(page, outline.active.as_ref());
        // A pending rename stays in view even when the page moves on.
        let mut current = active_paths.clone();
        if let Some(rename) = &outline.rename {
            current.extend(ancestors(&rename.path));
        }
        let shown_for = (outline.display, outline.expanded.clone(), current);
        if cache.rows.is_empty() || cache.shown_for != shown_for {
            let (display, expanded, current) = &shown_for;
            outline.collapsed = cache
                .parents
                .iter()
                .filter(|path| match display {
                    DisplayMode::ExpandAll => false,
                    DisplayMode::ExpandCurrentPath => {
                        !current.contains(*path) && !expanded.contains(*path)
                    }
                    DisplayMode::TopLevelOnly => !expanded.contains(*path),
                })
                .cloned()
                .collect();
            cache.rows = Arc::new(rows(&cache.tree, &outline.collapsed));
            cache.shown_for = shown_for;
        }
        Some((cache.rows.clone(), active_paths, is_djvu))
    }

    /// Scrolls the virtualized bookmark list so `selected` is visible (SB-B5).
    fn scroll_selected_bookmark_into_view(&mut self) {
        let Some((shown, _, _)) = self.sync_outline() else {
            return;
        };
        let Some(selected) = self.selected_bookmark() else {
            return;
        };
        if let Some(index) = shown.iter().position(|row| row.path == selected)
            && let Some(outline) = self.outline()
        {
            outline
                .scroll
                .scroll_to_item(index, ScrollStrategy::Nearest);
        }
    }

    /// Applies one outline edit as an undoable metadata change of the shared document.
    fn edit_outline(
        &mut self,
        name: &'static str,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Vec<Value>) -> Option<EditOutcome>,
    ) {
        if self.editor.blocked() {
            return;
        }
        let Some((doc, mut edits)) = self.edit_snapshot() else {
            return;
        };
        let doc_id = doc.id;
        let mut next = edits.metadata().clone();
        let Some(items) = next.bookmarks.as_mut() else {
            self.editor.feedback_key("bookmarks.unavailable");
            cx.notify();
            return;
        };
        let Some(outcome) = change(items) else {
            return;
        };
        match edits.set_metadata(next) {
            Ok(true) => {
                let new_gen = edits.generation();
                self.commit_edits(edits, cx);
                if let Some(outline) = self.outline() {
                    outline.selected = outcome.selected.clone();
                    // Opened branches follow the edit (SB-B4), and its result stays in view.
                    outline.expanded = remap_paths(&outline.expanded, &outcome.op);
                    if let Some(path) = &outcome.selected {
                        outline.expanded.extend(ancestors(path));
                    }
                    outline.local_source_key = Some((doc_id, new_gen));
                }
                self.scroll_selected_bookmark_into_view();
                self.record(json!({"event": "bookmarks-edited", "edit": name}));
            }
            Ok(false) => {}
            Err(error) => self.editor.feedback(error.message),
        }
        cx.notify();
    }

    fn selected_bookmark(&self) -> Option<Path> {
        self.tab
            .sidebar
            .as_ref()?
            .outline
            .selected
            .clone()
            .filter(|p| !p.is_empty())
    }

    /// Makes zero-based `page` the one the document opens on (`None`: the default, page 1).
    pub(super) fn set_opening_page(&mut self, page: Option<u32>, cx: &mut Context<Self>) {
        let Some((_, mut edits)) = self.edit_snapshot() else {
            return;
        };
        let mut next = edits.metadata().clone();
        if next.opening.is_none() {
            return;
        }
        next.opening = Some(crate::history::metadata::Opening(
            page.filter(|page| *page > 0),
        ));
        if let Ok(true) = edits.set_metadata(next) {
            self.commit_edits(edits, cx);
            self.record(json!({"event": "opening-page-set", "page": page.map(|page| page + 1)}));
        }
        cx.notify();
    }

    /// Appends a new bookmark for the current page at the top level regardless of selection
    /// (§7 C7 Second review).
    pub(super) fn add_top_level_bookmark(&mut self, cx: &mut Context<Self>) {
        let page = self.page.saturating_sub(1) as u32;
        let title = text(cx, "bookmarks.newBookmark");
        self.edit_outline("add", cx, |items| {
            edit::add(items, None, new_entry(&title, page))
        });
    }

    /// Inserts a new bookmark for the current page after the selected entry, or at the top level.
    pub(super) fn add_bookmark(&mut self, cx: &mut Context<Self>) {
        let page = self.page.saturating_sub(1) as u32;
        let title = text(cx, "bookmarks.newBookmark");
        let after = self.selected_bookmark();
        self.edit_outline("add", cx, |items| {
            edit::add(items, after.as_deref(), new_entry(&title, page))
        });
    }

    pub(super) fn bookmark_edit_mode(&self) -> bool {
        self.tab
            .sidebar
            .as_ref()
            .is_some_and(|s| s.outline.edit_mode)
    }

    pub(super) fn toggle_bookmark_edit_mode(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(outline) = self.outline() else {
            return;
        };
        outline.edit_mode = !outline.edit_mode;
        if !outline.edit_mode {
            outline.rename = None;
            self.close_menu(window, cx);
        }
        cx.notify();
    }

    pub(super) fn bookmark_menu_state(
        &mut self,
        path: &[usize],
    ) -> Option<(bool, bool, Option<String>, bool)> {
        let (_, _, is_djvu) = self.sync_outline()?;
        let editable = !is_djvu && self.editable();
        let entry = self
            .tab
            .sidebar
            .as_ref()?
            .outline
            .cache
            .as_ref()
            .and_then(|cache| entry_at(&cache.tree, path))?;
        let bold = entry["bold"].as_bool().unwrap_or(false);
        let italic = entry["italic"].as_bool().unwrap_or(false);
        let color = shown_color(entry);
        Some((bold, italic, color, editable))
    }

    /// The bookmark now at `path`, for a choice that applies to it later.
    pub(super) fn bookmark_identity(&mut self, path: &[usize]) -> Option<BookmarkIdentity> {
        self.sync_outline()?;
        let cache = self.tab.sidebar.as_ref()?.outline.cache.as_ref()?;
        capture_identity(&cache.tree, path)
    }

    pub(super) fn apply_bookmark_choice(
        &mut self,
        target: BookmarkIdentity,
        choice: super::context_menu::BookmarkChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::context_menu::BookmarkChoice::*;
        let _ = self.sync_outline();
        let Some(path) = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|sidebar| sidebar.outline.cache.as_ref())
            .and_then(|cache| relocate_identity(&cache.tree, &target))
        else {
            return;
        };
        let page = self.page.saturating_sub(1) as u32;
        let title = text(cx, "bookmarks.newBookmark");
        match choice {
            Edit => {
                if let Some(outline) = self.outline() {
                    outline.selected = Some(path);
                }
                self.start_rename(window, cx);
            }
            AddSiblingAbove => {
                self.edit_outline("add-before", cx, |items| {
                    edit::add_before(items, &path, new_entry(&title, page))
                });
            }
            AddSiblingBelow => {
                self.edit_outline("add", cx, |items| {
                    edit::add(items, Some(&path), new_entry(&title, page))
                });
            }
            AddChild => {
                self.edit_outline("add-child", cx, |items| {
                    edit::add_child(items, &path, new_entry(&title, page))
                });
            }
            ToggleBold => {
                self.edit_outline("bold", cx, |items| edit::toggle_flag(items, &path, "bold"));
            }
            ToggleItalic => {
                self.edit_outline("italic", cx, |items| {
                    edit::toggle_flag(items, &path, "italic")
                });
            }
            SetColor(color) => {
                self.edit_outline("color", cx, |items| edit::set_color(items, &path, color));
            }
            Remove => {
                self.edit_outline("remove", cx, |items| edit::remove(items, &path));
            }
        }
    }

    fn remove_bookmark(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.selected_bookmark() {
            self.edit_outline("remove", cx, |items| edit::remove(items, &path));
        }
    }

    fn move_bookmark(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(path) = self.selected_bookmark() else {
            return;
        };
        let name = match key {
            "up" | "down" => "move",
            "right" => "indent",
            _ => "outdent",
        };
        let key = key.to_owned();
        self.edit_outline(name, cx, |items| match key.as_str() {
            "up" => edit::shift(items, &path, false),
            "down" => edit::shift(items, &path, true),
            "right" => edit::indent(items, &path),
            _ => edit::outdent(items, &path),
        });
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        let Some(path) = self.selected_bookmark() else {
            return;
        };
        let _ = self.sync_outline();
        let Some((title, target)) = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|s| s.outline.cache.as_ref())
            .and_then(|cache| {
                let entry = entry_at(&cache.tree, &path)?;
                let title = entry["title"].as_str()?.to_owned();
                let target = capture_identity(&cache.tree, &path)?;
                Some((title, target))
            })
        else {
            return;
        };
        let field = cx.new(|cx| Field::sidebar(&title, cx));
        window.focus(&field.focus_handle(cx), cx);
        if let Some(outline) = self.outline() {
            outline.rename = Some(RenameState {
                path,
                field,
                target,
            });
        }
        cx.notify();
    }

    fn finish_rename(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Reconcile before taking the rename so a linked-view change moves `rename.path` first.
        let _ = self.sync_outline();
        let Some(rename) = self.outline().and_then(|outline| outline.rename.take()) else {
            return;
        };
        let title = rename.field.read(cx).text().trim().to_owned();
        if let Some(sidebar) = &self.tab.sidebar {
            window.focus(&sidebar.focuses.outline, cx);
        }
        if commit && !title.is_empty() {
            let path = rename.path;
            self.edit_outline("rename", cx, |items| edit::rename(items, &path, &title));
        }
        cx.notify();
    }

    /// Opens or closes one branch. As in Stable, that hands expansion to the reader: what
    /// shows open now stays open, and only this branch changes.
    fn set_expanded(&mut self, path: &Path, open: bool, cx: &mut Context<Self>) {
        let _ = self.sync_outline();
        let Some(outline) = self.outline() else {
            return;
        };
        let Some(cache) = outline.cache.as_ref() else {
            return;
        };
        if outline.collapsed.contains(path) != open {
            return;
        }
        let mut expanded: BTreeSet<Path> = cache
            .parents
            .difference(&outline.collapsed)
            .cloned()
            .collect();
        if open {
            expanded.insert(path.clone());
        } else {
            expanded.remove(path);
        }
        outline.display = DisplayMode::TopLevelOnly;
        outline.expanded = expanded;
        cx.notify();
    }

    fn toggle_collapsed(&mut self, path: &Path, cx: &mut Context<Self>) {
        let open = self
            .outline()
            .is_some_and(|outline| outline.collapsed.contains(path));
        self.set_expanded(path, open, cx);
    }

    fn set_display_mode(&mut self, mode: DisplayMode, cx: &mut Context<Self>) {
        let Some(outline) = self.outline() else {
            return;
        };
        outline.display = mode;
        if mode == DisplayMode::TopLevelOnly {
            outline.expanded.clear();
        }
        cx.notify();
    }

    fn go_to_bookmark(&mut self, row: &Row, cx: &mut Context<Self>) {
        if let Some(page) = row.page {
            if let Some(outline) = self.outline() {
                outline.active = Some(row.path.clone());
            }
            match row.page_y_ratio {
                Some(ratio) if ratio > 0.0 => self.reveal_at(page as usize + 1, ratio, cx),
                _ => self.sidebar_jump(page as usize + 1, cx),
            }
            self.record(json!({
                "event": "bookmark-followed",
                "page": page + 1,
                "pageYRatio": row.page_y_ratio,
            }));
        } else if let Some(action) = &row.external_action {
            // SB-B2: URI bookmarks open only approved external URLs (handoff 8, A2);
            // GoToR and Launch remain inert.
            if let Some(url) = approved_external_url(action) {
                cx.open_url(url.as_str());
                self.record(json!({
                    "event": "bookmark-uri-opened",
                    "url": url.as_str(),
                }));
            }
        }
    }

    fn outline_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .tab
            .sidebar
            .as_ref()
            .is_some_and(|s| s.outline.rename.is_some())
        {
            return;
        }
        let Some((shown, _, is_djvu)) = self.sync_outline() else {
            return;
        };
        if !is_djvu && self.bookmark_edit_mode() && super::context_menu::is_context_menu_key(event)
        {
            if let Some(path) = self.selected_bookmark() {
                let anchor = self.bookmark_keyboard_anchor(window);
                self.bookmark_context_menu(path, anchor, window, cx);
                cx.stop_propagation();
            }
            return;
        }
        let m = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let current = self
            .selected_bookmark()
            .and_then(|path| shown.iter().position(|row| row.path == path));
        let select = |viewer: &mut Self, index: usize| {
            if let Some(outline) = viewer.outline() {
                outline.selected = shown.get(index).map(|row| row.path.clone());
                if index < shown.len() {
                    outline
                        .scroll
                        .scroll_to_item(index, ScrollStrategy::Nearest);
                }
            }
            viewer.rested = false;
        };
        match key {
            "up" | "down" | "left" | "right" if !is_djvu && m.alt && !m.control && !m.platform => {
                self.move_bookmark(key, cx)
            }
            "down" if !m.modified() => {
                if !shown.is_empty() {
                    select(
                        self,
                        current.map_or(0, |i| (i + 1).min(shown.len().saturating_sub(1))),
                    );
                }
            }
            "up" if !m.modified() => {
                if !shown.is_empty() {
                    select(self, current.map_or(0, |i| i.saturating_sub(1)));
                }
            }
            "home" if !m.modified() => {
                if !shown.is_empty() {
                    select(self, 0);
                }
            }
            "end" if !m.modified() => {
                if !shown.is_empty() {
                    select(self, shown.len().saturating_sub(1));
                }
            }
            "right" | "left" if !m.modified() => {
                if let Some(row) = current
                    .and_then(|i| shown.get(i))
                    .filter(|row| row.children)
                {
                    self.set_expanded(&row.path.clone(), key == "right", cx);
                }
            }
            "enter" if !m.modified() => {
                if let Some(row) = current.and_then(|i| shown.get(i)).cloned() {
                    self.go_to_bookmark(&row, cx);
                }
            }
            "f2" if !is_djvu && !m.modified() => self.start_rename(window, cx),
            "delete" if !is_djvu && !m.modified() => self.remove_bookmark(cx),
            "insert" if !is_djvu && !m.modified() => self.add_bookmark(cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The Bookmarks tab's body.
    pub(super) fn bookmarks_element(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let strings = active.strings.clone();
        let tokens = if active.dark {
            crate::ui::tokens::DARK
        } else {
            crate::ui::tokens::LIGHT
        };
        let synced = self.sync_outline();
        let Some(sidebar) = self.tab.sidebar.as_ref() else {
            return div().into_any_element();
        };
        let focus = sidebar.focuses.outline.clone();
        let scroll = sidebar.outline.scroll.clone();
        let selected = sidebar.outline.selected.clone().filter(|p| !p.is_empty());
        let rename = sidebar.outline.rename.clone();
        let collapsed = sidebar.outline.collapsed.clone();
        let display = sidebar.outline.display;

        let Some((shown, active_paths, is_djvu)) = synced else {
            let unavailable = matches!(
                self.outline_source(),
                OutlineSource::Pdf { ready: true, .. }
            );
            let show_loading = self.bookmarks_loading.active(!unavailable, cx);
            let message = if unavailable {
                Some("bookmarks.unavailable")
            } else if show_loading {
                Some("bookmarks.loading")
            } else {
                None
            };
            return div()
                .id("bookmarks-empty")
                .role(Role::Status)
                .text_sm()
                .text_color(theme.muted)
                .children(message.map(|key| strings.text(key).to_owned()))
                .into_any_element();
        };
        self.bookmarks_loading.active(false, cx);

        let editable = !is_djvu && self.editable();
        let icon_button =
            |id: &'static str, key: &'static str, icon_name: &'static str, enabled: bool| {
                crate::ui::IconButton::new(id, icon_name, strings.text(key).to_owned())
                    .size(px(32. * scale))
                    .icon_size(px(16. * scale))
                    .radius(px(crate::ui::tokens::CONTROL_RADIUS))
                    .disabled(!enabled)
            };
        let text_button = |id: &'static str, key: &'static str, enabled: bool| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(strings.text(key).to_owned())
                .px_2()
                .py_1()
                .rounded_md()
                .text_sm()
                .border_1()
                .border_color(theme.border)
                .when(!enabled, |b| b.opacity(0.45))
                .when(enabled, |b| {
                    b.cursor_pointer().hover(move |s| s.bg(theme.selected))
                })
                .child(strings.text(key).to_owned())
        };
        let has_selection = selected.is_some();
        let display_group = div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                icon_button(
                    "bookmark-top-level",
                    "bookmarks.topLevelOnly",
                    "ph:rows",
                    !shown.is_empty(),
                )
                .selected(display == DisplayMode::TopLevelOnly)
                .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                    viewer.set_display_mode(DisplayMode::TopLevelOnly, cx);
                })),
            )
            .child(
                icon_button(
                    "bookmark-expand-all",
                    "bookmarks.expandAll",
                    "ph:tree-view",
                    !shown.is_empty(),
                )
                .selected(display == DisplayMode::ExpandAll)
                .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                    viewer.set_display_mode(DisplayMode::ExpandAll, cx);
                })),
            )
            .child(
                icon_button(
                    "bookmark-expand-current",
                    "bookmarks.expandCurrentPath",
                    "ph:crosshair-simple",
                    !shown.is_empty(),
                )
                .selected(display == DisplayMode::ExpandCurrentPath)
                .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                    viewer.set_display_mode(DisplayMode::ExpandCurrentPath, cx);
                })),
            );
        let mut controls = div()
            .id("bookmark-controls")
            .role(Role::Toolbar)
            .aria_label(strings.text("bookmarks.controls").to_owned())
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_6()
            .gap_y_1()
            .px_1()
            .pb_2()
            .border_b_1()
            .border_color(theme.border)
            .child(display_group);
        if !is_djvu {
            let edit_mode = self.bookmark_edit_mode();
            let (edit_mode_key, edit_mode_icon) = if edit_mode {
                ("bookmarks.exitEditMode", "ph:pencil-simple-line")
            } else {
                ("bookmarks.enterEditMode", "ph:pencil")
            };
            let mut actions = div().ml_auto().flex().items_center().gap_1();
            if edit_mode {
                actions = actions
                    // The slot stays while nothing is selected, so selecting never
                    // moves the toolbar.
                    .child(
                        div().when(!has_selection, |slot| slot.invisible()).child(
                            icon_button(
                                "bookmark-remove",
                                "bookmarks.removeBookmark",
                                "ph:trash",
                                editable && has_selection,
                            )
                            .icon_color(theme.error)
                            .on_click(cx.listener(
                                |viewer, _: &ClickEvent, _, cx| viewer.remove_bookmark(cx),
                            )),
                        ),
                    )
                    .child(
                        icon_button("bookmark-add", "bookmarks.addTopLevel", "ph:plus", editable)
                            .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                viewer.add_top_level_bookmark(cx)
                            })),
                    );
            }
            controls = controls.child(
                actions.child(
                    icon_button(
                        "bookmark-edit-mode",
                        edit_mode_key,
                        edit_mode_icon,
                        editable,
                    )
                    .selected(edit_mode)
                    .on_click(cx.listener(
                        |viewer, _: &ClickEvent, window, cx| {
                            viewer.toggle_bookmark_edit_mode(window, cx)
                        },
                    )),
                ),
            );
        }

        let count = shown.len();
        let container = div()
            .id("bookmarks")
            .key_context("BookmarkTree")
            .role(Role::Tree)
            .aria_label(strings.text("sidebar.bookmarks").to_owned())
            .track_focus(&focus)
            .on_key_down(cx.listener(Self::outline_key))
            .on_action(cx.listener(|viewer, _: &field::CommitSearch, window, cx| {
                if viewer
                    .tab
                    .sidebar
                    .as_ref()
                    .is_some_and(|s| s.outline.rename.is_some())
                {
                    viewer.finish_rename(true, window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                if viewer
                    .tab
                    .sidebar
                    .as_ref()
                    .is_some_and(|s| s.outline.rename.is_some())
                {
                    viewer.finish_rename(false, window, cx);
                    cx.stop_propagation();
                }
            }))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0();

        let body = if count == 0 {
            let mut empty = div()
                .id("bookmarks-empty")
                .flex()
                .flex_col()
                .gap_2()
                .p_2()
                .text_sm()
                .text_color(theme.muted)
                .child(strings.text("bookmarks.noBookmarks").to_owned());
            if editable && self.bookmark_edit_mode() {
                empty = empty.child(
                    text_button("bookmark-add-first", "bookmarks.addFirst", true).on_click(
                        cx.listener(|viewer, _: &ClickEvent, _, cx| {
                            viewer.add_top_level_bookmark(cx)
                        }),
                    ),
                );
            }
            container.child(empty)
        } else {
            let entity = cx.entity();
            // `--bookmark-row-height`.
            let row_height = px(42. * scale);
            let color = |value: u32| -> gpui::Hsla { gpui::rgba(value).into() };
            let chosen_bg = color(tokens.choice_selected_bg);
            let chosen_border = color(tokens.choice_selected_border);
            let edit_mode = self.bookmark_edit_mode();
            // Only the current entry is marked, not the chain above it.
            let current = active_paths.iter().max_by_key(|path| path.len()).cloned();
            let list = uniform_list("bookmarks-rows", count, {
                let shown = shown.clone();
                let focus = focus.clone();
                let selected = selected.clone();
                let rename = rename.clone();
                let collapsed = collapsed.clone();
                let strings = strings.clone();
                move |range, window, _cx| {
                    range
                        .filter_map(|index| {
                            let row = shown.get(index)?;
                            let on = selected.as_ref() == Some(&row.path);
                            let is_current = current.as_ref() == Some(&row.path);
                            let is_collapsed = collapsed.contains(&row.path);
                            let renaming = rename
                                .as_ref()
                                .filter(|r| r.path == row.path)
                                .map(|r| r.field.clone());
                            let label = match row.page {
                                Some(page) => format!("{} · {}", row.title, page + 1),
                                None => match &row.external_action {
                                    Some(ExternalAction::GoToR(Some(target))) => format!(
                                        "{} · {}",
                                        row.title,
                                        strings
                                            .text("bookmarks.remoteDocumentTarget")
                                            .replace("{target}", target)
                                    ),
                                    Some(ExternalAction::Launch(Some(target))) => format!(
                                        "{} · {}",
                                        row.title,
                                        strings
                                            .text("bookmarks.launchTarget")
                                            .replace("{target}", target)
                                    ),
                                    _ => row.title.clone(),
                                },
                            };
                            let clicked = row.clone();
                            let right_path = row.path.clone();
                            let toggle_path = row.path.clone();
                            let entity_click = entity.clone();
                            let entity_right = entity.clone();
                            let entity_toggle = entity.clone();
                            let focus_down = focus.clone();
                            let focus_right = focus.clone();
                            let chevron = if row.children {
                                let glyph = if is_collapsed {
                                    "ph:caret-right"
                                } else {
                                    "ph:caret-down"
                                };
                                let chevron_label = strings.text(if is_collapsed {
                                    "bookmarks.expand"
                                } else {
                                    "bookmarks.collapse"
                                });
                                div()
                                    .id(("bookmark-toggle", index))
                                    .role(Role::Button)
                                    .aria_label(chevron_label.to_owned())
                                    .size(px(25.6 * scale))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .on_click(move |_: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        entity_toggle.update(cx, |viewer, cx| {
                                            viewer.toggle_collapsed(&toggle_path, cx);
                                        });
                                    })
                                    .child(
                                        gpui::svg()
                                            .path(glyph)
                                            .size(px(16. * scale))
                                            .text_color(theme.muted),
                                    )
                                    .into_any_element()
                            } else {
                                div().w(px(25.6 * scale)).flex_none().into_any_element()
                            };
                            let entry = div()
                                .id(("bookmark", index))
                                .role(Role::TreeItem)
                                .aria_label(SharedString::from(label))
                                .aria_selected(on)
                                .when(row.children, |d| d.aria_expanded(!is_collapsed))
                                .when(on, |d| d.aria_active_descendant())
                                .relative()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .h_full()
                                .flex()
                                .items_center()
                                .gap(px(5.6 * scale))
                                // Stable's 1 px border, 2 px at the start, then 4 px.
                                .pl(px(5. * scale))
                                .pr(px(4. * scale))
                                .rounded(px(crate::ui::tokens::CONTROL_RADIUS))
                                .border_1()
                                .border_color(gpui::transparent_black())
                                .text_size(gpui::rems(0.8125))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .cursor_pointer()
                                .hover(move |s| s.bg(theme.hover))
                                .when(is_current, |d| {
                                    d.bg(theme.selected).text_color(theme.primary).child(
                                        div()
                                            .absolute()
                                            .left_0()
                                            .top_0()
                                            .bottom_0()
                                            .w(px(2. * scale))
                                            .bg(theme.primary),
                                    )
                                })
                                .when(on && edit_mode, |d| {
                                    d.bg(chosen_bg).border_color(chosen_border)
                                })
                                // Read mode shows the row the arrow keys are on.
                                .when(
                                    on && !edit_mode
                                        && focus.is_focused(window)
                                        && window.last_input_was_keyboard(),
                                    |d| d.border_color(theme.primary),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    move |_: &MouseDownEvent, window, cx| {
                                        window.focus(&focus_down, cx);
                                    },
                                )
                                .on_mouse_down(
                                    MouseButton::Right,
                                    move |event: &MouseDownEvent, window, cx| {
                                        let path = right_path.clone();
                                        let position = event.position;
                                        entity_right.update(cx, |viewer, cx| {
                                            // Match Stable `DocumentBookmarkTreeItem.vue:182`:
                                            // open outline actions only in Edit Mode; in read
                                            // mode right-click does nothing.
                                            if !viewer.bookmark_edit_mode() {
                                                return;
                                            }
                                            window.prevent_default();
                                            cx.stop_propagation();
                                            window.focus(&focus_right, cx);
                                            if let Some(outline) = viewer.outline() {
                                                outline.selected = Some(path.clone());
                                            }
                                            viewer
                                                .bookmark_context_menu(path, position, window, cx);
                                        });
                                    },
                                )
                                .on_click(move |_: &ClickEvent, _, cx| {
                                    let clicked = clicked.clone();
                                    entity_click.update(cx, |viewer, cx| {
                                        if let Some(outline) = viewer.outline() {
                                            outline.selected = Some(clicked.path.clone());
                                        }
                                        viewer.go_to_bookmark(&clicked, cx);
                                        cx.notify();
                                    });
                                })
                                .child(chevron);
                            let entry = match renaming {
                                Some(field) => entry.child(field),
                                None => entry.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .when(row.bold, |d| {
                                            d.font_weight(gpui::FontWeight::SEMIBOLD)
                                        })
                                        .when(row.italic, |d| d.italic())
                                        .when_some(row.color, |d, color| d.text_color(color))
                                        .child(row.title.clone()),
                                ),
                            };
                            let indent = (16. * row.depth as f32).min(80.);
                            Some(
                                div()
                                    .w_full()
                                    .h(row_height)
                                    .flex()
                                    .pl(px((15. + indent) * scale))
                                    .pr(px(15. * scale))
                                    .child(entry)
                                    .into_any_element(),
                            )
                        })
                        .collect()
                }
            })
            .track_scroll(&scroll)
            .flex_1()
            .min_h_0();
            container.child(list)
        };

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .flex_1()
            .min_h_0()
            .child(controls)
            .child(body)
            .into_any_element()
    }
}

fn approved_external_url(action: &ExternalAction) -> Option<url::Url> {
    match action {
        ExternalAction::Uri(raw) => crate::selection::external_url(raw),
        ExternalAction::GoToR(_) | ExternalAction::Launch(_) => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DisplayMode {
    TopLevelOnly,
    ExpandAll,
    /// Stable's starting view.
    #[default]
    ExpandCurrentPath,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Vec<Value> {
        vec![
            json!({"title": "One", "pageIndex": 0, "items": [
                {"title": "One.a", "pageIndex": 1, "items": []}]}),
            json!({"title": "Two", "pageIndex": 2, "items": []}),
        ]
    }

    fn titles(items: &[Value]) -> Vec<(usize, String)> {
        rows(items, &BTreeSet::new())
            .into_iter()
            .map(|row| (row.depth, row.title))
            .collect()
    }

    #[test]
    fn rows_follow_the_tree_and_collapse() {
        let items = tree();
        assert_eq!(
            titles(&items),
            [(0, "One".into()), (1, "One.a".into()), (0, "Two".into())]
        );
        let collapsed = BTreeSet::from([vec![0]]);
        assert_eq!(rows(&items, &collapsed).len(), 2);
    }

    #[test]
    fn edits_add_rename_move_nest_and_remove() {
        let mut items = tree();
        assert_eq!(
            edit::add(&mut items, Some(&[0, 0]), new_entry("New", 4))
                .unwrap()
                .selected,
            Some(vec![0, 1])
        );
        assert_eq!(
            edit::rename(&mut items, &[0, 1], "Renamed")
                .unwrap()
                .selected,
            Some(vec![0, 1])
        );
        assert!(edit::rename(&mut items, &[0, 1], "Renamed").is_none());
        assert_eq!(
            edit::shift(&mut items, &[0, 1], false).unwrap().selected,
            Some(vec![0, 0])
        );
        assert!(edit::shift(&mut items, &[0, 0], false).is_none());
        assert_eq!(
            edit::outdent(&mut items, &[0, 0]).unwrap().selected,
            Some(vec![1])
        );
        assert_eq!(
            titles(&items),
            [
                (0, "One".into()),
                (1, "One.a".into()),
                (0, "Renamed".into()),
                (0, "Two".into())
            ]
        );
        assert_eq!(
            edit::indent(&mut items, &[2]).unwrap().selected,
            Some(vec![1, 0])
        );
        assert!(edit::indent(&mut items, &[0]).is_none());
        assert_eq!(
            edit::remove(&mut items, &[1, 0]).unwrap().selected,
            Some(vec![1])
        );
        assert_eq!(
            titles(&items),
            [
                (0, "One".into()),
                (1, "One.a".into()),
                (0, "Renamed".into())
            ]
        );
        assert_eq!(
            edit::add(&mut items, None, new_entry("Last", 0))
                .unwrap()
                .selected,
            Some(vec![2])
        );
    }

    #[test]
    fn add_top_level_appends_to_root_even_after_deleting_last_root() {
        let mut items = vec![new_entry("Only", 0)];
        let removed = edit::remove(&mut items, &[0]).unwrap();
        // Deleting the last root leaves no selection (never `Some(vec![])`).
        assert_eq!(removed.selected, None);
        assert!(items.is_empty());

        // Appending after deleting the last root succeeds and selects `[0]`.
        let added = edit::add(&mut items, None, new_entry("First Again", 2)).unwrap();
        assert_eq!(added.selected, Some(vec![0]));
        assert_eq!(items[0]["pageYRatio"], 0.0);

        // Passing an empty slice also appends cleanly to the root.
        let second = edit::add(&mut items, Some(&[]), new_entry("Second", 3)).unwrap();
        assert_eq!(second.selected, Some(vec![1]));
    }

    #[test]
    fn collapse_state_remaps_through_every_edit() {
        let mut items = vec![
            json!({"title": "A", "pageIndex": 0, "items": [
                {"title": "A.1", "pageIndex": 0, "items": []}
            ]}),
            json!({"title": "B", "pageIndex": 1, "items": [
                {"title": "B.1", "pageIndex": 1, "items": []}
            ]}),
            json!({"title": "C", "pageIndex": 2, "items": [
                {"title": "C.1", "pageIndex": 2, "items": []}
            ]}),
        ];
        // Collapse B ([1]) and C ([2]).
        let mut collapsed = BTreeSet::from([vec![1], vec![2]]);

        // Insert after A ([0]) -> shifts B to [2] and C to [3].
        let out = edit::add(&mut items, Some(&[0]), new_entry("Inserted", 0)).unwrap();
        collapsed = remap_paths(&collapsed, &out.op);
        assert_eq!(collapsed, BTreeSet::from([vec![2], vec![3]]));

        // Move B ([2]) up to [1] -> swaps [2] with [1].
        let out = edit::shift(&mut items, &[2], false).unwrap();
        collapsed = remap_paths(&collapsed, &out.op);
        assert_eq!(collapsed, BTreeSet::from([vec![1], vec![3]]));

        // Indent B ([1]) under A ([0]) -> B becomes [0, 1], C shifts from [3] to [2].
        let out = edit::indent(&mut items, &[1]).unwrap();
        collapsed = remap_paths(&collapsed, &out.op);
        assert_eq!(collapsed, BTreeSet::from([vec![0, 1], vec![2]]));

        // Outdent B ([0, 1]) -> B becomes [1], C shifts from [2] to [3].
        let out = edit::outdent(&mut items, &[0, 1]).unwrap();
        collapsed = remap_paths(&collapsed, &out.op);
        assert_eq!(collapsed, BTreeSet::from([vec![1], vec![3]]));

        // Remove Inserted ([2]) -> B stays [1], C shifts back to [2].
        let out = edit::remove(&mut items, &[2]).unwrap();
        collapsed = remap_paths(&collapsed, &out.op);
        assert_eq!(collapsed, BTreeSet::from([vec![1], vec![2]]));
    }

    #[test]
    fn active_bookmark_path_tracks_current_page_and_ancestors() {
        let items = vec![
            json!({"title": "Part 1", "pageIndex": 0, "items": [
                {"title": "Ch 1", "pageIndex": 0, "items": []},
                {"title": "Ch 2", "pageIndex": 3, "items": [
                    {"title": "Sec 2.1", "pageIndex": 5, "items": []}
                ]}
            ]}),
            json!({"title": "Part 2", "pageIndex": 10, "items": []}),
        ];
        let index = PageIndex::build(&items);
        // Page 1 (0-based 0): parent Part 1 wins over child Ch 1 on the same page.
        assert_eq!(index.active_path_set(1, None), BTreeSet::from([vec![0]]));
        // Page 7 (0-based 6): nearest preceding is Sec 2.1 (page 5), path is [0], [0,1], [0,1,0].
        assert_eq!(
            index.active_path_set(7, None),
            BTreeSet::from([vec![0], vec![0, 1], vec![0, 1, 0]])
        );
        // Sticky active bookmark on the same page keeps Ch 1 highlighted.
        assert_eq!(
            index.active_path_set(1, Some(&vec![0, 0])),
            BTreeSet::from([vec![0], vec![0, 0]])
        );
    }

    #[test]
    fn pending_rename_follows_bookmark_across_external_outline_edits() {
        let before = vec![
            json!({"title": "Intro", "pageIndex": 0, "items": []}),
            json!({"title": "Methods", "pageIndex": 2, "pageYRatio": 0.4, "items": []}),
            json!({"title": "Results", "pageIndex": 5, "items": []}),
        ];
        let target = capture_identity(&before, &[1]).unwrap();

        // Another view inserts a new bookmark before Methods and nests Methods under Intro.
        let after = vec![
            json!({"title": "Cover", "pageIndex": 0, "items": []}),
            json!({"title": "Intro", "pageIndex": 0, "items": [
                {"title": "Methods", "pageIndex": 2, "pageYRatio": 0.4, "items": []}
            ]}),
            json!({"title": "Results", "pageIndex": 5, "items": []}),
        ];
        assert_eq!(relocate_identity(&after, &target), Some(vec![1, 0]));

        // If the external view deletes Methods, relocation returns None.
        let deleted = vec![
            json!({"title": "Cover", "pageIndex": 0, "items": []}),
            json!({"title": "Results", "pageIndex": 5, "items": []}),
        ];
        assert_eq!(relocate_identity(&deleted, &target), None);
    }

    #[test]
    fn a_pending_rename_never_moves_to_a_twin_with_another_destination() {
        let link = |uri: &str| {
            json!({"title": "Reference", "pageIndex": null, "items": [],
                "originalAction": {"dict": [["URI", uri]]}})
        };
        let (alpha, beta) = (link("alpha"), link("beta"));
        let target = capture_identity(&[alpha.clone(), beta.clone()], &[0]).unwrap();
        let swapped = [beta.clone(), alpha.clone()];
        assert_eq!(relocate_identity(&swapped, &target), Some(vec![1]));
        assert_eq!(
            relocate_identity(std::slice::from_ref(&beta), &target),
            None
        );

        // Twins that differ only in their children, and identical twins of which one left.
        let parent = |child: &str| json!({"title": "Part", "pageIndex": 1, "items": [{"title": child, "items": []}]});
        let target = capture_identity(&[parent("a"), parent("b")], &[0]).unwrap();
        let swapped = [parent("b"), parent("a")];
        assert_eq!(relocate_identity(&swapped, &target), Some(vec![1]));
        assert_eq!(relocate_identity(&[parent("b")], &target), None);
        let target = capture_identity(&[parent("a"), parent("a")], &[0]).unwrap();
        assert_eq!(relocate_identity(&[parent("a")], &target), None);
    }

    #[gpui::test]
    fn the_outline_opens_on_the_current_path_as_stable_does(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("bookmarks-opening", cx);
        let branch = |title: &str, page: u64| {
            json!({"title": title, "pageIndex": page, "bold": true, "italic": true,
                "color": "#1d4ed8",
                "items": [{"title": format!("{title}.1"), "pageIndex": page, "items": []}]})
        };
        cx.update(|window, cx| {
            let shared = view.read(cx).shared().expect("shared").clone();
            shared.update(cx, |shared, cx| {
                shared.edits.as_mut().expect("edits").import_metadata(
                    crate::history::metadata::Metadata {
                        bookmarks: Some(vec![branch("A", 0), branch("B", 1)]),
                        ..Default::default()
                    },
                );
                cx.notify();
            });
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(crate::viewport::tab::Panel::Bookmarks, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let titles = |viewer: &mut Viewer| {
                    let (rows, _, _) = viewer.sync_outline().expect("outline");
                    rows.iter().map(|r| r.title.clone()).collect::<Vec<_>>()
                };
                assert_eq!(titles(viewer), ["A", "A.1", "B"]);
                let (rows, _, _) = viewer.sync_outline().expect("outline");
                assert!(rows[0].bold && rows[0].italic && rows[0].color.is_some());
                viewer.page = 2;
                assert_eq!(titles(viewer), ["A", "B", "B.1"]);
                // Opening a branch by hand keeps it, and what was open, on any page.
                viewer.toggle_collapsed(&vec![0], cx);
                viewer.page = 1;
                assert_eq!(titles(viewer), ["A", "A.1", "B", "B.1"]);
                viewer.set_display_mode(DisplayMode::TopLevelOnly, cx);
                assert_eq!(titles(viewer), ["A", "B"]);
                viewer.set_display_mode(DisplayMode::ExpandAll, cx);
                assert_eq!(titles(viewer), ["A", "A.1", "B", "B.1"]);
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_black_bookmark_has_no_colour_and_only_hex_is_read() {
        let shown = |color: &str| shown_color(&json!({"color": color}));
        for none in [
            "#000000",
            "#000",
            " #000000 ",
            "red",
            "#12",
            "#1234",
            "#11223344",
            "#gggggg",
            "",
        ] {
            assert_eq!(shown(none), None, "{none:?}");
        }
        assert_eq!(shown("#1D4ED8").as_deref(), Some("#1d4ed8"));
        assert_eq!(shown("#AbC").as_deref(), Some("#aabbcc"));
        assert_eq!(shown_color(&json!({"color": null})), None);
    }

    #[test]
    fn resolves_saved_page_y_ratio_and_external_actions() {
        let items = vec![
            json!({"title": "Mid-page", "pageIndex": 2, "pageYRatio": 0.65, "items": []}),
            json!({
                "title": "Website",
                "pageIndex": null,
                "namedDest": null,
                "originalAction": {"dict": [
                    ["S", {"name": "URI"}],
                    ["URI", {"literal": "https://example.org".as_bytes().to_vec()}]
                ]},
                "items": []
            }),
            json!({
                "title": "Other PDF",
                "pageIndex": null,
                "namedDest": null,
                "originalAction": {"dict": [
                    ["S", {"name": "GoToR"}],
                    ["F", {"literal": "appendix.pdf".as_bytes().to_vec()}]
                ]},
                "items": []
            }),
            json!({
                "title": "Launch App",
                "pageIndex": null,
                "namedDest": null,
                "originalAction": {"dict": [
                    ["S", {"name": "Launch"}],
                    ["F", {"literal": "tool.exe".as_bytes().to_vec()}]
                ]},
                "items": []
            }),
        ];
        let shown = rows(&items, &BTreeSet::new());
        assert_eq!(shown[0].page, Some(2));
        assert_eq!(shown[0].page_y_ratio, Some(0.65));
        assert_eq!(
            shown[1].external_action,
            Some(ExternalAction::Uri("https://example.org".into()))
        );
        assert_eq!(
            shown[2].external_action,
            Some(ExternalAction::GoToR(Some("appendix.pdf".into())))
        );
        assert_eq!(
            shown[3].external_action,
            Some(ExternalAction::Launch(Some("tool.exe".into())))
        );
    }

    #[test]
    fn uri_bookmark_uses_approved_external_url_only() {
        assert_eq!(
            approved_external_url(&ExternalAction::Uri("https://example.org/docs".into()))
                .as_ref()
                .map(url::Url::as_str),
            Some("https://example.org/docs")
        );
        assert_eq!(
            approved_external_url(&ExternalAction::Uri("mailto:reader@example.org".into()))
                .as_ref()
                .map(url::Url::as_str),
            Some("mailto:reader@example.org")
        );
        assert!(
            approved_external_url(&ExternalAction::Uri("javascript:alert(1)".into())).is_none()
        );
        assert!(approved_external_url(&ExternalAction::Uri("file:///etc/passwd".into())).is_none());
        assert!(approved_external_url(&ExternalAction::GoToR(Some("a.pdf".into()))).is_none());
        assert!(approved_external_url(&ExternalAction::Launch(Some("x.exe".into()))).is_none());
    }

    #[test]
    fn large_outline_flattens_and_indexes_cleanly() {
        let items: Vec<Value> = (0..5_000)
            .map(|i| json!({"title": format!("Entry {i}"), "pageIndex": i % 500, "items": []}))
            .collect();
        let shown = rows(&items, &BTreeSet::new());
        assert_eq!(shown.len(), 5_000);
        let index = PageIndex::build(&items);
        assert_eq!(index.sorted_pages.len(), 500);
        assert!(index.resolve_active(250, None).is_some());
    }
}
