//! The Bookmarks tab of the sidebar (M18, section 9.2 "Bookmarks", C7):
//! the document's outline as the history holds it (or a DjVu document's read-only outline), one row
//! per visible entry in a virtualized `uniform_list`. A row takes the view to its page and saved
//! `pageYRatio` without changing zoom; the panel creates, renames, removes, moves and nests PDF
//! entries directly (no edit mode) as undoable metadata edits of the shared document, so a linked
//! view shows them at once (ED09).
//!
//! Keyboard reach: Up, Down, Home and End walk the rows (scrolling the selected row into view),
//! Enter and Space go to the destination, Right and Left expand and collapse, F2 renames, Delete
//! removes (with an Undo offer), Insert adds an entry for the current place after the focused row
//! (or at the root), Alt+Up and Alt+Down move it among its siblings, Alt+Right nests it under the
//! one before, Alt+Left takes it out a level, and Shift+F10 / Menu opens the bookmark menu. An
//! entry keeps its catalog destination, action and style unless the reader changes them; a
//! selected thumbnail never retargets one.
//!
//! Each editable row carries a drag grip (`before`, `after`, `inside` / child, and root-end drops
//! with auto-expand on collapsed parents and edge scrolling) and a trailing `⋯` actions menu
//! trigger shown on hover, on the selected/current row, and with keyboard focus.
use super::{Source, Viewer};
use crate::selection::layer::Destination;
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::{
    field::{self, Field},
    shell::{settings::Settings, theme::Theme},
    ui::TooltipExt,
};
use gpui::{
    AnyElement, ClickEvent, Context, Focusable, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, ScrollStrategy, SharedString, Task,
    UniformListScrollHandle, Window, div, point, prelude::*, px, uniform_list,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
    time::Duration,
};

const BOOKMARK_ROW_HEIGHT: f32 = 42.0;
const BOOKMARK_DRAG_START: f32 = 4.0;
/// The longest name the reader can give a bookmark. A longer one that came with the file stays.
const MAX_TITLE_BYTES: usize = 4_096;
/// Matches Stable's `BOOKMARK_DROP_EDGE_ZONE_RATIO` (`DocumentBookmarkTreeItem.vue`).
const BOOKMARK_DROP_EDGE_ZONE_RATIO: f32 = 0.28;
const BOOKMARK_DRAG_EDGE_ZONE: f32 = 40.0;
const BOOKMARK_AUTO_SCROLL_MAX_STEP: f32 = 20.0;
const BOOKMARK_AUTO_SCROLL_INTERVAL: Duration = Duration::from_millis(16);
const BOOKMARK_AUTO_EXPAND_DELAY: Duration = Duration::from_millis(550);
/// Keep the outline steady for an ordinary double-click. The system interval can be longer.
const DOUBLE_CLICK_TIME: Duration = Duration::from_millis(500);
const BOOKMARK_ACTION_TOOLTIP_DELAY: Duration = Duration::from_millis(800);
use crate::history::metadata::MAX_BOOKMARK_DEPTH;

/// A path of child indexes from the top level to one entry.
pub(super) type Path = Vec<usize>;

/// Which bookmark a pending rename or an open menu choice means, so that an external outline
/// edit (linked view, undo/redo, agent) cannot hand it to another one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BookmarkIdentity {
    /// The entry as captured, with its destination, action and children.
    entry: Value,
    /// How many were identical to it.
    identical: usize,
    /// No other entry shared its own fields, so it stays itself when only its children change.
    unique: bool,
}

/// Where a pending new bookmark will be inserted once confirmed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NewBookmarkPlacement {
    After(Option<Path>),
    Before(Path),
    Child(Path),
}

impl NewBookmarkPlacement {
    fn edit_name(&self) -> &'static str {
        match self {
            Self::After(_) => "add",
            Self::Before(_) => "add-before",
            Self::Child(_) => "add-child",
        }
    }

    fn apply(&self, items: &mut Vec<Value>, entry: Value) -> Option<EditOutcome> {
        match self {
            Self::After(after) => edit::add(items, after.as_deref(), entry),
            Self::Before(before) => edit::add_before(items, before, entry),
            Self::Child(parent) => edit::add_child(items, parent, entry),
        }
    }

    fn relocated(&self, new_anchor: Path) -> Self {
        match self {
            Self::After(_) => Self::After(Some(new_anchor)),
            Self::Before(_) => Self::Before(new_anchor),
            Self::Child(_) => Self::Child(new_anchor),
        }
    }
}

#[derive(Clone)]
pub(super) enum RenameKind {
    Existing(BookmarkIdentity),
    New {
        id: u64,
        placement: NewBookmarkPlacement,
        entry: Value,
        fallback_title: String,
        anchor: Option<BookmarkIdentity>,
    },
}

/// Which bookmark a rendered row targets while a `RenameKind::New` may be spliced into
/// `cache.rows` ahead of `cache.tree`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RowTarget {
    path: Path,
    source_key: (u64, u64),
    // Only menu choices may follow an entry to another generation.
    identity: Option<Arc<BookmarkIdentity>>,
    preview: Option<u64>,
}

#[derive(Clone)]
pub(super) struct RenameState {
    /// Empty while the reader chooses a replacement for a lost target.
    pub path: Path,
    pub field: gpui::Entity<Field>,
    kind: RenameKind,
    _blur: std::rc::Rc<gpui::Subscription>,
}

impl RenameState {
    /// Whether leaving the field would change the document's bookmarks.
    pub(super) fn changed(&self, cx: &gpui::App) -> bool {
        let field = self.field.read(cx);
        if field.is_composing() {
            return false;
        }
        match &self.kind {
            RenameKind::Existing(target) => {
                let title = field.text().trim();
                !title.is_empty() && target.entry["title"] != title
            }
            RenameKind::New { .. } => true,
        }
    }
}

/// Pending Undo offer for the last bookmark move or deletion.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BookmarkToast {
    owner: gpui::EntityId,
    seq: u64,
    change: BookmarkChange,
    /// `(document_id, edits_generation)` produced by the edit; any later edit or Undo clears
    /// the offer automatically so clicking Undo never undoes an unrelated change.
    source_key: (u64, u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BookmarkChange {
    Moved,
    Removed(usize, Option<String>),
}

/// Drag handle icon colour: full-opacity muted ink so contrast stays >= 3:1 across light, dark,
/// and system contrast themes.
fn drag_grip_color(dark: bool) -> u32 {
    crate::ui::contrast::palette(dark).text_muted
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
    destination: Destination,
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
    winner_by_page: BTreeMap<u64, Path>,
}

impl PageIndex {
    // Last wins at equal depth. A child cannot displace its section.
    fn rank(page: u64, path: &[usize]) -> (u64, std::cmp::Reverse<usize>) {
        (page, std::cmp::Reverse(path.len()))
    }

    fn build(items: &[Value]) -> Self {
        let mut entries = Vec::new();
        walk_entries(items, &mut Vec::new(), &mut entries);
        let mut index = Self::default();
        for (path, item) in entries {
            let page = item["pageIndex"].as_u64();
            if let Some(page) = page
                && index
                    .winner_by_page
                    .get(&page)
                    .is_none_or(|old| Self::rank(page, &path) >= Self::rank(page, old))
            {
                index.winner_by_page.insert(page, path.clone());
            }
            index.pages_by_path.insert(path, page);
        }
        index
    }

    fn resolve_active(&self, current_page_one_based: usize, sticky: Option<&Path>) -> Option<Path> {
        let page_index = current_page_one_based.saturating_sub(1) as u64;
        if let Some(active) = sticky
            && self.pages_by_path.get(active).copied().flatten() == Some(page_index)
        {
            return Some(active.clone());
        }
        self.winner_by_page
            .range(..=page_index)
            .next_back()
            .map(|(_, path)| path.clone())
    }

    fn active_path_set(
        &self,
        current_page_one_based: usize,
        sticky: Option<&Path>,
    ) -> BTreeSet<Path> {
        path_set(self.resolve_active(current_page_one_based, sticky))
    }
}

fn path_set(active: Option<Path>) -> BTreeSet<Path> {
    let mut set = BTreeSet::new();
    if let Some(active) = active {
        set.extend(ancestors(&active));
        set.insert(active);
    }
    set
}

/// Cached flattened rows and tree fingerprint for one `(document_id, revision)` snapshot.
struct OutlineCache {
    source_key: (u64, u64),
    tree: BookmarkTree,
    initial: (usize, BTreeSet<Path>),
    /// Every entry with children.
    parents: BTreeSet<Path>,
    /// Inputs to the closed branch set and any spliced pending new bookmark, not the highlighted row.
    shown_for: (DisplayMode, BTreeSet<Path>, BTreeSet<Path>, Option<Path>),
    rows: Arc<Vec<Row>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DropPosition {
    Before,
    After,
    Child,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DropDestination {
    Target { path: Path, position: DropPosition },
    RootEnd,
}

struct BookmarkDrag {
    source: Path,
    /// The branches that move with it, in tree order.
    moving: Vec<Path>,
    start: Point<Pixels>,
    active: bool,
    pointer_y: Option<f32>,
    target: Option<DropDestination>,
    auto_scroll_task: Option<Task<()>>,
    auto_expand_path: Option<Path>,
    auto_expand_task: Option<Task<()>>,
}

/// The outline rows chosen for editing, and the row the keyboard is on.
#[derive(Clone, Debug, Default)]
pub(super) struct Selection {
    cursor: Option<Path>,
    /// Where a Shift range starts.
    anchor: Option<Path>,
    chosen: BTreeSet<Path>,
}

impl Selection {
    fn single(path: Option<Path>) -> Self {
        Self {
            chosen: path.iter().cloned().collect(),
            anchor: path.clone(),
            cursor: path,
        }
    }

    /// Adds or removes one row (Ctrl or Cmd click).
    fn toggle(&mut self, path: Path) {
        if !self.chosen.remove(&path) {
            self.chosen.insert(path.clone());
        }
        self.anchor = Some(path.clone());
        self.cursor = Some(path);
    }

    /// Chooses the shown rows from the anchor to `path`; without a shown anchor, `path` alone.
    fn extend(&mut self, path: Path, shown: &[Row]) {
        let index = |wanted: &Path| shown.iter().position(|row| &row.path == wanted);
        match (self.anchor.as_ref().and_then(index), index(&path)) {
            (Some(from), Some(to)) => {
                self.chosen = shown[from.min(to)..=from.max(to)]
                    .iter()
                    .map(|row| row.path.clone())
                    .collect();
                self.cursor = Some(path);
            }
            _ => *self = Self::single(Some(path)),
        }
    }

    /// Carries every path through `to`, dropping those with no place left.
    fn retarget(&mut self, mut to: impl FnMut(&Path) -> Option<Path>) {
        self.cursor = self.cursor.as_ref().and_then(&mut to);
        self.anchor = self.anchor.as_ref().and_then(&mut to);
        self.chosen = self.chosen.iter().filter_map(to).collect();
    }
}

/// The paths not inside another of `paths`, in tree order.
fn roots(paths: &BTreeSet<Path>) -> Vec<Path> {
    paths
        .iter()
        .filter(|path| !ancestors(path).any(|above| paths.contains(&above)))
        .cloned()
        .collect()
}

/// What a bookmark's context menu shows, over the rows it would act on.
pub(super) struct BookmarkMenuState {
    pub bold: bool,
    pub italic: bool,
    /// The colour every styled row shares; `None` for the default colour or a mix.
    pub color: Option<String>,
    pub color_mixed: bool,
    pub styled: usize,
    pub removed: usize,
    pub editable: bool,
    pub can_move_up: bool,
    pub can_move_down: bool,
    pub can_indent: bool,
    pub can_outdent: bool,
    pub can_add_child: bool,
}

/// The branches that were open for the page a click left. They stay open while a second click can
/// follow and while a rename is open, so the rows do not move away from under the pointer.
struct HeldBranches {
    open: BTreeSet<Path>,
    /// No second click can follow any more.
    over: bool,
    _timer: Task<()>,
}

/// The panel's own state, kept with the tab's sidebar.
pub(super) struct Outline {
    selection: Selection,
    /// The entries shown closed, derived from `display`, `expanded` and the current page.
    collapsed: BTreeSet<Path>,
    pub rename: Option<RenameState>,
    /// The view the reader last chose.
    display: DisplayMode,
    /// Branches the reader opened by hand (Stable's `expandedIds`).
    expanded: BTreeSet<Path>,
    pub scroll: UniformListScrollHandle,
    followed_page: Option<usize>,
    /// The height of the drawn rows. The timers of a drag run without a window, when the current
    /// scale can be that of another one.
    row_height: f32,
    /// Last explicitly activated bookmark path on the current page (for equal-page tie breaking).
    active: Option<Path>,
    /// The row of the last modified click and the page it was made on. It carries the current
    /// marker until the page changes (Stable's `activeItemId`), without opening or closing
    /// any branch.
    marked: Option<(usize, Path)>,
    held: Option<HeldBranches>,
    /// The `(document_id, edits_generation)` produced by this panel's own `edit_outline`, so
    /// external edits (Undo/Redo, linked view, agent) can be distinguished from local ones.
    local_source_key: Option<(u64, u64)>,
    drag: Option<BookmarkDrag>,
    suppress_next_click: bool,
    bookmark_edit_toast: Option<BookmarkToast>,
    toast_seq: u64,
    /// Monotonic id for each pending `RenameKind::New` so row interactions can tell whether it
    /// actually committed into `cache.tree`.
    next_pending_id: u64,
    /// Only a successful insertion makes paths from that preview valid.
    last_committed_new: Option<u64>,
    /// Target resolved on `MouseDown`, so a re-render between
    /// `MouseDown` and `MouseUp` (e.g. a failed commit shifting the next sibling into the same row
    /// index) cannot redirect the subsequent `on_click` to another bookmark.
    press_override: Option<Option<RowTarget>>,
    cache: Option<OutlineCache>,
}

impl Outline {
    pub(super) fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// The one row drawn as current.
    fn current_row(&self, active_paths: &BTreeSet<Path>) -> Option<Path> {
        match &self.marked {
            Some((_, path)) => Some(path.clone()),
            None => active_paths.iter().max_by_key(|path| path.len()).cloned(),
        }
    }

    /// The row the keyboard is on.
    pub(super) fn cursor(&self) -> Option<&Path> {
        self.selection.cursor.as_ref()
    }

    /// Drops the branches opened by hand, when their paths no longer mean the same entries.
    pub(super) fn forget_opened(&mut self) {
        self.expanded.clear();
    }
}

impl Default for Outline {
    fn default() -> Self {
        Self {
            selection: Selection::default(),
            collapsed: BTreeSet::new(),
            rename: None,
            display: DisplayMode::default(),
            expanded: BTreeSet::new(),
            scroll: UniformListScrollHandle::new(),
            followed_page: None,
            active: None,
            marked: None,
            held: None,
            local_source_key: None,
            row_height: 0.,
            drag: None,
            suppress_next_click: false,
            bookmark_edit_toast: None,
            toast_seq: 0,
            next_pending_id: 0,
            last_committed_new: None,
            press_override: None,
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
    Move { from: Path, to: Path },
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
        EditOp::Move { from, to } => {
            let (Some((&from_idx, from_parent)), Some((&to_idx, to_parent))) =
                (from.split_last(), to.split_last())
            else {
                return collapsed.clone();
            };
            for p in collapsed {
                if p.starts_with(from) {
                    let mut next = to.clone();
                    next.extend_from_slice(&p[from.len()..]);
                    out.insert(next);
                } else {
                    let mut next = p.clone();
                    if next.len() > from_parent.len()
                        && next[..from_parent.len()] == *from_parent
                        && next[from_parent.len()] > from_idx
                    {
                        next[from_parent.len()] -= 1;
                    }
                    if next.len() > to_parent.len()
                        && next[..to_parent.len()] == *to_parent
                        && next[to_parent.len()] >= to_idx
                    {
                        next[to_parent.len()] += 1;
                    }
                    out.insert(next);
                }
            }
        }
    }
    out
}

/// Where one path ends up after a panel edit, or `None` when the edit removed it.
fn remap_path(path: &Path, ops: &[EditOp]) -> Option<Path> {
    ops.iter().try_fold(path.clone(), |path, op| {
        remap_paths(&BTreeSet::from([path]), op).pop_first()
    })
}

/// True when dragging `source` onto `target` does not drop a branch onto itself
/// or into one of its own descendants.
fn can_drop_bookmark(source: &[usize], target: &[usize]) -> bool {
    !source.is_empty() && !target.is_empty() && !target.starts_with(source)
}

/// Maximum relative depth below `entry` (0 for a leaf, 1 for a parent of leaves).
fn subtree_height(entry: &Value) -> usize {
    entry["items"]
        .as_array()
        .map(|children| {
            children
                .iter()
                .map(|child| 1 + subtree_height(child))
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0)
}

/// Computes the Stable drop target (`Before` < 28%, `After` > 72%, `Child` middle,
/// or `RootEnd` past the last visible row) for a drag of `source`.
fn resolve_drop_destination(
    source: &[usize],
    rows: &[Row],
    content_y: f32,
    row_height: f32,
) -> Option<DropDestination> {
    if source.is_empty() || rows.is_empty() || row_height <= 0.0 {
        return None;
    }
    if content_y < 0.0 {
        let target = &rows[0].path;
        return can_drop_bookmark(source, target).then(|| DropDestination::Target {
            path: target.clone(),
            position: DropPosition::Before,
        });
    }
    let index = (content_y / row_height).floor() as usize;
    if index >= rows.len() {
        return Some(DropDestination::RootEnd);
    }
    let target = &rows[index].path;
    if !can_drop_bookmark(source, target) {
        return None;
    }
    let ratio = (content_y - index as f32 * row_height) / row_height;
    let position = if ratio < BOOKMARK_DROP_EDGE_ZONE_RATIO {
        DropPosition::Before
    } else if ratio > 1.0 - BOOKMARK_DROP_EDGE_ZONE_RATIO {
        DropPosition::After
    } else {
        DropPosition::Child
    };
    Some(DropDestination::Target {
        path: target.clone(),
        position,
    })
}

/// Signed scroll delta per edge-scroll tick while dragging near the top or bottom
/// edge of the bookmark list viewport.
fn bookmark_drag_edge_delta(pointer_y: f32, list_top: f32, list_height: f32) -> f32 {
    if list_height <= 0.0 {
        return 0.0;
    }
    let zone = BOOKMARK_DRAG_EDGE_ZONE.min(list_height * 0.4);
    let dist_top = pointer_y - list_top;
    if dist_top < zone {
        let strength = ((zone - dist_top) / zone).clamp(0.0, 1.0);
        return -BOOKMARK_AUTO_SCROLL_MAX_STEP * strength.max(0.15);
    }
    let dist_bottom = (list_top + list_height) - pointer_y;
    if dist_bottom < zone {
        let strength = ((zone - dist_bottom) / zone).clamp(0.0, 1.0);
        return BOOKMARK_AUTO_SCROLL_MAX_STEP * strength.max(0.15);
    }
    0.0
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
    dict.iter()
        .find_map(|entry| match entry.as_array()?.as_slice() {
            [name, value] if name.as_str() == Some(key) => Some(value),
            _ => None,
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

#[cfg(test)]
thread_local! {
    /// Walks over a whole tree on this thread.
    static TREE_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Every entry of the tree in order, with its path.
fn walk_entries<'a>(items: &'a [Value], prefix: &mut Path, out: &mut Vec<(Path, &'a Value)>) {
    #[cfg(test)]
    if prefix.is_empty() {
        TREE_WALKS.set(TREE_WALKS.get() + 1);
    }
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

/// The entries of one tree by title and page, so that following many bookmarks walks it once.
struct Entries<'a> {
    items: &'a [Value],
    alike: HashMap<(&'a Value, &'a Value), Vec<(Path, &'a Value)>>,
}

impl<'a> Entries<'a> {
    fn of(items: &'a [Value]) -> Self {
        let mut all = Vec::new();
        walk_entries(items, &mut Vec::new(), &mut all);
        let mut alike: HashMap<_, Vec<_>> = HashMap::new();
        for (path, entry) in all {
            let key = (&entry["title"], &entry["pageIndex"]);
            alike.entry(key).or_default().push((path, entry));
        }
        Self { items, alike }
    }

    /// The entries that may equal `entry`, or share its own fields, in tree order.
    fn like<'s>(&'s self, entry: &'s Value) -> &'s [(Path, &'a Value)] {
        self.alike
            .get(&(&entry["title"], &entry["pageIndex"]))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn capture(&self, target_path: &[usize]) -> Option<BookmarkIdentity> {
        let entry = entry_at(self.items, target_path)?;
        let like = self.like(entry);
        let identical = like.iter().filter(|(_, other)| *other == entry).count();
        Some(BookmarkIdentity {
            entry: entry.clone(),
            identical,
            unique: like
                .iter()
                .filter(|(_, other)| same_fields(other, entry))
                .count()
                == 1,
        })
    }

    /// Where the captured bookmark is now, or `None` when the tree no longer tells it apart
    /// (§7 C7 Second review).
    fn relocate(&self, id: &BookmarkIdentity) -> Option<Path> {
        let like = self.like(&id.entry);
        if id.identical != 1 {
            return None;
        }
        let mut identical = like.iter().filter(|(_, other)| **other == id.entry);
        if let (Some((path, _)), None) = (identical.next(), identical.next()) {
            return Some(path.clone());
        }
        let mut alike = like
            .iter()
            .filter(|(_, other)| same_fields(other, &id.entry));
        match (alike.next(), alike.next()) {
            (Some((path, _)), None) if id.unique => Some(path.clone()),
            _ => None,
        }
    }
}

fn capture_identity(items: &[Value], target_path: &[usize]) -> Option<BookmarkIdentity> {
    Entries::of(items).capture(target_path)
}

fn relocate_identity(items: &[Value], id: &BookmarkIdentity) -> Option<Path> {
    Entries::of(items).relocate(id)
}

/// Whether two outlines differ at most in the bold, italic and colour of their entries.
fn same_but_style(a: &[Value], b: &[Value]) -> bool {
    let fields = |entry: &Value| {
        let mut entry = entry.as_object().cloned().unwrap_or_default();
        for key in ["bold", "italic", "color", "items"] {
            entry.remove(key);
        }
        entry
    };
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            let children = |entry: &Value| entry["items"].as_array().cloned().unwrap_or_default();
            fields(a) == fields(b) && same_but_style(&children(a), &children(b))
        })
}

fn same_shape(a: &[Value], b: &[Value]) -> bool {
    let paths = |items| {
        let mut all = Vec::new();
        walk_entries(items, &mut Vec::new(), &mut all);
        all.into_iter().map(|(path, _)| path).collect::<Vec<_>>()
    };
    paths(a) == paths(b)
}

/// Keeps `selection` on the same bookmarks across an edit made elsewhere (Undo, Redo, a linked
/// view or the assistant). A renamed entry keeps its place when the tree keeps its shape.
fn follow_selection(selection: &mut Selection, old: &[Value], new: &[Value]) {
    if same_but_style(old, new) {
        return;
    }
    let same_shape = same_shape(old, new);
    let (old, new) = (Entries::of(old), Entries::of(new));
    selection.retarget(|path| {
        let identity = old.capture(path)?;
        if identity.identical != 1 {
            return None;
        }
        new.relocate(&identity)
            .or_else(|| same_shape.then(|| path.clone()))
    });
}

/// The paths of the entries above `path`.
fn ancestors(path: &[usize]) -> impl Iterator<Item = Path> + '_ {
    (1..path.len()).map(|len| path[..len].to_vec())
}

/// The panel already visits every parent when its tree changes. Keep its current
/// branch open during the first frame, before the worker returns the full index.
fn panel_paths(
    items: &[Value],
    page: usize,
    sticky: Option<&Path>,
) -> (BTreeSet<Path>, BTreeSet<Path>) {
    let mut entries = Vec::new();
    walk_entries(items, &mut Vec::new(), &mut entries);
    let mut parents = BTreeSet::new();
    let mut best = None;
    let target = page.saturating_sub(1) as u64;
    for (path, item) in entries {
        if item["items"]
            .as_array()
            .is_some_and(|kids| !kids.is_empty())
        {
            parents.insert(path.clone());
        }
        if page > 0
            && let Some(at) = item["pageIndex"].as_u64().filter(|at| *at <= target)
        {
            let rank = (
                at == target && sticky == Some(&path),
                PageIndex::rank(at, &path),
            );
            if best.as_ref().is_none_or(|(old, _)| rank >= *old) {
                best = Some((rank, path));
            }
        }
    }
    (parents, path_set(best.map(|(_, path)| path)))
}

/// An entry's colour as `#rrggbb`, as Stable's `normalizeBookmarkColor` reads it. Black is
/// the PDF default for outline entries, so it means none and the row follows the theme.
fn shown_color(item: &Value) -> Option<String> {
    crate::shell::settings::normalize_hex_rgb_opt(item["color"].as_str()?)
        .filter(|color| color != "#000000")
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
                destination: Destination::bookmark(&item["originalDestination"]),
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

/// A new entry for zero-based `page` at `page_y_ratio` down the page.
fn new_entry_at(title: &str, page: u32, page_y_ratio: f64) -> Value {
    let ratio = if page_y_ratio.is_finite() {
        page_y_ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    json!({
        "title": title,
        "pageIndex": page,
        "pageYRatio": ratio,
        "namedDest": null,
        "bold": false,
        "italic": false,
        "color": null,
        "items": []
    })
}

/// A new entry for zero-based `page` at the page top.
#[cfg(test)]
fn new_entry(title: &str, page: u32) -> Value {
    new_entry_at(title, page, 0.0)
}

/// Result of an outline edit: the new selection (`None` when the last root is removed) and the
/// structural `EditOp` for remapping collapse state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EditOutcome {
    pub selected: Option<Path>,
    pub ops: Vec<EditOp>,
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
            ops: vec![EditOp::Add { inserted: added }],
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
            ops: vec![EditOp::Add { inserted }],
        })
    }

    /// Whether `add_child(items, parent, _)` can add a child without exceeding `MAX_BOOKMARK_DEPTH`.
    pub fn can_add_child(parent: &[usize]) -> bool {
        !parent.is_empty() && parent.len() < MAX_BOOKMARK_DEPTH
    }

    /// Appends `entry` as the last child of `parent`.
    pub fn add_child(items: &mut [Value], parent: &[usize], entry: Value) -> Option<EditOutcome> {
        if !can_add_child(parent) {
            return None;
        }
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
            ops: vec![EditOp::Add { inserted }],
        })
    }

    /// Turns `"bold"` or `"italic"` on for every entry at `paths`, or off when all have it.
    pub fn toggle_flag(items: &mut [Value], paths: &[Path], flag: &str) -> Option<EditOutcome> {
        let on = !paths
            .iter()
            .all(|path| entry_at(items, path).is_some_and(|entry| entry[flag] == true));
        for path in paths {
            entry_mut(items, path)?[flag] = Value::Bool(on);
        }
        (!paths.is_empty()).then(restyled)
    }

    /// Sets or clears the `"color"` of every entry at `paths`.
    pub fn set_color(
        items: &mut [Value],
        paths: &[Path],
        color: Option<&str>,
    ) -> Option<EditOutcome> {
        let next = color.map_or(Value::Null, |color| Value::String(color.to_owned()));
        let mut changed = false;
        for path in paths {
            let entry = entry_mut(items, path)?;
            if entry["color"] != next {
                entry["color"] = next.clone();
                changed = true;
            }
        }
        changed.then(restyled)
    }

    /// An edit of entries in place: every path keeps its meaning.
    fn restyled() -> EditOutcome {
        EditOutcome {
            selected: None,
            ops: vec![EditOp::Rename],
        }
    }

    pub fn rename(items: &mut [Value], path: &[usize], title: &str) -> Option<EditOutcome> {
        let entry = entry_mut(items, path)?;
        if entry["title"] == title {
            return None;
        }
        entry["title"] = title.into();
        Some(EditOutcome {
            selected: Some(path.to_vec()),
            ops: vec![EditOp::Rename],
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
            ops: vec![EditOp::Remove {
                removed: path.to_vec(),
            }],
        })
    }

    /// Single owner for moving one bookmark subtree to `Before`, `After`, `Child`, or `RootEnd`.
    /// Rejects dropping onto itself or its own descendants, enforces `MAX_BOOKMARK_DEPTH`, and
    /// returns `None` when the resulting tree order would be unchanged.
    pub fn move_to(
        items: &mut Vec<Value>,
        from: &[usize],
        destination: &DropDestination,
    ) -> Option<EditOutcome> {
        let (&from_idx, from_parent) = from.split_last()?;
        let source_height = subtree_height(entry_at(items, from)?);

        let (dest_parent, dest_idx) = match destination {
            DropDestination::RootEnd => {
                let len_after = items.len().saturating_sub(usize::from(from.len() == 1));
                (Vec::new(), len_after)
            }
            DropDestination::Target { path, position } => {
                if !can_drop_bookmark(from, path) || entry_at(items, path).is_none() {
                    return None;
                }
                let mut adjusted = path.clone();
                if adjusted.len() > from_parent.len()
                    && adjusted[..from_parent.len()] == *from_parent
                    && adjusted[from_parent.len()] > from_idx
                {
                    adjusted[from_parent.len()] -= 1;
                }
                match position {
                    DropPosition::Before => {
                        let (&idx, parent) = adjusted.split_last()?;
                        (parent.to_vec(), idx)
                    }
                    DropPosition::After => {
                        let (&idx, parent) = adjusted.split_last()?;
                        (parent.to_vec(), idx + 1)
                    }
                    DropPosition::Child => {
                        let target_entry = entry_at(items, path)?;
                        let children_len = target_entry["items"]
                            .as_array()
                            .map(|c| c.len())
                            .unwrap_or(0);
                        let adjusted_len = if from_parent == path.as_slice() {
                            children_len.saturating_sub(1)
                        } else {
                            children_len
                        };
                        (adjusted, adjusted_len)
                    }
                }
            }
        };

        let mut to = dest_parent.clone();
        to.push(dest_idx);
        if to.as_slice() == from {
            return None;
        }
        // Zero-based max depth must stay strictly below `MAX_BOOKMARK_DEPTH` (64).
        if dest_parent.len() + source_height >= MAX_BOOKMARK_DEPTH {
            return None;
        }

        let entry = siblings_mut(items, from)?.remove(from_idx);
        let dest_siblings = if dest_parent.is_empty() {
            items
        } else {
            let parent_node = entry_mut(items, &dest_parent)?;
            parent_node
                .as_object_mut()?
                .entry("items")
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()?
        };
        let insert_at = dest_idx.min(dest_siblings.len());
        dest_siblings.insert(insert_at, entry);
        let mut final_path = dest_parent;
        final_path.push(insert_at);
        Some(EditOutcome {
            selected: Some(final_path.clone()),
            ops: vec![EditOp::Move {
                from: from.to_vec(),
                to: final_path,
            }],
        })
    }

    /// Removes the branches at `roots` (none inside another, in tree order).
    pub fn remove_many(items: &mut Vec<Value>, roots: &[Path]) -> Option<EditOutcome> {
        let mut ops = Vec::new();
        let mut selected = None;
        // Last first, so the paths still to remove stay true.
        for path in roots.iter().rev() {
            let outcome = remove(items, path)?;
            selected = outcome.selected;
            ops.extend(outcome.ops);
        }
        (!ops.is_empty()).then_some(EditOutcome { selected, ops })
    }

    /// Moves the branches at `roots` (none inside another, in tree order) to `destination`,
    /// together and in that order.
    pub fn move_many(
        items: &mut Vec<Value>,
        roots: &[Path],
        destination: &DropDestination,
    ) -> Option<EditOutcome> {
        // Refuse the whole drop rather than leaving some branches behind.
        let depth = match destination {
            DropDestination::RootEnd => 0,
            DropDestination::Target { path, position } => {
                if !roots.iter().all(|root| can_drop_bookmark(root, path)) {
                    return None;
                }
                path.len() - usize::from(*position != DropPosition::Child)
            }
        };
        for root in roots {
            if depth + subtree_height(entry_at(items, root)?) >= MAX_BOOKMARK_DEPTH {
                return None;
            }
        }
        let mut next = items.clone();
        let mut left = roots.to_vec();
        let mut ops = Vec::new();
        let mut moved: Vec<Path> = Vec::new();
        let mut destination = destination.clone();
        for index in 0..left.len() {
            let from = left[index].clone();
            // `None` here means the branch already sits where it has to go.
            let to = match move_to(&mut next, &from, &destination) {
                Some(outcome) => {
                    for path in left.iter_mut().skip(index + 1).chain(&mut moved) {
                        *path = remap_path(path, &outcome.ops)?;
                    }
                    ops.extend(outcome.ops);
                    outcome.selected?
                }
                None => from,
            };
            destination = DropDestination::Target {
                path: to.clone(),
                position: DropPosition::After,
            };
            moved.push(to);
        }
        if next == *items {
            return None;
        }
        *items = next;
        Some(EditOutcome {
            selected: moved.into_iter().next(),
            ops,
        })
    }

    /// Whether `shift(items, path, down)` can move the entry among its siblings.
    pub fn can_shift(items: &[Value], path: &[usize], down: bool) -> bool {
        let Some((&index, parent)) = path.split_last() else {
            return false;
        };
        let siblings = if parent.is_empty() {
            Some(items)
        } else {
            entry_at(items, parent).and_then(|entry| entry["items"].as_array().map(Vec::as_slice))
        };
        let Some(siblings) = siblings else {
            return false;
        };
        if down {
            index + 1 < siblings.len()
        } else {
            index > 0
        }
    }

    /// Moves the entry one place among its siblings.
    pub fn shift(items: &mut Vec<Value>, path: &[usize], down: bool) -> Option<EditOutcome> {
        let (&index, parent) = path.split_last()?;
        let other = if down {
            index + 1
        } else {
            index.checked_sub(1)?
        };
        let mut target = parent.to_vec();
        target.push(other);
        let position = if down {
            DropPosition::After
        } else {
            DropPosition::Before
        };
        move_to(
            items,
            path,
            &DropDestination::Target {
                path: target,
                position,
            },
        )
    }

    /// Whether `indent(items, path)` can nest the entry under its preceding sibling.
    pub fn can_indent(items: &[Value], path: &[usize]) -> bool {
        let Some((&index, parent)) = path.split_last() else {
            return false;
        };
        let Some(before) = index.checked_sub(1) else {
            return false;
        };
        let Some(entry) = entry_at(items, path) else {
            return false;
        };
        let mut target = parent.to_vec();
        target.push(before);
        if entry_at(items, &target)
            .and_then(|entry| entry["items"].as_array())
            .is_none()
        {
            return false;
        }
        target.len() + subtree_height(entry) < MAX_BOOKMARK_DEPTH
    }

    /// Nests the entry as the last child of the sibling before it.
    pub fn indent(items: &mut Vec<Value>, path: &[usize]) -> Option<EditOutcome> {
        let (&index, parent) = path.split_last()?;
        let before = index.checked_sub(1)?;
        let mut target = parent.to_vec();
        target.push(before);
        // Preserve existing contract: only nest under a sibling whose `"items"` is an array.
        entry_at(items, &target)?["items"].as_array()?;
        move_to(
            items,
            path,
            &DropDestination::Target {
                path: target,
                position: DropPosition::Child,
            },
        )
    }

    /// Whether `outdent(items, path)` can move the entry out a level.
    pub fn can_outdent(path: &[usize]) -> bool {
        path.len() >= 2
    }

    /// Takes the entry out of its parent, right after it.
    pub fn outdent(items: &mut Vec<Value>, path: &[usize]) -> Option<EditOutcome> {
        if path.len() < 2 {
            return None;
        }
        let parent = path[..path.len() - 1].to_vec();
        move_to(
            items,
            path,
            &DropDestination::Target {
                path: parent,
                position: DropPosition::After,
            },
        )
    }
}

fn text(cx: &gpui::App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

#[derive(Clone)]
enum BookmarkTree {
    Pdf(Arc<crate::history::metadata::Metadata>),
    Djvu(Arc<Vec<Value>>),
}

impl std::ops::Deref for BookmarkTree {
    type Target = [Value];
    fn deref(&self) -> &[Value] {
        match self {
            Self::Pdf(data) => data.bookmarks.as_deref().unwrap_or_default(),
            Self::Djvu(items) => items,
        }
    }
}

fn follow_active(old: &[Value], new: &[Value], path: &[usize]) -> Option<Path> {
    relocate_identity(new, &capture_identity(old, path)?)
}

/// Shared by the panel and the scroll badge, including before a sidebar exists.
#[derive(Default)]
pub(super) struct ReadingPlace {
    source: Option<BookmarkTree>,
    index: Option<Arc<PageIndex>>,
    // Replacing this task cancels delivery of an obsolete index.
    building: Option<Task<()>>,
    // A closed panel still has paths from its previous snapshot.
    relocated: Option<Path>,
    page: usize,
    sticky: Option<Path>,
    paths: BTreeSet<Path>,
    title: Option<SharedString>,
}

impl Viewer {
    fn bookmark_tree(&self) -> Option<BookmarkTree> {
        let doc = self.document.as_ref()?;
        match &doc.source {
            Source::Djvu(view) => Some(BookmarkTree::Djvu(view.outline.clone()?)),
            Source::Pdf(_) => {
                let data = doc.edits.as_ref()?.metadata_snapshot();
                data.bookmarks.as_ref()?;
                Some(BookmarkTree::Pdf(data))
            }
        }
    }

    pub(super) fn prepare_chapter(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.bookmark_tree() else {
            self.reading = ReadingPlace::default();
            return;
        };
        let place = &mut self.reading;
        if place
            .source
            .as_ref()
            .is_some_and(|old| std::ptr::eq(&**old, &*tree))
        {
            return;
        }
        let previous = place.source.replace(tree.clone()).zip(place.index.take());
        let active = self.tab.sidebar.as_ref().and_then(|s| {
            Some((
                s.outline.cache.as_ref()?.tree.clone(),
                s.outline.active.clone()?,
            ))
        });
        let work = cx.background_executor().spawn(async move {
            let index = previous
                .filter(|(old, _)| **old == *tree)
                .map_or_else(|| Arc::new(PageIndex::build(&tree)), |(_, index)| index);
            let relocated = active.and_then(|(old, path)| follow_active(&old, &tree, &path));
            (index, relocated)
        });
        place.building = Some(cx.spawn(async move |this, cx| {
            let (index, relocated) = work.await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.reading.index = Some(index);
                viewer.reading.relocated = relocated;
                viewer.reading.page = 0;
                cx.notify();
            });
        }));
    }

    fn reading_place(&mut self) -> Option<&ReadingPlace> {
        let tree = self.bookmark_tree()?;
        let place = &mut self.reading;
        let index = place.index.as_ref()?;
        if !std::ptr::eq(&**place.source.as_ref()?, &*tree) {
            return None;
        }
        let sticky = self.tab.sidebar.as_ref().and_then(|s| {
            let active = s.outline.active.as_ref()?;
            if std::ptr::eq(&*s.outline.cache.as_ref()?.tree, &*tree) {
                Some(active)
            } else {
                place.relocated.as_ref()
            }
        });
        if place.page != self.page || place.sticky.as_ref() != sticky {
            place.page = self.page;
            place.sticky = sticky.cloned();
            place.paths = index.active_path_set(self.page, sticky);
            place.title = place
                .paths
                .last()
                .and_then(|path| entry_at(&tree, path))
                .and_then(|item| item["title"].as_str())
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(|text| text.replace(['\n', '\r'], " ").into());
        }
        Some(place)
    }

    pub(super) fn reading_title(&mut self) -> Option<SharedString> {
        self.reading_place()?.title.clone()
    }

    pub(super) fn clear_active_bookmark(&mut self) {
        if let Some(outline) = self.outline() {
            outline.active = None;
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
        let Some(items) = self.bookmark_tree() else {
            if let Some(outline) = self.outline()
                && outline.rename.is_none()
            {
                outline.cache = None;
            }
            return None;
        };
        let is_djvu = matches!(items, BookmarkTree::Djvu(_));
        let doc = self.document.as_ref()?;
        let source_key = (
            doc.id,
            if is_djvu {
                0
            } else {
                doc.edits.as_ref()?.generation()
            },
        );
        let page = self.page;
        let outline = self.outline()?;
        if outline
            .cache
            .as_ref()
            .is_none_or(|c| c.source_key != source_key)
        {
            let previous_tree = outline.cache.as_ref().map(|c| &c.tree);
            let tree_changed = previous_tree
                .is_some_and(|prev| !std::ptr::eq(&**prev, &*items) && **prev != *items);
            let doc_changed = outline
                .cache
                .as_ref()
                .is_some_and(|c| c.source_key.0 != source_key.0);
            let was_local = outline.local_source_key == Some(source_key);
            if was_local {
                outline.local_source_key = None;
            }

            if doc_changed {
                outline.selection = Selection::default();
                outline.rename = None;
                outline.active = None;
                outline.marked = None;
                outline.drag = None;
                outline.bookmark_edit_toast = None;
                outline.last_committed_new = None;
                outline.press_override = None;
                outline.expanded.clear();
                outline.display = DisplayMode::default();
            } else if tree_changed && !was_local {
                outline.drag = None;
                outline.last_committed_new = None;
                // External outline edit (Undo/Redo, linked view, or agent MCP): the selection
                // and a pending rename stay with their bookmarks (SB-B6, §7 C7).
                if let Some(cache) = outline.cache.as_ref() {
                    outline.active = outline
                        .active
                        .as_ref()
                        .and_then(|path| follow_active(&cache.tree, &items, path));
                    follow_selection(&mut outline.selection, &cache.tree, &items);
                    outline.marked = outline.marked.take().and_then(|(page, path)| {
                        let mut mark = Selection::single(Some(path));
                        follow_selection(&mut mark, &cache.tree, &items);
                        Some((page, mark.cursor?))
                    });
                }
                if let Some(rename) = outline.rename.as_mut().filter(|r| !r.path.is_empty()) {
                    match &mut rename.kind {
                        RenameKind::Existing(target) => {
                            if let Some((new_path, next_target)) = relocate_identity(&items, target)
                                .and_then(|path| {
                                    Some((path.clone(), capture_identity(&items, &path)?))
                                })
                            {
                                rename.path = new_path.clone();
                                *target = next_target;
                                outline.selection.cursor = Some(new_path);
                            } else {
                                rename.path.clear();
                            }
                        }
                        RenameKind::New {
                            placement,
                            entry,
                            anchor,
                            id,
                            ..
                        } => {
                            // A relocated preview has different row paths. Discard gestures
                            // from the previous frame even when two siblings look identical.
                            outline.next_pending_id = outline.next_pending_id.wrapping_add(1);
                            *id = outline.next_pending_id;
                            if let Some(anchor_id) = anchor {
                                if let Some((new_anchor, next_anchor)) =
                                    relocate_identity(&items, anchor_id).and_then(|path| {
                                        Some((path.clone(), capture_identity(&items, &path)?))
                                    })
                                {
                                    *placement = placement.relocated(new_anchor);
                                    *anchor_id = next_anchor;
                                    let mut preview = items.to_vec();
                                    if let Some(new_path) = placement
                                        .apply(&mut preview, entry.clone())
                                        .and_then(|outcome| outcome.selected)
                                    {
                                        rename.path = new_path.clone();
                                        outline.selection = Selection::single(Some(new_path));
                                    } else {
                                        rename.path.clear();
                                    }
                                } else {
                                    rename.path.clear();
                                }
                            } else {
                                let new_path = vec![items.len()];
                                rename.path = new_path.clone();
                                outline.selection = Selection::single(Some(new_path));
                            }
                        }
                    }
                    if rename.path.is_empty() {
                        outline.selection = Selection::default();
                    }
                }
            }

            if tree_changed || outline.cache.is_none() || doc_changed {
                let (parents, current) = panel_paths(&items, page, outline.active.as_ref());
                if tree_changed && !was_local {
                    outline.expanded.retain(|path| parents.contains(path));
                    // A pending child can turn a leaf into a parent.
                    if let Some(rename) = &outline.rename {
                        outline.expanded.extend(ancestors(&rename.path));
                    }
                }
                outline.cache = Some(OutlineCache {
                    source_key,
                    parents,
                    initial: (page, current),
                    tree: items,
                    shown_for: Default::default(),
                    rows: Default::default(),
                });
            } else if let Some(cache) = outline.cache.as_mut() {
                // Only non-bookmark edits (e.g. annotations) bumped the generation: keep state.
                cache.tree = items;
                cache.source_key = source_key;
            }
        }

        let active_paths = self
            .reading_place()
            .map(|p| p.paths.clone())
            .or_else(|| {
                let (at, paths) = &self.outline()?.cache.as_ref()?.initial;
                (*at == page).then(|| paths.clone())
            })
            .unwrap_or_default();
        let outline = self.outline()?;
        outline.marked.take_if(|(on, _)| *on != page);
        if outline.rename.is_none() {
            outline.held.take_if(|held| held.over);
        }
        let pending_new = match &outline.rename {
            Some(RenameState {
                path,
                kind: RenameKind::New {
                    placement, entry, ..
                },
                ..
            }) if !path.is_empty() => Some((path.clone(), placement.clone(), entry.clone())),
            _ => None,
        };
        let pending_path = pending_new.as_ref().map(|(path, _, _)| path.clone());
        let cache = outline.cache.as_mut()?;

        // A pending rename stays in view even when the page moves on.
        let mut current = BTreeSet::new();
        if outline.display == DisplayMode::ExpandCurrentPath {
            current.extend(active_paths.intersection(&cache.parents).cloned());
            if let Some(rename) = &outline.rename {
                current.extend(ancestors(&rename.path));
            }
            if let Some(held) = &outline.held {
                current.extend(held.open.intersection(&cache.parents).cloned());
            }
        }
        let shown_for = (
            outline.display,
            outline.expanded.clone(),
            current,
            pending_path.clone(),
        );
        let pending_changed = cache.shown_for.3 != pending_path;
        if pending_changed || cache.rows.is_empty() || cache.shown_for != shown_for {
            let (display, expanded, current, _) = &shown_for;
            let pending_tree = pending_new.and_then(|(_, placement, entry)| {
                let mut tree = cache.tree.to_vec();
                placement.apply(&mut tree, entry)?;
                let parents = panel_paths(&tree, 0, None).0;
                Some((tree, parents))
            });
            let (tree, parents) = match &pending_tree {
                Some((tree, parents)) => (tree.as_slice(), parents),
                None => (&*cache.tree, &cache.parents),
            };
            let collapsed: BTreeSet<_> = parents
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
            // A changed branch below a closed ancestor does not change the row list.
            if pending_changed
                || cache.rows.is_empty()
                || outline
                    .collapsed
                    .symmetric_difference(&collapsed)
                    .any(|path| (1..path.len()).all(|depth| !collapsed.contains(&path[..depth])))
            {
                cache.rows = Arc::new(rows(tree, &collapsed));
            }
            outline.collapsed = collapsed;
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

    /// Applies one outline edit as an undoable metadata change of the shared document, and says
    /// whether it did.
    fn edit_outline(
        &mut self,
        name: &'static str,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Vec<Value>) -> Option<EditOutcome>,
    ) -> bool {
        if self.editor.busy() {
            return false;
        }
        let Some((doc, mut edits)) = self.edit_snapshot() else {
            return false;
        };
        let doc_id = doc.id;
        if !self.bookmark_projection_current(cx)
            || self.shared().is_some_and(|shared| shared.read(cx).paging)
        {
            return false;
        }
        let mut next = edits.metadata().clone();
        let Some(items) = next.bookmarks.as_mut() else {
            self.editor.feedback_key("bookmarks.unavailable");
            cx.notify();
            return false;
        };
        let Some(outcome) = change(items) else {
            return false;
        };
        let applied = match edits.set_metadata(next) {
            Ok(true) => {
                let new_gen = edits.generation();
                if !self.commit_edits(edits, cx) {
                    return false;
                }
                if let Some(outline) = self.outline() {
                    match outcome.ops.first() {
                        Some(EditOp::Add { .. }) => {
                            outline.marked = None;
                            outline.selection = Selection::single(outcome.selected.clone());
                        }
                        Some(EditOp::Rename) | None => {}
                        Some(EditOp::Move { .. } | EditOp::Remove { .. }) => {
                            outline
                                .selection
                                .retarget(|path| remap_path(path, &outcome.ops));
                            outline.marked = outline.marked.take().and_then(|(page, path)| {
                                Some((page, remap_path(&path, &outcome.ops)?))
                            });
                            if outline.selection.chosen.is_empty() {
                                outline.selection = Selection::single(outcome.selected.clone());
                            } else if outcome.selected.is_some() {
                                outline.selection.cursor = outcome.selected.clone();
                            }
                        }
                    }
                    // Opened branches follow the edit (SB-B4), and its result stays in view.
                    for op in &outcome.ops {
                        outline.expanded = remap_paths(&outline.expanded, op);
                    }
                    if let Some(path) = &outcome.selected {
                        outline.expanded.extend(ancestors(path));
                    }
                    outline.bookmark_edit_toast = None;
                    outline.last_committed_new = None;
                    outline.local_source_key = Some((doc_id, new_gen));
                }
                // An inline insertion scrolls after its preview has left the tree.
                if !self.has_pending_new_bookmark() {
                    self.scroll_selected_bookmark_into_view();
                }
                if matches!(outcome.ops.first(), Some(EditOp::Move { .. })) {
                    self.offer_bookmark_undo(BookmarkChange::Moved, cx);
                }
                self.record(json!({"event": "bookmarks-edited", "edit": name}));
                true
            }
            Ok(false) => false,
            Err(error) => {
                self.editor
                    .feedback_error("errors.annotation.bookmarks", &error);
                false
            }
        };
        cx.notify();
        applied
    }

    fn selected_bookmark(&self) -> Option<Path> {
        self.tab
            .sidebar
            .as_ref()?
            .outline
            .selection
            .cursor
            .clone()
            .filter(|p| !p.is_empty())
    }

    fn chosen_bookmarks(&self) -> BTreeSet<Path> {
        self.tab
            .sidebar
            .as_ref()
            .map(|sidebar| sidebar.outline.selection.chosen.clone())
            .unwrap_or_default()
    }

    /// What the menu of the bookmark at `path` styles: every chosen one when it is among
    /// them, else itself.
    fn style_targets(&self, path: &[usize]) -> Vec<Path> {
        let chosen = self.chosen_bookmarks();
        if chosen.contains(path) {
            chosen.into_iter().collect()
        } else {
            vec![path.to_vec()]
        }
    }

    /// As [`Self::style_targets`], for removal: a branch goes with its children.
    fn removal_targets(&self, path: &[usize]) -> Vec<Path> {
        let chosen = self.chosen_bookmarks();
        if chosen.contains(path) {
            roots(&chosen)
        } else {
            vec![path.to_vec()]
        }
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

    fn current_outline_source_key(&self) -> Option<(u64, u64)> {
        let doc = self.document.as_ref()?;
        let edits = doc.edits.as_ref()?;
        (matches!(doc.source, Source::Pdf(_)) && edits.metadata().bookmarks.is_some())
            .then_some((doc.id, edits.generation()))
    }

    /// PDF XYZ names the left and top edges of the window, even after a view turn.
    #[cfg(test)]
    pub(super) fn reading_point(&self, number: usize, clip: bool) -> Option<[f64; 2]> {
        self.reading_point_in(number, clip, false)
    }

    /// Reading point of the picture currently painted on screen (any interactive
    /// held picture — zoom or same-page jump — otherwise the live geometry).
    pub(super) fn displayed_reading_point(&self, number: usize, clip: bool) -> Option<[f64; 2]> {
        self.reading_point_in(number, clip, true)
    }

    fn reading_point_in(&self, number: usize, clip: bool, held: bool) -> Option<[f64; 2]> {
        let (g, scroll, rotation, continuous, row) =
            match held.then(|| self.displayed_held_view()).flatten() {
                Some(v) => (
                    &*v.geometry,
                    v.scroll,
                    v.rotation,
                    v.continuous,
                    v.view_mode.row_bounds(v.page, self.pages().len()),
                ),
                None => (
                    self.geometry.as_deref()?,
                    self.scroll,
                    self.rotation,
                    self.continuous,
                    self.row(),
                ),
            };
        let local = if continuous {
            number.checked_sub(1)?
        } else {
            (number >= row.0 && number <= row.1).then(|| number - row.0)?
        };
        let rect = g.page_rects.get(local)?;
        let x = (scroll.left - rect.left) / rect.width;
        let y = (scroll.top + g.physical_scroll_origin - rect.top) / rect.height;
        let mut turned = *self.pages().get(number.checked_sub(1)?)?;
        turned.rotation = (turned.rotation + rotation) % 360;
        let point = if clip {
            [x, y].map(|v| v.clamp(0., 1.))
        } else {
            [x, y]
        };
        Some(crate::pilot_edit::geometry::pdf_point(turned, point))
    }

    pub(super) fn current_bookmark(&self, title: &str) -> Value {
        let page = self.displayed_page();
        let index = page.saturating_sub(1);
        let Some([x, y]) = self.displayed_reading_point(page, true) else {
            return new_entry_at(title, index as u32, 0.);
        };
        let [_, ratio] = crate::pilot_edit::geometry::marker_point(self.pages()[index], [x, y]);
        let mut entry = new_entry_at(title, index as u32, ratio);
        entry["originalDestination"] = json!({
            "sourceTarget": index, "kind": "XYZ", "coordinates": [x, y, null]
        });
        entry
    }

    pub(super) fn pdf_anchor(
        &self,
        number: usize,
        dest: Destination,
        ratio: Option<f64>,
    ) -> Option<super::NavigationTarget> {
        let page = *self.pages().get(number.checked_sub(1)?)?;
        let axes = dest
            .fractions(page, self.rotation)
            .map(|v| v.map(|x| x.clamp(0., 1.)));
        let keep = axes.map(|v| dest.xyz && v.is_none());
        let same = number == self.page && self.displayed_held_view().is_none();
        let [mut x, mut y] = if keep.contains(&true) {
            // A retained edge can lie on the neighbouring leaf. Only the viewport
            // bounds constrain it, even when it falls outside the destination page.
            let inherited = dest
                .retaining(|| self.displayed_reading_point(self.displayed_page(), false))
                .fractions(page, self.rotation);
            [axes[0].or(inherited[0]), axes[1].or(inherited[1])]
        } else {
            axes
        };
        if !dest.xyz
            && x.is_none()
            && y.is_none()
            && let Some(v) = ratio.filter(|v| *v > 0.)
        {
            match self.rotation {
                90 => x = Some(1. - v),
                180 => y = Some(1. - v),
                270 => x = Some(v),
                _ => y = Some(v),
            }
        }
        let zoom = dest
            .magnification(page, self.rotation, self.viewport)
            .map(|scale| {
                let (id, generation) = self.layout_identity();
                let mut cache = self.layout_cache.borrow_mut();
                // Manual zoom can normalize page widths even when leaving Fit Height.
                cache.prepare_metrics(
                    id,
                    generation,
                    self.pages(),
                    self.rotation,
                    self.equalize_widths,
                    self.continuous && !self.equalize_widths,
                    self.view_mode,
                );
                super::Zoom::Manual(crate::layout::clamp_manual_zoom(
                    scale / cache.page_scale(number),
                ))
            });
        let mut anchor = crate::layout::Anchor::page_start(number);
        if let Some(x) = x {
            anchor.page_x_fraction = x;
            anchor.viewport_x_fraction = if dest.centred() { 0.5 } else { 0. };
        }
        if let Some(y) = y
            && (zoom.is_some() || keep[1] || !self.fits_height(number))
        {
            anchor.page_y_fraction = y;
            anchor.affinity = crate::layout::Affinity::Center;
        }
        Some(super::NavigationTarget {
            zoom,
            page: number,
            anchor,
            keep: keep.map(|axis| same && axis && zoom.is_none()),
        })
    }

    fn default_bookmark_title(&self, page_one_based: usize, cx: &gpui::App) -> String {
        let page_text = self
            .document
            .as_ref()
            .and_then(|doc| doc.labels.label(page_one_based))
            .unwrap_or_else(|| page_one_based.to_string());
        cx.global::<Settings>()
            .active
            .strings
            .text("bookmarks.defaultPageTitle")
            .replace("{page}", &page_text)
    }

    /// Starts naming a new bookmark for the current page position without committing it until
    /// confirmed (Enter or focus leaving). Escape drops it cleanly; an empty name falls back to
    /// `"Page N"`. Opens any closed parent and scrolls the new row into view.
    fn start_new_bookmark(
        &mut self,
        placement: NewBookmarkPlacement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable() || self.editor.busy() {
            return;
        }
        self.commit_inline_editors(window, cx);
        if self
            .tab
            .sidebar
            .as_ref()
            .is_some_and(|s| s.outline.rename.is_some())
        {
            return;
        }
        let Some((_, _, is_djvu)) = self.sync_outline() else {
            return;
        };
        if is_djvu {
            return;
        }
        let fallback_title = self.default_bookmark_title(self.displayed_page().max(1), cx);
        let entry = self.current_bookmark(&fallback_title);
        let Some((new_path, anchor)) = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|s| s.outline.cache.as_ref())
            .and_then(|cache| {
                let mut preview = cache.tree.to_vec();
                let outcome = placement.apply(&mut preview, entry.clone())?;
                let new_path = outcome.selected?;
                let anchor = match &placement {
                    NewBookmarkPlacement::After(Some(path))
                    | NewBookmarkPlacement::Before(path)
                    | NewBookmarkPlacement::Child(path) => capture_identity(&cache.tree, path),
                    NewBookmarkPlacement::After(None) => None,
                };
                Some((new_path, anchor))
            })
        else {
            return;
        };
        let label = text(cx, "bookmarks.rename");
        let field = cx.new(|cx| {
            Field::inline_search(&fallback_title, label, cx).with_max_bytes(MAX_TITLE_BYTES)
        });
        field.update(cx, |field, cx| field.select_all_text(window, cx));
        let focus = field.focus_handle(cx);
        let blur = std::rc::Rc::new(cx.on_blur(&focus, window, |viewer, window, cx| {
            viewer.commit_rename_on_leave(window, cx);
        }));
        window.focus(&focus, cx);
        if let Some(outline) = self.outline() {
            outline.drag = None;
            outline.marked = None;
            outline.last_committed_new = None;
            outline.press_override = None;
            outline.next_pending_id = outline.next_pending_id.wrapping_add(1).max(1);
            let pending_id = outline.next_pending_id;
            outline.selection = Selection::single(Some(new_path.clone()));
            outline.expanded.extend(ancestors(&new_path));
            outline.rename = Some(RenameState {
                path: new_path,
                field,
                kind: RenameKind::New {
                    id: pending_id,
                    placement,
                    entry,
                    fallback_title,
                    anchor,
                },
                _blur: blur,
            });
        }
        self.scroll_selected_bookmark_into_view();
        cx.notify();
    }

    /// Inserts a new bookmark for the current place after the selected/current bookmark, or at
    /// the top level when none applies.
    pub(super) fn add_bookmark(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_bookmark_at(true, window, cx);
    }

    /// Toolbar `+` / empty-state button: prefers the visibly current bookmark after scrolling to
    /// another page, or the selected bookmark when on its page or explicitly chosen.
    pub(super) fn add_bookmark_from_toolbar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_bookmark_at(false, window, cx);
    }

    fn add_bookmark_at(
        &mut self,
        prefer_selected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable() || self.editor.busy() {
            return;
        }
        self.commit_inline_editors(window, cx);
        if self
            .tab
            .sidebar
            .as_ref()
            .is_some_and(|s| s.outline.rename.is_some())
        {
            return;
        }
        let Some((_, active_paths, is_djvu)) = self.sync_outline() else {
            return;
        };
        if is_djvu {
            return;
        }
        let selected = self.selected_bookmark();
        let current = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|s| s.outline.current_row(&active_paths));
        let chosen_many = self.chosen_bookmarks().len() > 1;
        let has_marked = self
            .tab
            .sidebar
            .as_ref()
            .is_some_and(|s| s.outline.marked.is_some());
        let page_index = self.page.saturating_sub(1) as u64;
        let selected_matches_page = selected.as_ref().is_some_and(|path| {
            self.tab
                .sidebar
                .as_ref()
                .and_then(|s| s.outline.cache.as_ref())
                .and_then(|c| entry_at(&c.tree, path))
                .and_then(|entry| entry["pageIndex"].as_u64())
                == Some(page_index)
        });
        let after = if prefer_selected || chosen_many || has_marked || selected_matches_page {
            selected.or(current)
        } else {
            current.or(selected)
        }
        .filter(|path| {
            self.tab
                .sidebar
                .as_ref()
                .and_then(|s| s.outline.cache.as_ref())
                .is_some_and(|c| entry_at(&c.tree, path).is_some())
        });
        self.start_new_bookmark(NewBookmarkPlacement::After(after), window, cx);
    }

    pub(super) fn bookmark_menu_state(&mut self, path: &[usize]) -> Option<BookmarkMenuState> {
        let (_, _, is_djvu) = self.sync_outline()?;
        let editable = !is_djvu && self.editable();
        let targets = self.style_targets(path);
        let removed = self.removal_targets(path).len();
        let tree = &self.tab.sidebar.as_ref()?.outline.cache.as_ref()?.tree;
        let clicked = entry_at(tree, path)?;
        let entries: Vec<&Value> = targets
            .iter()
            .filter_map(|path| entry_at(tree, path))
            .collect();
        let all = |flag: &str| entries.iter().all(|entry| entry[flag] == true);
        let color = shown_color(clicked);
        let color_mixed = entries.iter().any(|entry| shown_color(entry) != color);
        Some(BookmarkMenuState {
            bold: all("bold"),
            italic: all("italic"),
            color: color.filter(|_| !color_mixed),
            color_mixed,
            styled: entries.len(),
            removed,
            editable,
            can_move_up: edit::can_shift(tree, path, false),
            can_move_down: edit::can_shift(tree, path, true),
            can_indent: edit::can_indent(tree, path),
            can_outdent: edit::can_outdent(path),
            can_add_child: edit::can_add_child(path),
        })
    }

    fn bookmark_projection_current(&self, cx: &gpui::App) -> bool {
        let Some((_, generation)) = self.current_outline_source_key() else {
            return self
                .document
                .as_ref()
                .is_some_and(|doc| matches!(doc.source, Source::Djvu(_)));
        };
        self.shared()
            .and_then(|s| s.read(cx).edits.as_ref())
            .is_some_and(|edits| edits.generation() == generation)
    }

    pub(super) fn bookmark_identity(&mut self, path: &[usize]) -> Option<RowTarget> {
        self.sync_outline()?;
        let cache = self.tab.sidebar.as_ref()?.outline.cache.as_ref()?;
        Some(RowTarget {
            path: path.to_vec(),
            source_key: cache.source_key,
            identity: Some(Arc::new(capture_identity(&cache.tree, path)?)),
            preview: None,
        })
    }

    /// A path only identifies an entry in the generation that supplied it. A committed
    /// preview proves its own insertion. A menu may also follow a uniquely identified entry.
    pub(super) fn bookmark_target_path(
        &mut self,
        target: &RowTarget,
        cx: &gpui::App,
    ) -> Option<Path> {
        self.sync_outline()?;
        if !self.bookmark_projection_current(cx) {
            return None;
        }
        let outline = &self.tab.sidebar.as_ref()?.outline;
        let cache = outline.cache.as_ref()?;
        if cache.source_key.0 != target.source_key.0 {
            return None;
        }
        if let Some(id) = target.preview {
            if outline.last_committed_new != Some(id) {
                return None;
            }
        } else if cache.source_key != target.source_key {
            return relocate_identity(&cache.tree, target.identity.as_ref()?);
        }
        entry_at(&cache.tree, &target.path)?;
        Some(target.path.clone())
    }

    /// Bold, italic or a colour from the open bookmark menu. The menu stays, rebuilt on the
    /// entry as it is now, so the next choice finds it again.
    pub(super) fn restyle_from_menu(
        &mut self,
        target: RowTarget,
        choice: super::context_menu::BookmarkChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = self.bookmark_target_path(&target, cx);
        if let Some(path) = &path {
            self.apply_bookmark_choice_at(path.clone(), choice, window, cx);
        }
        match path.and_then(|path| self.bookmark_menu_entries(&path, cx)) {
            Some(entries) => self.update_menu(|shown| *shown = entries, cx),
            None => self.close_menu(window, cx),
        }
    }

    pub(super) fn apply_bookmark_choice(
        &mut self,
        target: RowTarget,
        choice: super::context_menu::BookmarkChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.bookmark_target_path(&target, cx) else {
            self.close_menu(window, cx);
            return;
        };
        self.apply_bookmark_choice_at(path, choice, window, cx);
    }

    fn apply_bookmark_choice_at(
        &mut self,
        path: Path,
        choice: super::context_menu::BookmarkChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::context_menu::BookmarkChoice::*;
        match choice {
            Edit => {
                if let Some(outline) = self.outline() {
                    outline.selection.cursor = Some(path);
                }
                self.start_rename(window, cx);
            }
            MoveUp => {
                self.edit_outline("move", cx, |items| edit::shift(items, &path, false));
            }
            MoveDown => {
                self.edit_outline("move", cx, |items| edit::shift(items, &path, true));
            }
            Indent => {
                self.edit_outline("indent", cx, |items| edit::indent(items, &path));
            }
            Outdent => {
                self.edit_outline("outdent", cx, |items| edit::outdent(items, &path));
            }
            AddSiblingAbove => {
                self.start_new_bookmark(NewBookmarkPlacement::Before(path), window, cx);
            }
            AddSiblingBelow => {
                self.start_new_bookmark(NewBookmarkPlacement::After(Some(path)), window, cx);
            }
            AddChild => {
                self.start_new_bookmark(NewBookmarkPlacement::Child(path), window, cx);
            }
            ToggleBold => {
                let targets = self.style_targets(&path);
                self.edit_outline("bold", cx, |items| {
                    edit::toggle_flag(items, &targets, "bold")
                });
            }
            ToggleItalic => {
                let targets = self.style_targets(&path);
                self.edit_outline("italic", cx, |items| {
                    edit::toggle_flag(items, &targets, "italic")
                });
            }
            SetColor(color) => {
                let targets = self.style_targets(&path);
                self.edit_outline("color", cx, |items| edit::set_color(items, &targets, color));
            }
            Remove => {
                let targets = self.removal_targets(&path);
                self.remove_bookmarks(&targets, cx);
            }
        }
    }

    fn remove_bookmarks(&mut self, targets: &[Path], cx: &mut Context<Self>) {
        let count = targets.len();
        if count == 0 {
            return;
        }
        let title = if let [path] = targets {
            self.outline()
                .and_then(|outline| outline.cache.as_ref())
                .and_then(|cache| entry_at(&cache.tree, path))
                .and_then(|entry| entry["title"].as_str())
                .filter(|title| !title.is_empty())
                .map(str::to_owned)
        } else {
            None
        };
        if self.edit_outline("remove", cx, |items| edit::remove_many(items, targets)) {
            self.offer_bookmark_undo(BookmarkChange::Removed(count, title), cx);
        }
    }

    fn offer_bookmark_undo(&mut self, change: BookmarkChange, cx: &mut Context<Self>) {
        if let Some(owner) = self.shared().map(gpui::Entity::entity_id)
            && let Some(source_key) = self.current_outline_source_key()
            && let Some(outline) = self.outline()
        {
            outline.toast_seq = outline.toast_seq.wrapping_add(1).max(1);
            outline.bookmark_edit_toast = Some(BookmarkToast {
                owner,
                seq: outline.toast_seq,
                change,
                source_key,
            });
            cx.notify();
        }
    }

    fn clear_bookmark_edit_toast(&mut self, seq: u64, cx: &mut Context<Self>) {
        if let Some(outline) = self.outline()
            && outline
                .bookmark_edit_toast
                .as_ref()
                .is_some_and(|t| t.seq == seq)
        {
            outline.bookmark_edit_toast = None;
            cx.notify();
        }
    }

    fn can_undo_bookmark_edit(&self, toast: &BookmarkToast, cx: &gpui::App) -> bool {
        self.current_outline_source_key() == Some(toast.source_key)
            && self
                .shared()
                .filter(|shared| shared.entity_id() == toast.owner)
                .and_then(|shared| shared.read(cx).edits.as_ref())
                .is_some_and(|edits| edits.generation() == toast.source_key.1 && edits.can_undo())
    }

    fn undo_bookmark_edit(&mut self, toast: &BookmarkToast, cx: &mut Context<Self>) {
        if self
            .tab
            .sidebar
            .as_ref()
            .and_then(|s| s.outline.bookmark_edit_toast.as_ref())
            != Some(toast)
        {
            return;
        }
        if self.can_undo_bookmark_edit(toast, cx)
            && !self.shared().is_some_and(|shared| shared.read(cx).paging)
        {
            self.history(false, cx);
        }
        if !self.can_undo_bookmark_edit(toast, cx) {
            self.clear_bookmark_edit_toast(toast.seq, cx);
        }
    }

    /// Emits the active bookmark Undo offer into the window toast stack.
    pub(super) fn bookmark_toast(
        &self,
        tab_id: &str,
        viewer: &gpui::Entity<Viewer>,
        cx: &gpui::App,
    ) -> Option<crate::ui::ToastItem> {
        let toast = self
            .tab
            .sidebar
            .as_ref()?
            .outline
            .bookmark_edit_toast
            .as_ref()?;
        if !self.can_undo_bookmark_edit(toast, cx) {
            return None;
        }
        let strings = &cx.global::<Settings>().active.strings;
        let title = match &toast.change {
            BookmarkChange::Moved => strings.text("bookmarks.moved").to_owned(),
            BookmarkChange::Removed(1, Some(name)) => {
                format!("{} · {name}", strings.text("bookmarks.removed"))
            }
            BookmarkChange::Removed(1, None) => strings.text("bookmarks.removed").to_owned(),
            BookmarkChange::Removed(count, _) => strings.count("bookmarks.removedMany", *count),
        };
        let undo_label = strings.text("menu.undo").to_owned();
        let seq = toast.seq;
        let toast = toast.clone();
        let undo_viewer = viewer.downgrade();
        let dismiss_viewer = viewer.downgrade();
        let expire_viewer = viewer.downgrade();
        Some(
            crate::ui::ToastItem::new(
                format!("bookmark-edit-{tab_id}"),
                crate::ui::ToastTone::Info,
                title,
            )
            .revision(seq)
            .lifetime(crate::ui::ToastLifetime::SavedFile)
            .action(crate::ui::ToastAction::new(
                "undo",
                undo_label,
                move |_, cx| {
                    let _ = undo_viewer.update(cx, |viewer, cx| {
                        viewer.undo_bookmark_edit(&toast, cx);
                    });
                },
            ))
            .on_dismiss(move |_, cx| {
                let _ = dismiss_viewer.update(cx, |viewer, cx| {
                    viewer.clear_bookmark_edit_toast(seq, cx);
                });
            })
            .on_expire(move |cx| {
                let _ = expire_viewer.update(cx, |viewer, cx| {
                    viewer.clear_bookmark_edit_toast(seq, cx);
                });
            }),
        )
    }

    fn remove_bookmark(&mut self, cx: &mut Context<Self>) {
        let targets = roots(&self.chosen_bookmarks());
        self.remove_bookmarks(&targets, cx);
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

    fn drop_bookmarks(
        &mut self,
        sources: &[Path],
        destination: DropDestination,
        cx: &mut Context<Self>,
    ) {
        self.edit_outline("move", cx, |items| {
            edit::move_many(items, sources, &destination)
        });
    }

    fn has_pending_new_bookmark(&self) -> bool {
        self.tab
            .sidebar
            .as_ref()
            .and_then(|s| s.outline.rename.as_ref())
            .is_some_and(|r| matches!(r.kind, RenameKind::New { .. }))
    }

    fn pending_rename_focus(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        self.tab
            .sidebar
            .as_ref()
            .and_then(|s| s.outline.rename.as_ref())
            .map(|r| r.field.focus_handle(cx))
    }

    /// The linked view removed or changed the insertion anchor. Keep the field and
    /// original destination, and require a new, explicit choice before committing.
    fn choose_bookmark_target(
        &mut self,
        path: Option<Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.bookmark_projection_current(cx) {
            return;
        }
        let Some(outline) = self.outline() else {
            return;
        };
        let Some(rename) = outline.rename.as_mut().filter(|r| r.path.is_empty()) else {
            return;
        };
        let Some(cache) = &outline.cache else {
            return;
        };
        let identity = path
            .as_ref()
            .and_then(|path| capture_identity(&cache.tree, path));
        match &mut rename.kind {
            RenameKind::Existing(target) => {
                let (Some(path), Some(identity)) = (path, identity) else {
                    return;
                };
                *target = identity;
                rename.path = path;
            }
            RenameKind::New {
                placement,
                entry,
                anchor,
                id,
                ..
            } => {
                let next = path.map_or(
                    NewBookmarkPlacement::After(None),
                    NewBookmarkPlacement::Child,
                );
                let Some(inserted) = next
                    .apply(&mut cache.tree.to_vec(), entry.clone())
                    .and_then(|edit| edit.selected)
                else {
                    return;
                };
                *placement = next;
                *anchor = identity;
                outline.next_pending_id = outline.next_pending_id.wrapping_add(1);
                *id = outline.next_pending_id;
                rename.path = inserted;
            }
        }
        outline.expanded.extend(ancestors(&rename.path));
        outline.selection = Selection::single(Some(rename.path.clone()));
        window.focus(&rename.field.focus_handle(cx), cx);
        self.scroll_selected_bookmark_into_view();
        cx.notify();
    }

    /// Commits any active inline editor and resolves a rendered row target against the committed
    /// `cache.tree`. Returns `None` if a pending new bookmark was skipped (IME composition) or
    /// failed to commit, so a row interaction can never act on the wrong sibling.
    fn resolve_row_target(
        &mut self,
        target: &RowTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Path> {
        self.commit_inline_editors(window, cx);
        if self
            .outline()?
            .rename
            .as_ref()
            .is_some_and(|r| !r.path.is_empty())
        {
            return None;
        }
        self.bookmark_target_path(target, cx)
    }

    /// Runs on `MouseDown` for a row, chevron, or `⋯` button so a pending new bookmark transition
    /// is resolved before GPUI's blur/redraw cycle can shift another sibling under the held
    /// pointer before `MouseUp`.
    fn begin_bookmark_press(
        &mut self,
        target: &RowTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Path> {
        let resolved = self.resolve_row_target(target, window, cx);
        if resolved.is_none()
            && let Some(focus) = self.pending_rename_focus(cx)
        {
            window.focus(&focus, cx);
        }
        if let Some(outline) = self.outline() {
            outline.press_override = Some(resolved.as_ref().map(|_| target.clone()));
        }
        resolved
    }

    /// Resolves a row/button `on_click`, honouring any pending-new outcome recorded on `MouseDown`.
    fn resolve_click_target(
        &mut self,
        target: &RowTarget,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Path> {
        let press_override = self
            .outline()
            .and_then(|outline| outline.press_override.take());
        if matches!(event, ClickEvent::Mouse(_))
            && let Some(captured) = press_override
        {
            return self.bookmark_target_path(&captured?, cx);
        }
        self.resolve_row_target(target, window, cx)
    }

    fn resolve_row_for_click(
        &mut self,
        target: &RowTarget,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Row> {
        let path = self.resolve_click_target(target, event, window, cx)?;
        let (shown, _, _) = self.sync_outline()?;
        shown.iter().find(|row| row.path == path).cloned()
    }

    fn bookmark_press(
        viewer: gpui::Entity<Self>,
        target: RowTarget,
        focus: gpui::FocusHandle,
        grip: bool,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) {
        move |event, window, cx| {
            if grip {
                cx.stop_propagation();
            }
            viewer.update(cx, |viewer, cx| {
                if let Some(path) = viewer.begin_bookmark_press(&target, window, cx) {
                    window.focus(&focus, cx);
                    viewer.bookmark_row_press(path, event.position, grip, cx);
                } else if viewer.has_pending_new_bookmark() {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            });
        }
    }

    fn bookmark_row_press(
        &mut self,
        source: Path,
        start: Point<Pixels>,
        allow_drag: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(outline) = self.outline() {
            // A fresh pointer press on any row always starts a new gesture,
            // clearing any leftover suppression from a prior cross-row drag or
            // Escape-cancelled drag where no source-row click fired.
            outline.suppress_next_click = false;
        }
        if allow_drag {
            self.bookmark_drag_press(source, start, cx);
        }
    }

    fn bookmark_row_click(
        &mut self,
        clicked: &Row,
        modifiers: gpui::Modifiers,
        cx: &mut Context<Self>,
    ) {
        if let Some(outline) = self.outline()
            && outline.suppress_next_click
        {
            outline.suppress_next_click = false;
            return;
        }
        let toggle = modifiers.platform || modifiers.control;
        // On editable PDFs, a modified click chooses rows without turning the page.
        if self.editable() && (modifiers.shift || toggle) {
            let page = self.page;
            if let Some((shown, _, false)) = self.sync_outline()
                && let Some(outline) = self.outline()
            {
                if modifiers.shift {
                    outline.selection.extend(clicked.path.clone(), &shown);
                } else {
                    outline.selection.toggle(clicked.path.clone());
                }
                outline.marked = Some((page, clicked.path.clone()));
                cx.notify();
                return;
            }
        }
        // Selecting a page-only bookmark should not move a reader already on
        // that page. A second activation and Enter explicitly seek its start.
        let keep_place = clicked.page == Some(self.page.saturating_sub(1) as u64)
            && clicked.page_y_ratio.is_none()
            && self
                .outline()
                .is_some_and(|outline| outline.active.as_ref() != Some(&clicked.path));
        if let Some(outline) = self.outline() {
            outline.selection = Selection::single(Some(clicked.path.clone()));
            if keep_place {
                outline.active = Some(clicked.path.clone());
            }
            outline.marked = None;
        }
        self.hold_branches(cx);
        if !keep_place {
            self.go_to_bookmark(clicked, cx);
        }
        cx.notify();
    }

    /// Keeps the rows in place until the second click of a double-click can no longer come.
    fn hold_branches(&mut self, cx: &mut Context<Self>) {
        let Some(outline) = self.outline() else {
            return;
        };
        let Some(cache) = &outline.cache else {
            return;
        };
        let (_, _, open, _) = &cache.shown_for;
        outline.held = Some(HeldBranches {
            open: open.clone(),
            over: false,
            _timer: cx.spawn(async move |this, cx| {
                cx.background_executor().timer(DOUBLE_CLICK_TIME).await;
                let _ = this.update(cx, |viewer, cx| {
                    if let Some(held) = viewer.outline().and_then(|outline| outline.held.as_mut()) {
                        held.over = true;
                        cx.notify();
                    }
                });
            }),
        });
    }

    /// The second click of a double-click renames the row in place. The first one already went to
    /// the bookmark, so this does not go there again. No field opens while the document takes no
    /// edit, nor for a file that may not be written. That answer can come late: by then the field
    /// opens only while the bookmarks still have the focus, and on the bookmark that was clicked.
    fn rename_clicked_bookmark(
        &mut self,
        clicked: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A slow double-click or a linked edit can put a different title under the pointer.
        // Only the first click selects a bookmark.
        if self.selected_bookmark().as_ref() != Some(&clicked.path) || !self.takes_rename() {
            return;
        }
        let Some(file) = self.shared().map(|shared| shared.read(cx).destination()) else {
            return;
        };
        let Some(target) = self.bookmark_identity(&clicked.path) else {
            return;
        };
        // A file on a slow drive must not hold the window.
        let writable = cx
            .background_executor()
            .spawn(async move { crate::store::publication::assert_writable(&file).is_ok() });
        cx.spawn_in(window, async move |this, cx| {
            if !writable.await {
                return;
            }
            let _ = this.update_in(cx, |viewer, window, cx| {
                let focused = viewer
                    .tab
                    .sidebar
                    .as_ref()
                    .is_some_and(|sidebar| sidebar.focuses.outline.is_focused(window));
                if !focused || !viewer.takes_rename() {
                    return;
                }
                let place = viewer.bookmark_target_path(&target, cx);
                if place.is_some() && place == viewer.selected_bookmark() {
                    viewer.start_rename(window, cx);
                }
            });
        })
        .detach();
    }

    /// Whether a new title would be taken now: the edits are read and no job runs.
    fn takes_rename(&self) -> bool {
        self.editable() && !self.editor.busy()
    }

    fn bookmark_drag_press(&mut self, source: Path, start: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        if let Some(outline) = self.outline() {
            if outline.rename.is_some() {
                return;
            }
            outline.drag = Some(BookmarkDrag {
                moving: vec![source.clone()],
                source,
                start,
                active: false,
                pointer_y: None,
                target: None,
                auto_scroll_task: None,
                auto_expand_path: None,
                auto_expand_task: None,
            });
            outline.suppress_next_click = false;
        }
        cx.notify();
    }

    pub(super) fn cancel_bookmark_drag(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(outline) = self.outline() else {
            return false;
        };
        let Some(drag) = outline.drag.take() else {
            return false;
        };
        if drag.active {
            outline.suppress_next_click = true;
        }
        cx.notify();
        drag.active
    }

    fn bookmark_drag_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(start) = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|s| s.outline.drag.as_ref())
            .map(|d| (d.start, d.active, d.source.clone()))
        else {
            return;
        };
        if !event.dragging() {
            self.cancel_bookmark_drag(cx);
            return;
        }
        let (press_start, was_active, source) = start;
        if !was_active {
            let moved = event.position - press_start;
            if f32::from(moved.x).hypot(f32::from(moved.y)) < BOOKMARK_DRAG_START {
                return;
            }
            self.close_menu(window, cx);
            if let Some(outline) = self.outline() {
                // Dragging a chosen row takes every chosen one; another row is chosen alone.
                if !outline.selection.chosen.contains(&source) {
                    outline.selection = Selection::single(Some(source));
                }
                if let Some(drag) = outline.drag.as_mut() {
                    drag.moving = roots(&outline.selection.chosen);
                    drag.active = true;
                }
            }
        }
        self.refresh_bookmark_drag_target(f32::from(event.position.y));
        self.sync_bookmark_auto_scroll(cx);
        self.sync_bookmark_auto_expand(cx);
        cx.notify();
    }

    fn bookmark_drag_finish(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.outline().and_then(|outline| outline.drag.take()) else {
            return;
        };
        if !drag.active {
            return;
        }
        if let Some(outline) = self.outline() {
            outline.suppress_next_click = true;
        }
        if let Some(destination) = drag.target {
            self.drop_bookmarks(&drag.moving, destination, cx);
        } else {
            cx.notify();
        }
    }

    fn refresh_bookmark_drag_target(&mut self, pointer_y: f32) {
        let Some((shown, _, _)) = self.sync_outline() else {
            return;
        };
        let Some(outline) = self.outline() else {
            return;
        };
        let content_y = {
            let state = outline.scroll.0.borrow();
            let handle = &state.base_handle;
            super::thumbnails::drag_content_y(
                pointer_y,
                handle.bounds().origin.y.into(),
                -f32::from(handle.offset().y),
                handle.max_offset().y.into(),
            )
        };
        let row_height = outline.row_height;
        if let Some(drag) = outline.drag.as_mut() {
            drag.pointer_y = Some(pointer_y);
            drag.target = resolve_drop_destination(&drag.source, &shown, content_y, row_height)
                .filter(|destination| match destination {
                    DropDestination::RootEnd => true,
                    DropDestination::Target { path, .. } => drag
                        .moving
                        .iter()
                        .all(|moving| can_drop_bookmark(moving, path)),
                });
        }
    }

    fn sync_bookmark_auto_scroll(&mut self, cx: &mut Context<Self>) {
        let active_step = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|s| {
                let drag = s.outline.drag.as_ref().filter(|d| d.active)?;
                let py = drag.pointer_y?;
                let bounds = s.outline.scroll.0.borrow().base_handle.bounds();
                Some(bookmark_drag_edge_delta(
                    py,
                    f32::from(bounds.origin.y),
                    f32::from(bounds.size.height),
                ))
            })
            .unwrap_or(0.0);
        let Some(outline) = self.outline() else {
            return;
        };
        let Some(drag) = outline.drag.as_mut() else {
            return;
        };
        if active_step == 0.0 {
            drag.auto_scroll_task = None;
            return;
        }
        if drag.auto_scroll_task.is_some() {
            return;
        }
        drag.auto_scroll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(BOOKMARK_AUTO_SCROLL_INTERVAL)
                    .await;
                let keep = this
                    .update(cx, |viewer, cx| viewer.tick_bookmark_auto_scroll(cx))
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    fn tick_bookmark_auto_scroll(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((pointer_y, bounds, current_offset, max_y)) =
            self.tab.sidebar.as_ref().and_then(|s| {
                let drag = s.outline.drag.as_ref().filter(|d| d.active)?;
                let py = drag.pointer_y?;
                let base = &s.outline.scroll.0.borrow().base_handle;
                Some((
                    py,
                    base.bounds(),
                    base.offset(),
                    f32::from(base.max_offset().y),
                ))
            })
        else {
            if let Some(drag) = self.outline().and_then(|o| o.drag.as_mut()) {
                drag.auto_scroll_task = None;
            }
            return false;
        };
        let step = bookmark_drag_edge_delta(
            pointer_y,
            f32::from(bounds.origin.y),
            f32::from(bounds.size.height),
        );
        if step == 0.0 {
            if let Some(drag) = self.outline().and_then(|o| o.drag.as_mut()) {
                drag.auto_scroll_task = None;
            }
            return false;
        }
        let current_y = -f32::from(current_offset.y);
        let next_y = (current_y + step).clamp(0.0, max_y.max(0.0));
        if (next_y - current_y).abs() < 0.01 {
            if let Some(drag) = self.outline().and_then(|o| o.drag.as_mut()) {
                drag.auto_scroll_task = None;
            }
            return false;
        }
        if let Some(outline) = self.outline() {
            outline
                .scroll
                .0
                .borrow()
                .base_handle
                .set_offset(point(current_offset.x, px(-next_y)));
        }
        self.refresh_bookmark_drag_target(pointer_y);
        self.sync_bookmark_auto_expand(cx);
        cx.notify();
        true
    }

    fn sync_bookmark_auto_expand(&mut self, cx: &mut Context<Self>) {
        let candidate = self.tab.sidebar.as_ref().and_then(|s| {
            let drag = s.outline.drag.as_ref().filter(|d| d.active)?;
            let DropDestination::Target {
                path,
                position: DropPosition::Child,
            } = drag.target.as_ref()?
            else {
                return None;
            };
            s.outline.collapsed.contains(path).then(|| path.clone())
        });
        let Some(drag) = self.outline().and_then(|o| o.drag.as_mut()) else {
            return;
        };
        if drag.auto_expand_path == candidate {
            return;
        }
        drag.auto_expand_path = candidate.clone();
        drag.auto_expand_task = candidate.map(|path| {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(BOOKMARK_AUTO_EXPAND_DELAY)
                    .await;
                let _ = this.update(cx, |viewer, cx| {
                    let still_hovering = viewer
                        .tab
                        .sidebar
                        .as_ref()
                        .and_then(|s| s.outline.drag.as_ref())
                        .is_some_and(|d| d.active && d.auto_expand_path.as_ref() == Some(&path));
                    if !still_hovering {
                        return;
                    }
                    let pointer_y = viewer
                        .tab
                        .sidebar
                        .as_ref()
                        .and_then(|s| s.outline.drag.as_ref())
                        .and_then(|d| d.pointer_y);
                    viewer.set_expanded(&path, true, cx);
                    if let Some(drag) = viewer.outline().and_then(|o| o.drag.as_mut()) {
                        drag.auto_expand_path = None;
                        drag.auto_expand_task = None;
                    }
                    if let Some(py) = pointer_y {
                        viewer.refresh_bookmark_drag_target(py);
                    }
                    cx.notify();
                });
            })
        });
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        self.commit_rename_on_leave(window, cx);
        if self.pending_rename_focus(cx).is_some() {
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
        let label = text(cx, "bookmarks.rename");
        let field =
            cx.new(|cx| Field::inline_search(&title, label, cx).with_max_bytes(MAX_TITLE_BYTES));
        field.update(cx, |field, cx| field.select_all_text(window, cx));
        let focus = field.focus_handle(cx);
        let blur = std::rc::Rc::new(cx.on_blur(&focus, window, |viewer, window, cx| {
            viewer.commit_rename_on_leave(window, cx);
        }));
        window.focus(&focus, cx);
        if let Some(outline) = self.outline() {
            outline.drag = None;
            outline.rename = Some(RenameState {
                path,
                field,
                kind: RenameKind::Existing(target),
                _blur: blur,
            });
        }
        cx.notify();
    }

    /// Commits a bookmark rename (or pending new bookmark) when focus or context leaves the field,
    /// without stealing focus back to the outline tree.
    pub(super) fn commit_rename_on_leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .tab
            .sidebar
            .as_ref()
            .and_then(|s| s.outline.rename.as_ref())
            .is_some_and(|rename| rename.field.read(cx).is_composing())
        {
            return;
        }
        self.finish_rename_with(true, false, window, cx);
    }

    /// Commits a rename as it stands, composition included.
    pub(super) fn keep_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_rename_with(true, false, window, cx);
    }

    /// Keeps an unfocused composing bookmark rename before update-restart draft proof.
    pub(super) fn keep_unfocused_composing_rename(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keep = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|s| s.outline.rename.as_ref())
            .is_some_and(|rename| {
                rename.field.read(cx).is_composing()
                    && !rename.field.focus_handle(cx).is_focused(window)
            });
        if keep {
            self.keep_rename(window, cx);
        }
    }

    /// Opens the first bookmark for renaming and returns its inline field.
    #[cfg(test)]
    pub(crate) fn start_bookmark_rename_for_test(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Entity<Field> {
        self.toggle_sidebar(window, cx);
        self.show_sidebar_panel(crate::viewport::tab::Panel::Bookmarks, window, cx);
        let _ = self.sync_outline();
        self.outline().expect("outline").selection = Selection::single(Some(vec![0]));
        self.start_rename(window, cx);
        self.outline()
            .and_then(|outline| outline.rename.as_ref())
            .expect("the title is open")
            .field
            .clone()
    }

    /// Opens the first bookmark for renaming and types over its title.
    #[cfg(test)]
    pub(crate) fn type_bookmark_title(
        &mut self,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui::EntityInputHandler as _;
        let field = self.start_bookmark_rename_for_test(window, cx);
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, title, window, cx);
        });
    }

    pub(crate) fn composing_bookmark_title(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        let rename = self.tab.sidebar.as_ref()?.outline.rename.as_ref()?;
        rename
            .field
            .read(cx)
            .is_composing()
            .then(|| rename.field.focus_handle(cx))
    }

    pub(crate) fn is_typing_bookmark_title(&self) -> bool {
        let sidebar = self.tab.sidebar.as_ref();
        sidebar.is_some_and(|sidebar| sidebar.outline.rename.is_some())
    }

    fn finish_rename(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_rename_with(commit, true, window, cx);
    }

    fn finish_rename_with(
        &mut self,
        commit: bool,
        return_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = self.sync_outline();
        let Some(rename) = self.outline().and_then(|outline| outline.rename.clone()) else {
            return;
        };
        if commit && rename.path.is_empty() {
            return;
        }
        let title = rename.field.read(cx).text().trim().to_owned();
        let adding = matches!(rename.kind, RenameKind::New { .. });
        let accepted = match rename.kind {
            RenameKind::Existing(target) => {
                !commit
                    || title.is_empty()
                    || target.entry["title"] == title
                    || self.edit_outline("rename", cx, |items| {
                        edit::rename(items, &rename.path, &title)
                    })
            }
            RenameKind::New {
                id,
                placement,
                mut entry,
                fallback_title,
                ..
            } => {
                entry["title"] = Value::String(if title.is_empty() {
                    fallback_title
                } else {
                    title
                });
                let inserted = commit
                    && self.edit_outline(placement.edit_name(), cx, |items| {
                        placement.apply(items, entry)
                    });
                if let Some(outline) = self.outline() {
                    if inserted {
                        outline.last_committed_new = Some(id);
                    } else if !commit {
                        outline.selection = Selection::default();
                        if let Some(cache) = &outline.cache {
                            outline.expanded.retain(|path| cache.parents.contains(path));
                        }
                    }
                }
                !commit || inserted
            }
        };
        if accepted {
            if let Some(sidebar) = &mut self.tab.sidebar {
                sidebar.outline.rename = None;
                if return_focus {
                    window.focus(&sidebar.focuses.outline, cx);
                }
            }
            if adding && commit {
                self.scroll_selected_bookmark_into_view();
            }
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
            if let Some(rename) = &outline.rename {
                outline.expanded.extend(ancestors(&rename.path));
            }
        }
        cx.notify();
    }

    fn go_to_bookmark(&mut self, row: &Row, cx: &mut Context<Self>) {
        if let Some(page) = row.page {
            let Some(anchor) =
                self.pdf_anchor(page as usize + 1, row.destination, row.page_y_ratio)
            else {
                return;
            };
            if let Some(sidebar) = &mut self.tab.sidebar {
                sidebar.selected = anchor.page;
            }
            self.explicit_anchor(anchor, None, cx);
            if let Some(outline) = self.outline() {
                outline.active = Some(row.path.clone());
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
        if event.keystroke.key.as_str() == "escape"
            && !event.keystroke.modifiers.modified()
            && self
                .tab
                .sidebar
                .as_ref()
                .is_some_and(|s| s.outline.drag.is_some())
        {
            self.cancel_bookmark_drag(cx);
            cx.stop_propagation();
            return;
        }
        if !self
            .tab
            .sidebar
            .as_ref()
            .is_some_and(|s| s.focuses.outline.is_focused(window))
        {
            return;
        }
        // Keyboard navigation ends the pointer's double-click gesture. Resolve
        // the range against the current page's branches before choosing a row.
        if let Some(outline) = self.outline() {
            outline.held = None;
        }
        let Some((shown, _, is_djvu)) = self.sync_outline() else {
            return;
        };
        let editing = !is_djvu && self.editable();
        if editing && super::context_menu::is_context_menu_key(event) {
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
                outline.selection = Selection::single(shown.get(index).map(|row| row.path.clone()));
                if index < shown.len() {
                    outline
                        .scroll
                        .scroll_to_item(index, ScrollStrategy::Nearest);
                }
            }
            viewer.rested = false;
        };
        match key {
            "up" | "down" | "left" | "right" if editing && m.alt && !m.control && !m.platform => {
                self.move_bookmark(key, cx)
            }
            "up" | "down" if editing && m.shift && !m.alt && !m.control && !m.platform => {
                let next = current.map_or(0, |i| {
                    if key == "up" {
                        i.saturating_sub(1)
                    } else {
                        (i + 1).min(shown.len().saturating_sub(1))
                    }
                });
                if let (Some(row), Some(outline)) = (shown.get(next), self.outline()) {
                    outline.selection.extend(row.path.clone(), &shown);
                    outline.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
                }
                self.rested = false;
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
                // As in Stable: Right opens a closed branch, then steps into it; Left closes an
                // open branch, else steps out to the parent.
                if let Some(index) = current
                    && let Some(row) = shown.get(index)
                {
                    let open = row.children
                        && !self
                            .outline()
                            .is_some_and(|outline| outline.collapsed.contains(&row.path));
                    if key == "right" && row.children {
                        if open {
                            select(self, index + 1);
                        } else {
                            self.set_expanded(&row.path, true, cx);
                        }
                    } else if key == "left" {
                        if open {
                            self.set_expanded(&row.path, false, cx);
                        } else if let Some(parent) = shown[..index]
                            .iter()
                            .rposition(|above| above.depth < row.depth)
                        {
                            select(self, parent);
                        }
                    }
                }
            }
            "enter" | "space" if !m.modified() => {
                if let Some(row) = current.and_then(|i| shown.get(i)).cloned() {
                    self.go_to_bookmark(&row, cx);
                }
            }
            "f2" if editing && !m.modified() => self.start_rename(window, cx),
            "delete" if editing && !m.modified() => self.remove_bookmark(cx),
            "insert" if editing && !m.modified() => self.add_bookmark(window, cx),
            // While reading these stop here, so they cannot delete a selected annotation.
            "f2" | "delete" | "insert" if !m.modified() => {}
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The Bookmarks tab's body.
    pub(super) fn bookmarks_element(
        &mut self,
        column: crate::ui::panel::Column,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.prepare_chapter(cx);
        let row_height = BOOKMARK_ROW_HEIGHT * cx.global::<Settings>().active.scale();
        if let Some(outline) = self.outline() {
            outline.row_height = row_height;
        }
        if let Some(y) = self
            .outline()
            .and_then(|o| o.drag.as_ref().filter(|d| d.active)?.pointer_y)
        {
            self.refresh_bookmark_drag_target(y);
            self.sync_bookmark_auto_expand(cx);
        }
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let strings = active.strings.clone();
        let tokens = crate::ui::contrast::palette(active.dark);
        let synced = self.sync_outline();
        // A manual scroll owns the list until the reader changes page again.
        let page = self.page;
        if let Some((shown, paths, _)) = &synced
            && !paths.is_empty()
            && let Some(outline) = self.outline()
            && outline.followed_page.replace(page) != Some(page)
            && outline.rename.is_none()
            && outline.drag.is_none()
            && outline.held.is_none()
            && let Some(path) = outline.current_row(paths)
        {
            // Visible paths are in tree order. A closed branch stands for its children.
            for depth in (1..=path.len()).rev() {
                if let Ok(index) =
                    shown.binary_search_by(|row| row.path.as_slice().cmp(&path[..depth]))
                {
                    outline
                        .scroll
                        .scroll_to_item(index, ScrollStrategy::Nearest);
                    break;
                }
            }
        }
        let Some(sidebar) = self.tab.sidebar.as_ref() else {
            return div().into_any_element();
        };
        let focus = sidebar.focuses.outline.clone();
        let scroll = sidebar.outline.scroll.clone();
        let cursor = sidebar.outline.selection.cursor.clone();
        let chosen = sidebar.outline.selection.chosen.clone();
        let rename = sidebar.outline.rename.clone();
        let collapsed = sidebar.outline.collapsed.clone();
        let display = sidebar.outline.display;
        let drag_source = sidebar
            .outline
            .drag
            .as_ref()
            .filter(|d| d.active)
            .map(|d| d.moving.clone());
        let drop_target = sidebar
            .outline
            .drag
            .as_ref()
            .filter(|d| d.active)
            .and_then(|d| d.target.clone());

        let (doc_id, generation) = (
            self.document.as_ref().map_or(0, |d| d.id),
            self.shown_generation(),
        );
        let Some((shown, active_paths, is_djvu)) = synced else {
            let unavailable = self.document.as_ref().is_some_and(|doc| match &doc.source {
                Source::Pdf(_) => doc.edits.as_ref().is_some_and(|edits| edits.ready()),
                Source::Djvu(view) => view.outline.is_none(),
            }) || self
                .shared()
                .is_some_and(|shared| shared.read(cx).annotations_unreadable());
            if unavailable {
                self.bookmarks_load
                    .set_ready((doc_id, generation, false), ());
            } else {
                self.bookmarks_load.begin((doc_id, generation, true), cx);
            }
            let show_loading = self.bookmarks_load.waiting_shown();
            let message = if unavailable {
                Some("bookmarks.unavailable")
            } else if show_loading {
                Some("bookmarks.loading")
            } else {
                None
            };
            return div()
                .id("bookmarks-empty")
                .debug_selector(|| "bookmarks-empty".into())
                .message(
                    Voice::Status,
                    message
                        .map(|key| strings.text(key).to_owned())
                        .unwrap_or_default(),
                )
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .text_sm()
                .text_color(theme.muted)
                .children(message.map(|key| strings.text(key).to_owned()))
                .into_any_element();
        };
        self.bookmarks_load
            .set_ready((doc_id, generation, false), ());

        let choosing = rename.as_ref().filter(|r| r.path.is_empty());
        let choosing_parent = choosing.is_some_and(|r| matches!(r.kind, RenameKind::New { .. }));
        let choosing_target = choosing.is_some();
        let editable = !is_djvu && self.editable() && !choosing_target;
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
                .when(enabled, |b| b.control_states(theme.bar, false))
                .child(strings.text(key).to_owned())
        };
        let removed = roots(&chosen).len();
        let display_group = div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                icon_button(
                    "bookmark-top-level",
                    "bookmarks.topLevelOnly",
                    "ph:rows",
                    true,
                )
                .pressed(display == DisplayMode::TopLevelOnly)
                .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                    viewer.set_display_mode(DisplayMode::TopLevelOnly, cx);
                })),
            )
            .child(
                icon_button(
                    "bookmark-expand-all",
                    "bookmarks.expandAll",
                    "ph:tree-view",
                    true,
                )
                .pressed(display == DisplayMode::ExpandAll)
                .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                    viewer.set_display_mode(DisplayMode::ExpandAll, cx);
                })),
            )
            .child(
                icon_button(
                    "bookmark-expand-current",
                    "bookmarks.expandCurrentPath",
                    "ph:crosshair-simple",
                    true,
                )
                .pressed(display == DisplayMode::ExpandCurrentPath)
                .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                    viewer.set_display_mode(DisplayMode::ExpandCurrentPath, cx);
                })),
            );
        let mut controls = column
            .toolbar(&theme)
            .id("bookmark-controls")
            .debug_selector(|| "bookmark-controls".into())
            .role(Role::Toolbar)
            .aria_label(strings.text("bookmarks.controls").to_owned())
            .pt(px(crate::ui::tokens::SPACE_3XL * scale))
            .child(display_group);
        if !is_djvu {
            let mut actions = div().flex().items_center().gap_1();
            if chosen.len() > 1 {
                actions = actions.child(
                    crate::ui::IconButton::new(
                        "bookmark-remove",
                        "ph:trash",
                        strings.count("bookmarks.deleteSelectedBookmarks", removed),
                    )
                    .size(px(32. * scale))
                    .icon_size(px(16. * scale))
                    .radius(px(crate::ui::tokens::CONTROL_RADIUS))
                    .disabled(!editable)
                    .icon_color(theme.error)
                    .on_click(cx.listener(
                        |viewer, _: &ClickEvent, window, cx| {
                            viewer.commit_inline_editors(window, cx);
                            viewer.remove_bookmark(cx);
                        },
                    )),
                );
            }
            controls = controls.child(actions.child(
                icon_button("bookmark-add", "bookmarks.addBookmark", "ph:plus", editable).on_click(
                    cx.listener(|viewer, _: &ClickEvent, window, cx| {
                        viewer.add_bookmark_from_toolbar(window, cx);
                    }),
                ),
            ));
        }

        let count = shown.len();
        let container = div()
            .id("bookmarks")
            // Off macOS this context frees Alt+Left/Right from Back and Forward.
            .when(editable, |tree| tree.key_context("BookmarkTree"))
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
            .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, window, cx| {
                viewer.bookmark_drag_move(event, window, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|viewer, event: &MouseUpEvent, _, cx| {
                    if let Some(outline) = viewer.outline() {
                        outline.press_override = None;
                    }
                    viewer.refresh_bookmark_drag_target(event.position.y.into());
                    viewer.bookmark_drag_finish(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|viewer, _: &MouseUpEvent, _, cx| {
                    if let Some(outline) = viewer.outline() {
                        outline.press_override = None;
                    }
                    viewer.cancel_bookmark_drag(cx);
                }),
            )
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_hidden();

        let container = container.when_some(choosing, |tree, draft| {
            let prompt = if choosing_parent {
                "bookmarks.chooseParent"
            } else {
                "bookmarks.chooseTarget"
            };
            tree.child(
                div()
                    .id("bookmark-choose-parent")
                    .debug_selector(|| "bookmark-choose-parent".into())
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .text_sm()
                    .child(strings.text(prompt).to_owned())
                    .child(draft.field.clone())
                    .when(choosing_parent, |panel| {
                        panel.child(
                            text_button("bookmark-use-root", "bookmarks.addTopLevel", true)
                                .tab_index(0)
                                .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                    viewer.choose_bookmark_target(None, window, cx)
                                })),
                        )
                    }),
            )
        });
        // The pressed control goes first and can open a different field.
        let leave = |viewer: gpui::Entity<Self>, field: gpui::Entity<Field>| {
            move |_: &MouseDownEvent, window: &mut Window, cx: &mut gpui::App| {
                let (viewer, field) = (viewer.clone(), field.clone());
                window.defer(cx, move |window, cx| {
                    viewer.update(cx, |v, cx| {
                        if v.outline()
                            .and_then(|o| o.rename.as_ref())
                            .is_some_and(|r| r.field == field)
                        {
                            v.commit_rename_on_leave(window, cx);
                        }
                    });
                });
            }
        };
        let first = rename.as_ref().filter(|draft| {
            matches!(draft.kind, RenameKind::New { .. })
                && !draft.path.is_empty()
                && sidebar
                    .outline
                    .cache
                    .as_ref()
                    .is_some_and(|cache| cache.tree.is_empty())
        });
        let body = if count == 0 || first.is_some() {
            let mut empty = column
                .element()
                .id("bookmarks-empty")
                .debug_selector(|| "bookmarks-empty".into())
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .gap_2()
                .py(px(14.0 * scale))
                .text_sm()
                .text_color(theme.text)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(
                            gpui::svg()
                                .path("ph:book-open")
                                .size(px(16.0 * scale))
                                .text_color(theme.primary),
                        )
                        .child(strings.text("bookmarks.noBookmarks").to_owned()),
                );
            if editable {
                let slot = div()
                    .debug_selector(|| "bookmark-first-slot".into())
                    .flex()
                    .flex_col()
                    .flex_none()
                    .h(px(crate::ui::tokens::CONTROL_HEIGHT_SM * scale));
                empty = empty.child(if let Some(draft) = first {
                    slot.justify_center()
                        .px_2()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.primary)
                        .on_mouse_down_out(leave(cx.entity(), draft.field.clone()))
                        .child(draft.field.clone())
                } else {
                    slot.child(
                        text_button("bookmark-add-first", "bookmarks.addFirst", true)
                            .h_full()
                            .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                viewer.add_bookmark_from_toolbar(window, cx)
                            })),
                    )
                });
            }
            container.child(empty)
        } else {
            let entity = cx.entity();
            let row_height = px(row_height);
            let color = |value: u32| -> gpui::Hsla { gpui::rgba(value).into() };
            let input_bg = color(tokens.bg);
            let grip_color = color(drag_grip_color(active.dark));
            let can_edit = editable;
            let root_end_active = matches!(drop_target, Some(DropDestination::RootEnd));
            // Only the current entry is marked, not the chain above it.
            let current = sidebar.outline.current_row(&active_paths);
            let source_key = sidebar
                .outline
                .cache
                .as_ref()
                .expect("synced outline")
                .source_key;
            let pending_new = rename
                .as_ref()
                .filter(|r| !r.path.is_empty())
                .and_then(|r| match r.kind {
                    RenameKind::New { id, .. } => Some(id),
                    RenameKind::Existing(_) => None,
                });
            let tab_stop_path = cursor
                .clone()
                .filter(|path| shown.iter().any(|row| &row.path == path))
                .or_else(|| {
                    current
                        .clone()
                        .filter(|path| shown.iter().any(|row| &row.path == path))
                })
                .or_else(|| shown.first().map(|row| row.path.clone()));
            let edited_row = rename
                .as_ref()
                .and_then(|r| shown.binary_search_by(|row| row.path.cmp(&r.path)).ok());
            let list = uniform_list("bookmarks-rows", count, {
                let shown = shown.clone();
                let focus = focus.clone();
                let cursor = cursor.clone();
                let chosen = chosen.clone();
                let rename = rename.clone();
                let collapsed = collapsed.clone();
                let strings = strings.clone();
                let drag_source = drag_source.clone();
                let drop_target = drop_target.clone();
                move |range, window, _| {
                    let first = range.start;
                    let offscreen = edited_row.is_some_and(|i| !range.contains(&i));
                    range
                        .filter_map(|index| {
                            let row = shown.get(index)?;
                            let on = chosen.contains(&row.path);
                            let multi_selected = chosen.len() > 1 && on;
                            let at_cursor = cursor.as_ref() == Some(&row.path);
                            let is_current = current.as_ref() == Some(&row.path);
                            let is_collapsed = collapsed.contains(&row.path);
                            let is_dragging = drag_source
                                .as_ref()
                                .is_some_and(|moving| moving.contains(&row.path));
                            let row_drop = match &drop_target {
                                Some(DropDestination::Target { path, position })
                                    if path == &row.path =>
                                {
                                    Some(*position)
                                }
                                _ => None,
                            };
                            let renaming = rename
                                .as_ref()
                                .filter(|r| r.path == row.path)
                                .map(|r| r.field.clone());
                            let is_renaming = renaming.is_some();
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
                            let row_target = RowTarget {
                                path: row.path.clone(),
                                source_key,
                                identity: None,
                                preview: pending_new,
                            };
                            if choosing_target {
                                let button = div()
                                    .id(("bookmark-parent", index))
                                    .debug_selector(move || format!("bookmark-row-{index}"))
                                    .role(Role::Button)
                                    .aria_label(label.clone())
                                    .flex()
                                    .items_center()
                                    .h(row_height)
                                    .pl(px((15. + 16. * row.depth as f32) * scale))
                                    .child(label);
                                if choosing_parent && !edit::can_add_child(&row.path) {
                                    return Some(button.opacity(0.45).into_any_element());
                                }
                                let pressed = row_target.clone();
                                let down = entity.clone();
                                let select = entity.clone();
                                return Some(
                                    button
                                        .tab_index(0)
                                        .control_states(theme.bar, false)
                                        .focus_visible(move |style| style.bg(theme.bar.on))
                                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                            window.prevent_default();
                                            down.update(cx, |viewer, cx| {
                                                let _ = viewer
                                                    .begin_bookmark_press(&pressed, window, cx);
                                            });
                                        })
                                        .on_click(move |event: &ClickEvent, window, cx| {
                                            select.update(cx, |viewer, cx| {
                                                if let Some(path) = viewer.resolve_click_target(
                                                    &row_target,
                                                    event,
                                                    window,
                                                    cx,
                                                ) {
                                                    viewer.choose_bookmark_target(
                                                        Some(path),
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            });
                                        })
                                        .into_any_element(),
                                );
                            }
                            let click_target = row_target.clone();
                            let press = |grip| {
                                Self::bookmark_press(
                                    entity.clone(),
                                    row_target.clone(),
                                    focus.clone(),
                                    grip,
                                )
                            };
                            let right_target = row_target.clone();
                            let menu_down_target = row_target.clone();
                            let menu_target = row_target.clone();
                            let toggle_down_target = row_target.clone();
                            let toggle_target = row_target.clone();
                            let entity_click = entity.clone();
                            let entity_right = entity.clone();
                            let entity_menu_down = entity.clone();
                            let entity_menu = entity.clone();
                            let entity_toggle_down = entity.clone();
                            let entity_toggle = entity.clone();
                            let focus_right = focus.clone();
                            let focus_menu = focus.clone();
                            let row_group = SharedString::from(format!("bookmark-row-{index}"));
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
                                    .debug_selector(move || format!("bookmark-toggle-{index}"))
                                    .role(Role::Button)
                                    .aria_label(chevron_label.to_owned())
                                    .size(px(25.6 * scale))
                                    .rounded(px(4. * scale))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_default()
                                    .control_states(theme.row, false)
                                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                        cx.stop_propagation();
                                        let target = toggle_down_target.clone();
                                        entity_toggle_down.update(cx, |viewer, cx| {
                                            let _ =
                                                viewer.begin_bookmark_press(&target, window, cx);
                                            if viewer.has_pending_new_bookmark() {
                                                window.prevent_default();
                                            }
                                        });
                                    })
                                    .on_click(move |event: &ClickEvent, window, cx| {
                                        cx.stop_propagation();
                                        let target = toggle_target.clone();
                                        entity_toggle.update(cx, |viewer, cx| {
                                            if let Some(path) = viewer
                                                .resolve_click_target(&target, event, window, cx)
                                            {
                                                viewer.toggle_collapsed(&path, cx);
                                            }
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
                            let mut entry = div()
                                .id(("bookmark", index))
                                .debug_selector(move || format!("bookmark-row-{index}"))
                                .group(row_group.clone())
                                .role(Role::TreeItem)
                                .aria_label(SharedString::from(label))
                                .aria_selected(on)
                                .when(row.children, |d| d.aria_expanded(!is_collapsed))
                                .when(at_cursor, |d| d.aria_active_descendant())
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
                                .when(drag_source.is_some(), |d| d.cursor_grabbing())
                                .when(drag_source.is_none(), crate::ui::navigation_cursor)
                                .control_states(theme.bar, is_current || multi_selected)
                                .when(multi_selected, |d| d.border_color(theme.strong_border))
                                .when(is_dragging, |d| d.opacity(0.55))
                                .when(is_current, |d| d.font_weight(gpui::FontWeight::BOLD))
                                .when(row_drop == Some(DropPosition::Child), |d| {
                                    d.bg(theme.bar.on).border_color(theme.primary)
                                })
                                // Shows the row the arrow keys are on, unless multi-selection does.
                                .when(
                                    at_cursor
                                        && !multi_selected
                                        && focus.is_focused(window)
                                        && window.last_input_was_keyboard(),
                                    |d| d.border_color(theme.primary),
                                )
                                .when(row_drop == Some(DropPosition::Before), |d| {
                                    d.child(
                                        div()
                                            .id(("bookmark-drop-before", index))
                                            .absolute()
                                            .left(px(4. * scale))
                                            .right(px(4. * scale))
                                            .top_0()
                                            .h(px(2. * scale))
                                            .rounded_full()
                                            .bg(theme.primary),
                                    )
                                })
                                .when(row_drop == Some(DropPosition::After), |d| {
                                    d.child(
                                        div()
                                            .id(("bookmark-drop-after", index))
                                            .absolute()
                                            .left(px(4. * scale))
                                            .right(px(4. * scale))
                                            .bottom_0()
                                            .h(px(2. * scale))
                                            .rounded_full()
                                            .bg(theme.primary),
                                    )
                                })
                                .on_mouse_down(MouseButton::Left, press(false))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    move |event: &MouseDownEvent, window, cx| {
                                        let target = right_target.clone();
                                        let position = event.position;
                                        entity_right.update(cx, |viewer, cx| {
                                            if !viewer.editable() {
                                                return;
                                            }
                                            window.prevent_default();
                                            cx.stop_propagation();
                                            let Some(path) =
                                                viewer.resolve_row_target(&target, window, cx)
                                            else {
                                                return;
                                            };
                                            window.focus(&focus_right, cx);
                                            viewer.cancel_bookmark_drag(cx);
                                            viewer
                                                .bookmark_context_menu(path, position, window, cx);
                                        });
                                    },
                                )
                                .on_click(move |event: &ClickEvent, window, cx| {
                                    let target = click_target.clone();
                                    let modifiers = event.modifiers();
                                    let twice = event.click_count() == 2 && !modifiers.modified();
                                    entity_click.update(cx, |viewer, cx| {
                                        if let Some(outline) = viewer.outline()
                                            && outline.suppress_next_click
                                        {
                                            outline.suppress_next_click = false;
                                            outline.press_override = None;
                                            return;
                                        }
                                        let Some(clicked) = viewer
                                            .resolve_row_for_click(&target, event, window, cx)
                                        else {
                                            return;
                                        };
                                        if twice {
                                            viewer.rename_clicked_bookmark(&clicked, window, cx);
                                        } else {
                                            viewer.bookmark_row_click(&clicked, modifiers, cx);
                                        }
                                    });
                                });
                            if can_edit {
                                entry = entry.child(
                                    div()
                                        .id(("bookmark-drag-grip", index))
                                        .debug_selector(move || format!("bookmark-grip-{index}"))
                                        .when(!is_renaming, |d| {
                                            d.on_mouse_down(MouseButton::Left, press(true))
                                        })
                                        .w(px(14. * scale))
                                        .h(px(25.6 * scale))
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .when(drag_source.is_none(), |d| d.cursor_grab())
                                        .when(drag_source.is_some(), |d| d.cursor_grabbing())
                                        .child(
                                            gpui::svg()
                                                .path("ph:dots-six-vertical")
                                                .size(px(12. * scale))
                                                .text_color(grip_color),
                                        ),
                                );
                            }
                            entry = entry.child(chevron);
                            entry = match renaming {
                                Some(field) => entry.child(
                                    div()
                                        .id(("bookmark-rename-wrap", index))
                                        .flex_1()
                                        .min_w_0()
                                        .px(px(4. * scale))
                                        .py(px(2. * scale))
                                        .rounded(px(3. * scale))
                                        .border_1()
                                        .border_color(theme.primary)
                                        .bg(input_bg)
                                        .on_mouse_down_out(leave(entity.clone(), field.clone()))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(|_, _, cx| cx.stop_propagation())
                                        .child(field),
                                ),
                                None => entry.child(
                                    div()
                                        .debug_selector(move || format!("bookmark-title-{index}"))
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .when(row.bold && !is_current, |d| {
                                            d.font_weight(gpui::FontWeight::SEMIBOLD)
                                        })
                                        .when(row.italic, |d| d.italic())
                                        .when_some(row.color, |d, color| d.text_color(color))
                                        .child(row.title.clone()),
                                ),
                            };
                            if can_edit {
                                let actions_label = strings.text("bookmarks.actions").to_owned();
                                let always_visible = on
                                    || is_current
                                    || is_renaming
                                    || (at_cursor && focus.is_focused(window));
                                if !is_renaming && pending_new.is_none() {
                                    let remove = entity.clone();
                                    entry = entry.child(
                                        div()
                                            .id(("bookmark-delete", index))
                                            .debug_selector(move || {
                                                format!("bookmark-delete-{index}")
                                            })
                                            .role(Role::Button)
                                            .aria_label(
                                                strings.text("bookmarks.removeBookmark").to_owned(),
                                            )
                                            .flex_none()
                                            .size(px(25.6 * scale))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(4. * scale))
                                            .when(!always_visible, |d| {
                                                d.opacity(0.).group_hover(row_group.clone(), |s| {
                                                    s.opacity(1.)
                                                })
                                            })
                                            .control_states(theme.row, false)
                                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                                window.prevent_default();
                                                cx.stop_propagation();
                                            })
                                            .on_click(move |_, _, cx| {
                                                cx.stop_propagation();
                                                remove.update(cx, |viewer, cx| {
                                                    if viewer.editable()
                                                        && let Some(path) = viewer
                                                            .bookmark_target_path(&row_target, cx)
                                                    {
                                                        viewer.remove_bookmarks(&[path], cx);
                                                    }
                                                });
                                            })
                                            .child(
                                                gpui::svg()
                                                    .path("ph:trash")
                                                    .size(px(16. * scale))
                                                    .text_color(theme.muted),
                                            ),
                                    );
                                }
                                let is_tab_stop = tab_stop_path.as_ref() == Some(&row.path);
                                let actions_btn = div()
                                    .id(("bookmark-actions", index))
                                    .debug_selector(move || format!("bookmark-actions-{index}"))
                                    .role(Role::Button)
                                    .aria_label(actions_label.clone())
                                    .focusable()
                                    .tab_stop(is_tab_stop)
                                    .flex_none()
                                    .size(px(25.6 * scale))
                                    .rounded(px(4. * scale))
                                    .border_1()
                                    .border_color(gpui::transparent_black())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_default()
                                    .when(!always_visible, |d| {
                                        d.opacity(0.0)
                                            .group_hover(row_group.clone(), |s| s.opacity(1.0))
                                    })
                                    .focus_visible(move |s| {
                                        s.opacity(1.0).bg(theme.row.on).border_color(theme.primary)
                                    })
                                    .control_states(theme.row, false)
                                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                        cx.stop_propagation();
                                        let target = menu_down_target.clone();
                                        entity_menu_down.update(cx, |viewer, cx| {
                                            let _ =
                                                viewer.begin_bookmark_press(&target, window, cx);
                                            if viewer.has_pending_new_bookmark() {
                                                window.prevent_default();
                                            }
                                        });
                                    })
                                    .on_click(move |event: &ClickEvent, window, cx| {
                                        cx.stop_propagation();
                                        let target = menu_target.clone();
                                        let click_position = event.position();
                                        entity_menu.update(cx, |viewer, cx| {
                                            if !viewer.editable() {
                                                return;
                                            }
                                            let Some(path) = viewer
                                                .resolve_click_target(&target, event, window, cx)
                                            else {
                                                return;
                                            };
                                            let position = if click_position == Point::default() {
                                                viewer.bookmark_keyboard_anchor(window)
                                            } else {
                                                click_position
                                            };
                                            window.focus(&focus_menu, cx);
                                            viewer.cancel_bookmark_drag(cx);
                                            viewer
                                                .bookmark_context_menu(path, position, window, cx);
                                        });
                                    })
                                    .child(
                                        gpui::svg()
                                            .path("ph:dots-three")
                                            .size(px(16. * scale))
                                            .text_color(theme.muted),
                                    )
                                    .app_tooltip_with(
                                        actions_label,
                                        "",
                                        "",
                                        BOOKMARK_ACTION_TOOLTIP_DELAY,
                                    );
                                entry = entry.child(actions_btn);
                            }
                            let indent = (16. * row.depth as f32).min(80.);
                            Some(
                                div()
                                    .w_full()
                                    .h(row_height)
                                    .flex()
                                    .pl(px((15. + indent) * scale))
                                    .pr(px(15. * scale))
                                    .child(entry)
                                    .when_some(
                                        rename.as_ref().filter(|_| offscreen && index == first),
                                        |row, r| {
                                            // A virtualized editor has no hitbox: every press is outside.
                                            row.child(
                                                div().absolute().size(px(0.)).on_mouse_down_out(
                                                    leave(entity.clone(), r.field.clone()),
                                                ),
                                            )
                                        },
                                    )
                                    .into_any_element(),
                            )
                        })
                        .collect()
                }
            })
            .track_scroll(&scroll)
            .flex_1()
            .min_h_0();
            container.child(list).when(can_edit, |d| {
                d.child(
                    div()
                        .id("bookmark-drop-end")
                        .relative()
                        .flex_none()
                        .w_full()
                        .h(px(20. * scale))
                        .when(root_end_active, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .left(px(15. * scale))
                                    .right(px(15. * scale))
                                    .top(px(4. * scale))
                                    .h(px(2. * scale))
                                    .rounded_full()
                                    .bg(theme.primary),
                            )
                        }),
                )
            })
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
        // Renaming changes the title only: the link target keeps its source spelling.
        let mut named = vec![json!({
            "title": "Old", "namedDest": "Dual", "originalNamedDest": {"name": "Dual"}
        })];
        edit::rename(&mut named, &[0], "New");
        assert_eq!(named[0]["originalNamedDest"], json!({"name": "Dual"}));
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
        collapsed = remap_paths(&collapsed, &out.ops[0]);
        assert_eq!(collapsed, BTreeSet::from([vec![2], vec![3]]));

        // Move B ([2]) up to [1] -> swaps [2] with [1].
        let out = edit::shift(&mut items, &[2], false).unwrap();
        collapsed = remap_paths(&collapsed, &out.ops[0]);
        assert_eq!(collapsed, BTreeSet::from([vec![1], vec![3]]));

        // Indent B ([1]) under A ([0]) -> B becomes [0, 1], C shifts from [3] to [2].
        let out = edit::indent(&mut items, &[1]).unwrap();
        collapsed = remap_paths(&collapsed, &out.ops[0]);
        assert_eq!(collapsed, BTreeSet::from([vec![0, 1], vec![2]]));

        // Outdent B ([0, 1]) -> B becomes [1], C shifts from [2] to [3].
        let out = edit::outdent(&mut items, &[0, 1]).unwrap();
        collapsed = remap_paths(&collapsed, &out.ops[0]);
        assert_eq!(collapsed, BTreeSet::from([vec![1], vec![3]]));

        // Remove Inserted ([2]) -> B stays [1], C shifts back to [2].
        let out = edit::remove(&mut items, &[2]).unwrap();
        collapsed = remap_paths(&collapsed, &out.ops[0]);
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
    fn following_many_bookmarks_walks_each_tree_a_fixed_number_of_times() {
        let entry = |page: usize| json!({"title": "Same", "pageIndex": page, "items": []});
        let old: Vec<Value> = (0..40).map(entry).collect();
        let new: Vec<Value> = (0..40).rev().map(entry).collect();
        let mut selection = Selection {
            chosen: (0..30).map(|index| vec![index]).collect(),
            ..Selection::single(Some(vec![0]))
        };
        TREE_WALKS.set(0);
        follow_selection(&mut selection, &old, &new);
        assert_eq!(TREE_WALKS.get(), 4, "two for the shapes, two for the rows");
        assert_eq!(selection.cursor, Some(vec![39]));
        let moved: BTreeSet<Path> = (10..40).map(|index| vec![index]).collect();
        assert_eq!(selection.chosen, moved);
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
        let items: Vec<Value> = (0..10_000)
            .map(|i| json!({"title": format!("Entry {i}"), "pageIndex": i % 500, "items": []}))
            .collect();
        let shown = rows(&items, &BTreeSet::new());
        assert_eq!(shown.len(), 10_000);
        let index = PageIndex::build(&items);
        assert_eq!(index.winner_by_page.len(), 500);
        assert_eq!(index.resolve_active(250, None), Some(vec![9749]));
    }

    #[test]
    fn move_to_handles_before_after_child_root_end_descendant_guard_and_depth_limit() {
        let mut items = vec![
            json!({"title": "A", "pageIndex": 0, "items": [
                {"title": "A.1", "pageIndex": 0, "items": []}
            ]}),
            json!({"title": "B", "pageIndex": 1, "items": []}),
            json!({"title": "C", "pageIndex": 2, "items": []}),
        ];

        // Cannot drop a branch onto itself or into its own child.
        assert!(
            edit::move_to(
                &mut items,
                &[0],
                &DropDestination::Target {
                    path: vec![0],
                    position: DropPosition::Before,
                }
            )
            .is_none()
        );
        assert!(
            edit::move_to(
                &mut items,
                &[0],
                &DropDestination::Target {
                    path: vec![0, 0],
                    position: DropPosition::Child,
                }
            )
            .is_none()
        );

        // No-op: moving A before B keeps the same order and creates no edit.
        assert!(
            edit::move_to(
                &mut items,
                &[0],
                &DropDestination::Target {
                    path: vec![1],
                    position: DropPosition::Before,
                }
            )
            .is_none()
        );

        // Move C before A -> [C, A (with A.1), B].
        let moved = edit::move_to(
            &mut items,
            &[2],
            &DropDestination::Target {
                path: vec![0],
                position: DropPosition::Before,
            },
        )
        .unwrap();
        assert_eq!(moved.selected, Some(vec![0]));
        assert_eq!(
            titles(&items),
            [
                (0, "C".into()),
                (0, "A".into()),
                (1, "A.1".into()),
                (0, "B".into()),
            ]
        );
        // Expanded path [0] (A) remaps to [1].
        assert_eq!(
            remap_paths(&BTreeSet::from([vec![0]]), &moved.ops[0]),
            BTreeSet::from([vec![1]])
        );

        // Drop B inside C (`Child`) -> [C (with B), A (with A.1)].
        let nested = edit::move_to(
            &mut items,
            &[2],
            &DropDestination::Target {
                path: vec![0],
                position: DropPosition::Child,
            },
        )
        .unwrap();
        assert_eq!(nested.selected, Some(vec![0, 0]));
        assert_eq!(
            titles(&items),
            [
                (0, "C".into()),
                (1, "B".into()),
                (0, "A".into()),
                (1, "A.1".into()),
            ]
        );

        // Drop A.1 after C (`After`) -> [C (with B), A.1, A].
        let after = edit::move_to(
            &mut items,
            &[1, 0],
            &DropDestination::Target {
                path: vec![0],
                position: DropPosition::After,
            },
        )
        .unwrap();
        assert_eq!(after.selected, Some(vec![1]));
        assert_eq!(
            titles(&items),
            [
                (0, "C".into()),
                (1, "B".into()),
                (0, "A.1".into()),
                (0, "A".into()),
            ]
        );

        // Drop B to RootEnd -> [C, A.1, A, B].
        let root_end = edit::move_to(&mut items, &[0, 0], &DropDestination::RootEnd).unwrap();
        assert_eq!(root_end.selected, Some(vec![3]));
        assert_eq!(
            titles(&items),
            [
                (0, "C".into()),
                (0, "A.1".into()),
                (0, "A".into()),
                (0, "B".into()),
            ]
        );
        // Dropping the last root item to RootEnd is a no-op.
        assert!(edit::move_to(&mut items, &[3], &DropDestination::RootEnd).is_none());

        // Enforce MAX_BOOKMARK_DEPTH (64 levels: 0..=63 allowed, 64 refused).
        let mut deep = new_entry("Leaf", 0);
        for level in (0..MAX_BOOKMARK_DEPTH - 1).rev() {
            deep = json!({"title": format!("L{level}"), "pageIndex": 0, "items": [deep]});
        }
        let mut depth_tree = vec![deep, new_entry("Extra", 0)];
        let deepest_path = vec![0; MAX_BOOKMARK_DEPTH];
        assert!(
            edit::move_to(
                &mut depth_tree,
                &[1],
                &DropDestination::Target {
                    path: deepest_path,
                    position: DropPosition::Child,
                }
            )
            .is_none()
        );
    }

    #[test]
    fn drop_target_resolution_matches_stable_28_percent_zones_and_edge_scroll() {
        let items = vec![
            json!({"title": "A", "pageIndex": 0, "items": [
                {"title": "A.1", "pageIndex": 0, "items": []}
            ]}),
            json!({"title": "B", "pageIndex": 1, "items": []}),
        ];
        let shown = rows(&items, &BTreeSet::new());
        let row_h = 42.0;

        // Dragging B ([1]) over A ([0]): < 28% = Before, 28..=72% = Child, > 72% = After.
        assert_eq!(
            resolve_drop_destination(&[1], &shown, 4.0, row_h),
            Some(DropDestination::Target {
                path: vec![0],
                position: DropPosition::Before,
            })
        );
        assert_eq!(
            resolve_drop_destination(&[1], &shown, 21.0, row_h),
            Some(DropDestination::Target {
                path: vec![0],
                position: DropPosition::Child,
            })
        );
        assert_eq!(
            resolve_drop_destination(&[1], &shown, 38.0, row_h),
            Some(DropDestination::Target {
                path: vec![0],
                position: DropPosition::After,
            })
        );
        // Past the last visible row drops to RootEnd.
        assert_eq!(
            resolve_drop_destination(&[1], &shown, row_h * 3.5, row_h),
            Some(DropDestination::RootEnd)
        );
        // Dragging A ([0]) over itself or its child A.1 ([0, 0]) returns None.
        assert_eq!(resolve_drop_destination(&[0], &shown, 21.0, row_h), None);
        assert_eq!(resolve_drop_destination(&[0], &shown, 63.0, row_h), None);

        // Edge scroll deltas: top zone scrolls up (< 0), bottom zone scrolls down (> 0), middle 0.
        assert!(bookmark_drag_edge_delta(105.0, 100.0, 300.0) < 0.0);
        assert_eq!(bookmark_drag_edge_delta(250.0, 100.0, 300.0), 0.0);
        assert!(bookmark_drag_edge_delta(395.0, 100.0, 300.0) > 0.0);
    }

    #[gpui::test]
    fn only_a_press_on_the_grip_moves_a_bookmark(cx: &mut gpui::TestAppContext) {
        let initial = vec![new_entry("A", 0), new_entry("B", 1), new_entry("C", 2)];
        let (dir, view, cx) = outline_tab("bookmark-grip", initial.clone(), cx);
        let drag = |selector: &'static str, cx: &mut gpui::VisualTestContext| {
            let bounds = cx.debug_bounds(selector).expect(selector);
            let mut start = bounds.center();
            start.y += px(6.);
            assert!(start.y < bounds.bottom());
            let end = point(start.x, start.y + px(30.));
            let mods = gpui::Modifiers::none();
            cx.simulate_mouse_down(start, MouseButton::Left, mods);
            cx.simulate_mouse_move(end, Some(MouseButton::Left), mods);
            cx.simulate_mouse_up(end, MouseButton::Left, mods);
            cx.run_until_parked();
        };
        let check_unchanged = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| {
                let edits = view.read(cx).edit_snapshot().unwrap().1;
                assert_eq!(edits.metadata().bookmarks.as_ref(), Some(&initial));
                assert!(!edits.can_undo());
                assert!(view.read(cx).bookmark_toast("tab", &view, cx).is_none());
            });
        };
        drag("bookmark-title-0", cx);
        check_unchanged(cx);
        drag("bookmark-grip-0", cx);
        cx.update(|window, cx| {
            let edits = view.read(cx).edit_snapshot().unwrap().1;
            let items = edits.metadata().bookmarks.as_ref().unwrap();
            assert_eq!(items.len(), 2);
            assert_eq!(items[0]["title"], "B");
            assert_eq!(items[0]["items"], json!([initial[0]]));
            let toast = view.read(cx).bookmark_toast("tab", &view, cx).unwrap();
            assert_eq!(toast.title.as_ref(), text(cx, "bookmarks.moved"));
            (toast.actions[0].on_click)(window, cx);
        });
        cx.run_until_parked();
        check_unchanged(cx);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn bookmark_drag_one_undo_step_escape_cancel_and_full_width_inline_rename(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("bookmarks-dnd", cx);
        let entry = |title: &str, page: u64, children: Vec<Value>| json!({"title": title, "pageIndex": page, "items": children});
        cx.update(|window, cx| {
            let shared = view.read(cx).shared().expect("shared").clone();
            shared.update(cx, |shared, cx| {
                shared.edits.as_mut().expect("edits").import_metadata(
                    crate::history::metadata::Metadata {
                        bookmarks: Some(vec![
                            entry("First", 0, vec![entry("First.1", 0, vec![])]),
                            entry("Second", 1, vec![]),
                            entry("Third", 2, vec![]),
                        ]),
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

        // 1. One drag-and-drop (Third inside Second) is one Undo step and expands Second.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.drop_bookmarks(
                    &[vec![2]],
                    DropDestination::Target {
                        path: vec![1],
                        position: DropPosition::Child,
                    },
                    cx,
                );
                let (shown, _, _) = viewer.sync_outline().expect("outline");
                let names: Vec<_> = shown.iter().map(|r| (r.depth, r.title.clone())).collect();
                assert_eq!(
                    names,
                    [
                        (0, "First".into()),
                        (1, "First.1".into()),
                        (0, "Second".into()),
                        (1, "Third".into()),
                    ]
                );
                // One Undo step restores the exact original order with nothing left to undo.
                viewer.handle_undo_redo(false, window, cx);
                assert!(
                    !viewer.edit_snapshot().expect("edits").1.can_undo(),
                    "one drag must be exactly one Undo step"
                );
                let (restored, _, _) = viewer.sync_outline().expect("outline");
                let restored_names: Vec<_> = restored
                    .iter()
                    .map(|r| (r.depth, r.title.clone()))
                    .collect();
                assert_eq!(
                    restored_names,
                    [
                        (0, "First".into()),
                        (1, "First.1".into()),
                        (0, "Second".into()),
                        (0, "Third".into()),
                    ]
                );

                // 2. Active drag cancelled by Escape leaves the outline untouched.
                viewer.bookmark_drag_press(vec![2], point(px(40.), px(140.)), cx);
                if let Some(drag) = viewer.outline().and_then(|o| o.drag.as_mut()) {
                    drag.active = true;
                    drag.target = Some(DropDestination::Target {
                        path: vec![0],
                        position: DropPosition::Before,
                    });
                }
                assert!(viewer.cancel_bookmark_drag(cx));
                viewer.bookmark_drag_finish(cx);
                let (after_cancel, _, _) = viewer.sync_outline().expect("outline");
                assert_eq!(after_cancel[0].title, "First");
                assert_eq!(after_cancel[3].title, "Third");
            });
        });

        // A drag held while the window loses activation ends the same way.
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.bookmark_drag_press(vec![2], point(px(40.), px(140.)), cx);
                let drag = viewer.outline().and_then(|o| o.drag.as_mut()).unwrap();
                drag.active = true;
                drag.target = Some(DropDestination::RootEnd);
            });
        });
        cx.deactivate_window();
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                assert!(viewer.outline().unwrap().drag.is_none())
            });
        });

        // 3. Inline rename uses the full-width bare inline Field instead of fixed 172 px.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                if let Some(outline) = viewer.outline() {
                    outline.selection = Selection::single(Some(vec![1]));
                }
                viewer.start_rename(window, cx);
                let field = viewer
                    .tab
                    .sidebar
                    .as_ref()
                    .and_then(|s| s.outline.rename.as_ref())
                    .expect("rename active")
                    .field
                    .clone();
                assert!(
                    field.read(cx).is_bare(),
                    "inline rename must use bare full-width style rather than fixed 172 px"
                );
                viewer.finish_rename(false, window, cx);
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn bookmark_click_after_drag_drop_or_escape_cancel_navigates_on_first_click(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("bookmarks-post-drag-click", cx);
        let entry =
            |title: &str, page: u64| json!({"title": title, "pageIndex": page, "items": []});
        cx.update(|window, cx| {
            let shared = view.read(cx).shared().expect("shared").clone();
            shared.update(cx, |shared, cx| {
                shared.edits.as_mut().expect("edits").import_metadata(
                    crate::history::metadata::Metadata {
                        bookmarks: Some(vec![
                            entry("Chapter 1", 0),
                            entry("Chapter 2", 1),
                            entry("Chapter 3", 2),
                            entry("Chapter 4", 2),
                            entry("Chapter 5", 3),
                        ]),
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

        cx.update(|_window, cx| {
            view.update(cx, |viewer, cx| {
                assert_eq!(viewer.page, 1);
                assert_eq!(viewer.pages().len(), 4);

                // 1) Drag Chapter 3 onto Chapter 2 (cross-row drop: no click fires on Chapter 3).
                viewer.bookmark_row_press(vec![2], point(px(40.), px(140.)), true, cx);
                if let Some(drag) = viewer.outline().and_then(|o| o.drag.as_mut()) {
                    drag.active = true;
                    drag.target = Some(DropDestination::Target {
                        path: vec![1],
                        position: DropPosition::Child,
                    });
                }
                viewer.bookmark_drag_finish(cx);

                // Click Chapter 5 once -> must go to page 4 immediately.
                let ch5 = viewer
                    .sync_outline()
                    .expect("outline")
                    .0
                    .iter()
                    .find(|r| r.title == "Chapter 5")
                    .cloned()
                    .expect("Chapter 5");
                viewer.bookmark_row_press(ch5.path.clone(), point(px(40.), px(220.)), true, cx);
                viewer.bookmark_drag_finish(cx);
                viewer.bookmark_row_click(&ch5, Default::default(), cx);
                assert_eq!(
                    viewer.page, 4,
                    "first click after cross-row drag must navigate"
                );

                // Return to page 1.
                let ch1 = viewer
                    .sync_outline()
                    .expect("outline")
                    .0
                    .iter()
                    .find(|r| r.title == "Chapter 1")
                    .cloned()
                    .expect("Chapter 1");
                viewer.bookmark_row_press(ch1.path.clone(), point(px(40.), px(60.)), true, cx);
                viewer.bookmark_drag_finish(cx);
                viewer.bookmark_row_click(&ch1, Default::default(), cx);
                assert_eq!(viewer.page, 1);

                // 2) Drag Chapter 4 over Chapter 1, cancel with Escape,
                // then click Chapter 5 once -> must go to page 4 immediately.
                viewer.bookmark_row_press(vec![2], point(px(40.), px(180.)), true, cx);
                if let Some(drag) = viewer.outline().and_then(|o| o.drag.as_mut()) {
                    drag.active = true;
                    drag.target = Some(DropDestination::Target {
                        path: vec![0],
                        position: DropPosition::Before,
                    });
                }
                assert!(viewer.cancel_bookmark_drag(cx));
                viewer.bookmark_drag_finish(cx);

                viewer.bookmark_row_press(ch5.path.clone(), point(px(40.), px(220.)), true, cx);
                viewer.bookmark_row_click(&ch5, Default::default(), cx);
                assert_eq!(
                    viewer.page, 4,
                    "first click after Escape-cancelled drag must navigate"
                );

                // 3) Same-row release immediately after cancelled drag stays suppressed,
                // and the next fresh click on Chapter 1 navigates immediately.
                viewer.bookmark_row_press(vec![2], point(px(40.), px(180.)), true, cx);
                if let Some(drag) = viewer.outline().and_then(|o| o.drag.as_mut()) {
                    drag.active = true;
                }
                assert!(viewer.cancel_bookmark_drag(cx));
                viewer.bookmark_row_click(&ch1, Default::default(), cx);
                assert_eq!(
                    viewer.page, 4,
                    "same-row release after drag must stay suppressed"
                );
                viewer.bookmark_row_press(ch1.path.clone(), point(px(40.), px(60.)), true, cx);
                viewer.bookmark_drag_finish(cx);
                viewer.bookmark_row_click(&ch1, Default::default(), cx);
                assert_eq!(
                    viewer.page, 1,
                    "first fresh click after Escape-cancelled drag must navigate"
                );
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    /// A tab in the Bookmarks panel with keyboard focus in the tree.
    fn outline_tab<'a>(
        name: &str,
        items: Vec<Value>,
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        std::path::PathBuf,
        gpui::Entity<Viewer>,
        &'a mut gpui::VisualTestContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab(name, cx);
        cx.update(|window, cx| {
            crate::shell::commands::bind_keys(cx);
            let shared = view.read(cx).shared().expect("shared").clone();
            shared.update(cx, |shared, cx| {
                shared.edits.as_mut().expect("edits").import_metadata(
                    crate::history::metadata::Metadata {
                        bookmarks: Some(items),
                        ..Default::default()
                    },
                );
                cx.notify();
            });
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(crate::viewport::tab::Panel::Bookmarks, window, cx);
                let focus = viewer
                    .tab
                    .sidebar
                    .as_ref()
                    .expect("sidebar")
                    .focuses
                    .outline
                    .clone();
                window.focus(&focus, cx);
            });
        });
        cx.run_until_parked();
        (dir, view, cx)
    }

    #[gpui::test]
    fn active_chapter_survives_a_linked_same_page_reorder(cx: &mut gpui::TestAppContext) {
        let a = new_entry("A", 0);
        let b = new_entry("B", 0);
        let (dir, view, cx) = outline_tab("same-page", vec![a.clone(), b.clone()], cx);
        view.update(cx, |v, cx| {
            let rows = v.sync_outline().unwrap().0;
            v.go_to_bookmark(&rows[0], cx);
            assert_eq!(v.reading_title().as_deref(), Some("A"));
        });
        let shared = cx.read(|cx| view.read(cx).shared().unwrap().clone());
        shared.update(cx, |doc, cx| {
            doc.edits
                .as_mut()
                .unwrap()
                .import_metadata(crate::history::metadata::Metadata {
                    bookmarks: Some(vec![b, a, new_entry("C", 0)]),
                    ..Default::default()
                });
            cx.notify();
        });
        cx.run_until_parked();
        view.update(cx, |v, _| {
            let (_, paths, _) = v.sync_outline().unwrap();
            assert_eq!(v.reading_title().as_deref(), Some("A"));
            assert_eq!(paths.last(), Some(&vec![1]));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn closed_chapter_follows_the_entry_until_it_becomes_ambiguous(cx: &mut gpui::TestAppContext) {
        let a = new_entry("A", 0);
        let b = new_entry("B", 0);
        let (dir, view, cx) = outline_tab("closed-chapter", vec![a.clone(), b.clone()], cx);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let rows = v.sync_outline().unwrap().0;
                v.go_to_bookmark(&rows[0], cx);
                v.toggle_sidebar(window, cx);
            })
        });
        let shared = cx.read(|cx| view.read(cx).shared().unwrap().clone());
        for (items, expected) in [
            (vec![b.clone(), a.clone(), new_entry("C", 0)], "A"),
            (vec![a.clone(), a, b], "B"),
        ] {
            shared.update(cx, |doc, cx| {
                doc.edits
                    .as_mut()
                    .unwrap()
                    .import_metadata(crate::history::metadata::Metadata {
                        bookmarks: Some(items),
                        ..Default::default()
                    });
                cx.notify();
            });
            cx.run_until_parked();
            view.update(cx, |v, cx| v.prepare_chapter(cx));
            cx.run_until_parked();
            view.update(cx, |v, _| {
                assert_eq!(v.reading_title().as_deref(), Some(expected))
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_drag_that_scrolls_while_another_window_was_drawn_keeps_its_target(
        cx: &mut gpui::TestAppContext,
    ) {
        let items = (0..200)
            .map(|i| new_entry(&format!("Page {i}"), i))
            .collect();
        let (dir, view, cx) = outline_tab("bookmarks-two-displays", items, cx);
        // One step of the timer with the pointer at the lower edge of the list.
        let scrolled_to = |cx: &mut gpui::VisualTestContext| {
            view.update(cx, |viewer, cx| {
                viewer.bookmark_drag_press(vec![0], point(px(40.), px(140.)), cx);
                let outline = viewer.outline().unwrap();
                let list = outline.scroll.0.borrow().base_handle.clone();
                list.set_offset(point(px(0.), px(0.)));
                let drag = outline.drag.as_mut().unwrap();
                drag.active = true;
                drag.pointer_y = Some(f32::from(list.bounds().bottom()) - 2.);
                assert!(viewer.tick_bookmark_auto_scroll(cx));
                viewer.outline().unwrap().drag.take().unwrap().target
            })
        };
        let own = scrolled_to(cx);
        assert!(matches!(own, Some(DropDestination::Target { .. })));
        cx.update(|_, cx| {
            cx.global_mut::<Settings>().active.follow_display_for_test();
        });
        let other = cx.add_window(|_, _| gpui::Empty);
        let mut other = gpui::VisualTestContext::from_window(other.into(), cx);
        other.simulate_scale_factor_change(2.0);
        other.update(|window, cx| Settings::follow_display(window, cx));
        assert_eq!(scrolled_to(cx), own);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn page_jumps_reuse_the_rows_when_only_the_highlight_changes(cx: &mut gpui::TestAppContext) {
        let items: Vec<_> = (0..4).map(|i| new_entry(&format!("Page {i}"), i)).collect();
        let (dir, view, cx) = outline_tab("bookmarks-row-reuse", items.clone(), cx);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let expected = rows(&items, &BTreeSet::new());
                let mut previous = viewer.sync_outline().unwrap().0;
                let mut built = 0;
                for mode in [
                    DisplayMode::ExpandCurrentPath,
                    DisplayMode::TopLevelOnly,
                    DisplayMode::ExpandAll,
                ] {
                    viewer.set_display_mode(mode, cx);
                    for page in [4, 2, 3, 1] {
                        viewer.page = page;
                        let (shown, active, _) = viewer.sync_outline().unwrap();
                        if !Arc::ptr_eq(&previous, &shown) {
                            built += shown.len();
                        }
                        assert_eq!(*shown, expected);
                        assert_eq!(active, BTreeSet::from([vec![page - 1]]));
                        assert!(viewer.outline().unwrap().collapsed.is_empty());
                        previous = shown;
                    }
                }
                assert_eq!(built, 0, "highlight changes must not rebuild bookmark rows");
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn cached_rows_follow_open_branches_rename_and_edits(cx: &mut gpui::TestAppContext) {
        let mut items = vec![
            json!({"title":"Part A","items":[{"title":"A1","pageIndex":0,"bold":true},{"title":"A2","pageIndex":1,"pageYRatio":0.5}]}),
            json!({"title":"Part B","items":[{"title":"B1","pageIndex":2,"italic":true},{"title":"B2","pageIndex":3}]}),
        ];
        let (dir, view, cx) = outline_tab("bookmarks-row-visibility", items.clone(), cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let check = |viewer: &mut Viewer,
                             items: &[Value],
                             closed: &[usize],
                             current: [usize; 2]| {
                    let (shown, active, _) = viewer.sync_outline().unwrap();
                    let collapsed = closed.iter().map(|i| vec![*i]).collect();
                    assert_eq!(viewer.outline().unwrap().collapsed, collapsed);
                    assert_eq!(*shown, rows(items, &collapsed));
                    assert_eq!(active, BTreeSet::from([vec![current[0]], current.to_vec()]));
                    shown
                };
                viewer.page = 1;
                let first = check(viewer, &items, &[1], [0, 0]);
                viewer.page = 2;
                assert!(Arc::ptr_eq(&first, &check(viewer, &items, &[1], [0, 1])));
                viewer.outline().unwrap().selection = Selection::single(Some(vec![0, 1]));
                viewer.start_rename(window, cx);
                viewer.page = 4;
                check(viewer, &items, &[], [1, 1]);
                viewer.finish_rename(false, window, cx);
                check(viewer, &items, &[0], [1, 1]);

                viewer.set_display_mode(DisplayMode::TopLevelOnly, cx);
                check(viewer, &items, &[0, 1], [1, 1]);
                viewer.set_expanded(&vec![1], true, cx);
                check(viewer, &items, &[0], [1, 1]);
                viewer.set_expanded(&vec![1], false, cx);
                check(viewer, &items, &[0, 1], [1, 1]);
                viewer.set_display_mode(DisplayMode::ExpandAll, cx);
                check(viewer, &items, &[], [1, 1]);
                viewer.edit_outline("rename", cx, |items| {
                    edit::rename(items, &[1, 1], "Updated")
                });
                items[1]["items"][1]["title"] = json!("Updated");
                check(viewer, &items, &[], [1, 1]);
                viewer.handle_undo_redo(false, window, cx);
                items[1]["items"][1]["title"] = json!("B2");
                check(viewer, &items, &[], [1, 1]);
            })
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    fn select_path(view: &gpui::Entity<Viewer>, path: &[usize], cx: &mut gpui::VisualTestContext) {
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.outline().expect("outline").selection =
                    Selection::single(Some(path.to_vec()));
                cx.notify();
            })
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn editing_keys_work_directly_without_edit_mode(cx: &mut gpui::TestAppContext) {
        let items = vec![
            json!({"title": "First", "pageIndex": 0, "items": [
                {"title": "Child", "pageIndex": 1, "items": []}
            ]}),
            json!({"title": "Second", "pageIndex": 2, "items": []}),
        ];
        let (dir, view, cx) = outline_tab("bookmarks-direct-keys", items, cx);
        // Whether Alt+Left is bound to Back where the focus is, under the app's workspace.
        let alt_left_goes_back = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                let mut context = vec![gpui::KeyContext::parse("Workspace").unwrap()];
                context.extend(window.context_stack());
                let stroke = gpui::Keystroke::parse("alt-left").unwrap();
                let (bindings, _) = cx
                    .key_bindings()
                    .borrow()
                    .bindings_for_input(&[stroke], &context);
                bindings.last().is_some_and(|binding| {
                    binding
                        .action()
                        .as_any()
                        .is::<crate::shell::commands::NavigateBack>()
                })
            })
        };
        select_path(&view, &[1], cx);
        // In an editable outline, Alt+Left is reserved for moving bookmarks out instead of Back.
        assert!(!alt_left_goes_back(cx));

        // Alt+Up moves immediately without toggling any mode.
        cx.simulate_keystrokes("alt-up");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                assert!(viewer.edit_snapshot().expect("edits").1.can_undo());
                assert_eq!(viewer.selected_bookmark(), Some(vec![0]));
            })
        });

        // F2 opens inline rename immediately; Escape cancels.
        cx.simulate_keystrokes("f2");
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).is_typing_bookmark_title()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.read(|cx| view.read(cx).is_typing_bookmark_title()));

        // Alt+Down moves back, Alt+Right nests under First, Alt+Left moves back out.
        cx.simulate_keystrokes("alt-down");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| view.read(cx).selected_bookmark()),
            Some(vec![1])
        );
        cx.simulate_keystrokes("alt-right");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| view.read(cx).selected_bookmark()),
            Some(vec![0, 1])
        );
        cx.simulate_keystrokes("alt-left");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| view.read(cx).selected_bookmark()),
            Some(vec![1])
        );

        // Delete removes immediately.
        cx.simulate_keystrokes("delete");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                let (shown, _, _) = viewer.sync_outline().expect("outline");
                assert!(shown.iter().all(|row| row.title != "Second"));
            })
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn page_keys_turn_pages_from_the_outline(cx: &mut gpui::TestAppContext) {
        let items = vec![json!({"title": "First", "pageIndex": 0, "items": []})];
        let (dir, view, cx) = outline_tab("bookmarks-page-keys", items, cx);
        cx.simulate_keystrokes("pagedown");
        assert_eq!(cx.read(|cx| view.read(cx).page), 2);
        cx.simulate_keystrokes("pageup");
        assert_eq!(cx.read(|cx| view.read(cx).page), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_web_bookmark_opens_on_plain_click_and_selects_on_modified_click(
        cx: &mut gpui::TestAppContext,
    ) {
        let items = vec![json!({
            "title": "Website", "pageIndex": null, "items": [],
            "originalAction": {"dict": [
                ["S", {"name": "URI"}],
                ["URI", {"literal": "https://example.org".as_bytes().to_vec()}]
            ]}
        })];
        let (dir, view, cx) = outline_tab("bookmarks-web-click", items, cx);
        let click_with = |modifiers: gpui::Modifiers, cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    let row = viewer.sync_outline().expect("outline").0[0].clone();
                    viewer.bookmark_row_click(&row, modifiers, cx);
                    assert_eq!(viewer.selected_bookmark(), Some(vec![0]));
                })
            })
        };
        click_with(gpui::Modifiers::control(), cx);
        assert_eq!(cx.opened_url(), None);
        click_with(Default::default(), cx);
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.org/"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn left_and_right_move_between_a_bookmark_and_its_children(cx: &mut gpui::TestAppContext) {
        let items = vec![json!({"title": "Parent", "pageIndex": 0, "items": [
            {"title": "Leaf", "pageIndex": 1, "items": []},
            {"title": "Branch", "pageIndex": 2, "items": [
                {"title": "Deep", "pageIndex": 3, "items": []}
            ]}
        ]})];
        let (dir, view, cx) = outline_tab("bookmarks-left-right", items, cx);
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.set_expanded(&vec![0], false, cx)));
        select_path(&view, &[0], cx);
        let mut press = |key: &str| {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            cx.update(|_, cx| view.read(cx).selected_bookmark().expect("selection"))
        };
        assert_eq!(press("right"), [0], "opens the branch");
        assert_eq!(press("right"), [0, 0], "steps to the first child");
        assert_eq!(press("right"), [0, 0], "a leaf stays");
        assert_eq!(press("left"), [0], "a leaf goes to its parent");
        press("right");
        assert_eq!(press("down"), [0, 1]);
        assert_eq!(press("left"), [0], "a closed branch goes to its parent");
        assert_eq!(press("left"), [0], "closes the open parent");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Presses the title of shown row `index` `count` times in a row.
    fn press_title(index: usize, count: usize, cx: &mut gpui::VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let selector: &'static str = Box::leak(format!("bookmark-title-{index}").into_boxed_str());
        let position = cx.debug_bounds(selector).expect("title").center();
        for click_count in 1..=count {
            title_click(position, click_count, cx);
        }
    }

    fn title_click(position: Point<Pixels>, click_count: usize, cx: &mut gpui::VisualTestContext) {
        cx.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers: Default::default(),
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(gpui::MouseUpEvent {
            button: MouseButton::Left,
            position,
            modifiers: Default::default(),
            click_count,
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    /// The first click goes to the bookmark, the second renames its row in place, and Enter
    /// keeps the new title while Escape gives it up.
    #[gpui::test]
    fn a_double_click_on_a_title_renames_it_in_place(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("bookmarks-double-click", five(), cx);
        let state = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|_, cx| {
                view.update(cx, |viewer, _| {
                    let shown = viewer.sync_outline().expect("outline").0;
                    let last = shown.last().expect("row").title.clone();
                    let renaming = viewer.outline().expect("outline").rename.is_some();
                    (viewer.page, renaming, last)
                })
            })
        };
        // A's child is shown on page 1, so D is the last of five rows.
        let rows =
            cx.update(|_, cx| view.update(cx, |viewer, _| viewer.sync_outline().unwrap().0.len()));
        press_title(rows - 1, 1, cx);
        assert_eq!(
            state(cx),
            (4, false, "D".into()),
            "one click only goes there"
        );

        for (key, typed, kept) in [("enter", "Read", "Read"), ("escape", "Given up", "Read")] {
            let last = cx.update(|_, cx| {
                view.update(cx, |viewer, _| viewer.sync_outline().unwrap().0.len() - 1)
            });
            press_title(last, 2, cx);
            assert!(state(cx).1, "the title is a field: {typed}");
            cx.simulate_input(typed);
            cx.simulate_keystrokes(key);
            assert_eq!(state(cx), (4, false, kept.into()), "{typed}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The first click leaves the page whose branch was open. The rows below that branch stay in
    /// place for the second click and the field; then the branch closes.
    #[gpui::test]
    fn a_double_click_stays_on_its_bookmark_when_a_branch_above_closes(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = outline_tab("bookmarks-double-click-shift", five(), cx);
        let state = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|_, cx| {
                view.update(cx, |viewer, _| {
                    let rows = viewer.sync_outline().expect("outline").0.len();
                    let page = viewer.page;
                    let rename = viewer.outline().expect("outline").rename.as_ref();
                    (page, rows, rename.map(|rename| rename.path.clone()))
                })
            })
        };
        let wait = |cx: &mut gpui::VisualTestContext| {
            cx.executor().advance_clock(DOUBLE_CLICK_TIME * 2);
            cx.run_until_parked();
        };
        assert_eq!(state(cx), (1, 5, None), "A, A1, B, C, D");
        // Without the hold the second click falls on the row below, C.
        press_title(2, 2, cx);
        assert_eq!(state(cx), (2, 5, Some(vec![1])));
        wait(cx);
        assert_eq!(state(cx).1, 5, "the field stays where it opened");
        cx.simulate_keystrokes("escape");
        assert_eq!(state(cx), (2, 4, None));

        click(&view, "A", Default::default(), cx);
        press_title(4, 1, cx);
        assert_eq!(state(cx), (4, 5, None));
        wait(cx);
        assert_eq!(
            state(cx),
            (4, 4, None),
            "one click closes it a moment later"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_slow_double_click_never_renames_a_different_row(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("bookmarks-slow-click", five(), cx);
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let at = cx.debug_bounds("bookmark-title-2").unwrap().center();
        title_click(at, 1, cx); // B
        cx.executor().advance_clock(DOUBLE_CLICK_TIME * 2);
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(chosen(&view, cx), ["B"]);
        title_click(at, 2, cx); // C now occupies the same spot.
        assert_eq!(chosen(&view, cx), ["B"]);
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                assert!(viewer.outline().unwrap().rename.is_none());
            })
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The write check of a file on a slow drive may answer after the user went on. The second click
    /// is made here without its wait, then `meanwhile` happens, then the answer comes.
    fn late_answer(
        view: &gpui::Entity<Viewer>,
        title: &str,
        meanwhile: impl FnOnce(&mut Viewer, &mut Window, &mut Context<Viewer>),
        cx: &mut gpui::VisualTestContext,
    ) -> Option<(Path, String)> {
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let focus = viewer.tab.sidebar.as_ref().unwrap().focuses.outline.clone();
                window.focus(&focus, cx);
                let shown = viewer.sync_outline().expect("outline").0;
                let row = shown.iter().find(|row| row.title == title).expect("row");
                viewer.bookmark_row_click(row, Default::default(), cx);
                viewer.rename_clicked_bookmark(row, window, cx);
                assert!(viewer.outline().unwrap().rename.is_none(), "it waits");
                meanwhile(viewer, window, cx);
            })
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let _ = viewer.sync_outline();
                let rename = viewer.outline().unwrap().rename.as_ref()?;
                Some((rename.path.clone(), rename.field.read(cx).text().to_owned()))
            })
        })
    }

    #[gpui::test]
    fn a_late_answer_opens_no_field_after_the_focus_went_elsewhere(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("bookmarks-late-focus", five(), cx);
        let elsewhere = cx.update(|_, cx| cx.focus_handle());
        let find = elsewhere.clone();
        let renamed = late_answer(&view, "D", |_, window, cx| window.focus(&find, cx), cx);
        assert_eq!(renamed, None);
        cx.update(|window, _| assert!(elsewhere.is_focused(window), "the focus stays"));
        // Nor on a row chosen since.
        let other = |viewer: &mut Viewer, _: &mut Window, _: &mut Context<Viewer>| {
            viewer.outline().unwrap().selection = Selection::single(Some(vec![1]));
        };
        assert_eq!(late_answer(&view, "D", other, cx), None);
        // With nothing in between it opens.
        let renamed = late_answer(&view, "D", |_, _, _| {}, cx);
        assert_eq!(renamed, Some((vec![3], "D".into())));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_late_answer_renames_the_bookmark_that_was_clicked(cx: &mut gpui::TestAppContext) {
        // A linked view changes the outline.
        fn change(
            edit: impl FnOnce(&mut Vec<Value>) + 'static,
        ) -> impl FnOnce(&mut Viewer, &mut Window, &mut Context<Viewer>) {
            move |viewer, _, cx| {
                let shared = viewer.shared().expect("shared").clone();
                shared.update(cx, |shared, cx| {
                    let edits = shared.edits.as_mut().expect("edits");
                    let mut next = edits.metadata().clone();
                    edit(next.bookmarks.as_mut().expect("bookmarks"));
                    edits.set_metadata(next).expect("metadata");
                    cx.notify();
                });
            }
        }
        let (dir, view, cx) = outline_tab("bookmarks-late-outline", five(), cx);
        let new = json!({"title": "New", "pageIndex": 0, "items": []});
        // Another bookmark takes the place B had.
        let renamed = late_answer(&view, "B", change(move |items| items.insert(1, new)), cx);
        assert_eq!(renamed, Some((vec![2], "B".into())));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let gone = change(|items| {
            items.remove(2);
        });
        assert_eq!(late_answer(&view, "B", gone, cx), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// While a job runs, before the edits are read, or on a file that may not be written, a
    /// double-click still goes to the bookmark but opens no field.
    #[gpui::test]
    fn a_double_click_opens_no_field_on_a_document_that_takes_no_edit(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = outline_tab("bookmarks-double-click-refused", five(), cx);
        let file = dir.join("sample.pdf");
        let read_only = |on: bool| {
            let mut permissions = std::fs::metadata(&file).unwrap().permissions();
            permissions.set_readonly(on);
            std::fs::set_permissions(&file, permissions).unwrap();
        };
        let paging = |on: bool, cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                let shared = view.read(cx).shared().expect("shared").clone();
                shared.update(cx, |shared, cx| {
                    shared.edits.as_mut().expect("edits").set_paging(on);
                    cx.notify();
                });
            })
        };
        let look = |case: &str, opens: bool, cx: &mut gpui::VisualTestContext| {
            click(&view, "A", Default::default(), cx);
            let last = cx.update(|_, cx| {
                view.update(cx, |viewer, _| viewer.sync_outline().unwrap().0.len() - 1)
            });
            press_title(last, 2, cx);
            cx.run_until_parked();
            let (page, renaming) = cx.update(|_, cx| {
                view.update(cx, |viewer, _| {
                    let renaming = viewer.outline().expect("outline").rename.is_some();
                    (viewer.page, renaming)
                })
            });
            assert_eq!((page, renaming), (4, opens), "{case}");
        };

        read_only(true);
        look("read-only file", false, cx);
        read_only(false);

        let busy = |on: bool, cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| view.update(cx, |viewer, _| viewer.set_editor_busy_for_test(on)))
        };
        busy(true, cx);
        look("running job", false, cx);
        busy(false, cx);

        paging(true, cx);
        look("page operation", false, cx);
        paging(false, cx);

        look("free document", true, cx);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn five() -> Vec<Value> {
        let leaf = |title: &str, page: u32| json!({"title": title, "pageIndex": page, "items": []});
        vec![
            json!({"title": "A", "pageIndex": 0, "items": [leaf("A1", 1)]}),
            leaf("B", 1),
            leaf("C", 2),
            leaf("D", 3),
        ]
    }

    /// Clicks the shown row called `title`.
    fn click(
        view: &gpui::Entity<Viewer>,
        title: &str,
        modifiers: gpui::Modifiers,
        cx: &mut gpui::VisualTestContext,
    ) {
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let shown = viewer.sync_outline().expect("outline").0;
                let row = shown.iter().find(|row| row.title == title).expect("row");
                viewer.bookmark_row_click(row, modifiers, cx);
            })
        });
        cx.run_until_parked();
    }

    fn chosen(view: &gpui::Entity<Viewer>, cx: &mut gpui::VisualTestContext) -> Vec<String> {
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                let _ = viewer.sync_outline();
                let chosen = viewer.chosen_bookmarks();
                let tree = &viewer.tab.sidebar.as_ref().expect("sidebar").outline;
                let tree = &tree.cache.as_ref().expect("cache").tree;
                chosen
                    .iter()
                    .map(|path| entry_at(tree, path).expect("entry")["title"].clone())
                    .map(|title| title.as_str().expect("title").to_owned())
                    .collect()
            })
        })
    }

    fn undo_redo(view: &gpui::Entity<Viewer>, redo: bool, cx: &mut gpui::VisualTestContext) {
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.handle_undo_redo(redo, window, cx))
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_new_bookmark_opens_its_name_and_space_goes_to_a_bookmark(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("bookmarks-name-new", five(), cx);
        let titles = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                view.update(cx, |viewer, _| {
                    let _ = viewer.sync_outline();
                    let tree = &viewer.tab.sidebar.as_ref().unwrap().outline;
                    let tree = &tree.cache.as_ref().unwrap().tree;
                    titles(tree)
                })
            })
        };
        let before = titles(cx);
        // Selecting D and clicking + inserts right after D (at the end of root), commits in one Undo step.
        click(&view, "D", Default::default(), cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.add_bookmark_from_toolbar(window, cx)
            })
        });
        cx.run_until_parked();
        cx.simulate_input("Chapter");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(titles(cx).last().unwrap(), &(0, "Chapter".to_owned()));
        undo_redo(&view, false, cx);
        assert_eq!(
            titles(cx),
            before,
            "adding and naming must be one Undo step"
        );
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                assert!(!viewer.edit_snapshot().expect("edits").1.can_undo());
            })
        });

        // Inside a closed branch: AddChild opens the branch, and Escape cancels without adding.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_expanded(&vec![0], false, cx);
                let target = viewer.bookmark_identity(&[0]).unwrap();
                let choice = super::super::context_menu::BookmarkChoice::AddChild;
                viewer.apply_bookmark_choice(target, choice, window, cx);
                assert!(
                    !viewer.outline().unwrap().collapsed.contains(&vec![0]),
                    "adding a child must open its closed parent"
                );
            })
        });
        cx.run_until_parked();
        cx.simulate_input("Nested");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(titles(cx), before, "Escape must cancel a new bookmark");
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                assert!(!viewer.edit_snapshot().expect("edits").1.can_undo());
            })
        });

        click(&view, "D", Default::default(), cx);
        let page = cx.update(|_, cx| view.read(cx).page);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.jump(if page == 1 { 2 } else { 1 });
                let focus = &viewer.tab.sidebar.as_ref().unwrap().focuses.outline;
                window.focus(&focus.clone(), cx);
            })
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| view.read(cx).page), page);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn modified_clicks_choose_rows_without_turning_the_page(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("bookmarks-multi-click", five(), cx);
        let shift = gpui::Modifiers::shift();
        let toggle = gpui::Modifiers::control();
        let page = |cx: &mut gpui::VisualTestContext| cx.update(|_, cx| view.read(cx).page);

        click(&view, "A", Default::default(), cx);
        assert_eq!((chosen(&view, cx), page(cx)), (vec!["A".into()], 1));
        // The current page's branch is open, so the range takes the shown child.
        click(&view, "C", shift, cx);
        assert_eq!(chosen(&view, cx), ["A", "A1", "B", "C"]);
        assert_eq!(
            marked(&view, cx).as_deref(),
            Some("C"),
            "page 1 stays shown"
        );
        click(&view, "B", shift, cx);
        assert_eq!(chosen(&view, cx), ["A", "A1", "B"], "the anchor stays");
        click(&view, "D", toggle, cx);
        assert_eq!(chosen(&view, cx), ["A", "A1", "B", "D"]);
        click(&view, "A", toggle, cx);
        assert_eq!(chosen(&view, cx), ["A1", "B", "D"]);
        assert_eq!(page(cx), 1, "modified clicks never turn the page");
        assert_eq!(
            marked(&view, cx).as_deref(),
            Some("A"),
            "the clicked row is current"
        );

        // A plain click collapses back to one row and navigates.
        click(&view, "C", Default::default(), cx);
        assert_eq!((chosen(&view, cx), page(cx)), (vec!["C".into()], 3));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn marked(view: &gpui::Entity<Viewer>, cx: &mut gpui::VisualTestContext) -> Option<String> {
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                let (_, active_paths, _) = viewer.sync_outline().expect("outline");
                let outline = viewer.outline().expect("outline");
                let path = outline.current_row(&active_paths)?;
                let tree = &outline.cache.as_ref()?.tree;
                Some(entry_at(tree, &path)?["title"].as_str()?.to_owned())
            })
        })
    }

    #[gpui::test]
    fn shift_arrows_grow_and_shrink_the_range(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("bookmarks-multi-keys", five(), cx);
        click(&view, "B", Default::default(), cx);
        for (key, rows) in [
            ("shift-down", vec!["B", "C"]),
            ("shift-down", vec!["B", "C", "D"]),
            ("shift-up", vec!["B", "C"]),
            ("shift-up", vec!["B"]),
            ("shift-up", vec!["A", "B"]),
            ("down", vec!["B"]),
        ] {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            assert_eq!(chosen(&view, cx), rows, "after {key}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn removing_chosen_bookmarks_is_one_undo_step(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("bookmarks-multi-remove", five(), cx);
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.set_expanded(&vec![0], true, cx)));
        for title in ["A", "A1", "C"] {
            click(&view, title, gpui::Modifiers::control(), cx);
        }
        cx.simulate_keystrokes("delete");
        cx.run_until_parked();
        let titles = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                view.update(cx, |viewer, _| {
                    let shown = viewer.sync_outline().expect("outline").0;
                    shown
                        .iter()
                        .map(|row| row.title.clone())
                        .collect::<Vec<_>>()
                })
            })
        };
        assert_eq!(titles(cx), ["B", "D"]);
        undo_redo(&view, false, cx);
        assert_eq!(titles(cx).len(), 5);
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                assert!(!viewer.edit_snapshot().expect("edits").1.can_undo());
            })
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_selection_follows_its_bookmarks_through_moves_and_undo(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("bookmarks-multi-follow", five(), cx);
        click(&view, "B", Default::default(), cx);
        click(&view, "C", gpui::Modifiers::shift(), cx);

        // Dragging a chosen row moves every chosen one, together.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.drop_bookmarks(&[vec![1], vec![2]], DropDestination::RootEnd, cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(chosen(&view, cx), ["B", "C"]);
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                let paths: Vec<_> = viewer.chosen_bookmarks().into_iter().collect();
                assert_eq!(paths, [vec![2], vec![3]]);
            })
        });
        for redo in [false, true] {
            undo_redo(&view, redo, cx);
            assert_eq!(chosen(&view, cx), ["B", "C"], "redo: {redo}");
        }

        // A style applies to all of them, and its Undo keeps them chosen.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.bookmark_identity(&[2]).expect("target");
                viewer.apply_bookmark_choice(
                    target,
                    super::super::context_menu::BookmarkChoice::ToggleBold,
                    window,
                    cx,
                );
                let state = viewer.bookmark_menu_state(&[3]).expect("state");
                assert!(state.bold);
                assert_eq!((state.styled, state.removed), (2, 2));
                let other = viewer.bookmark_menu_state(&[0]).expect("state");
                assert!(!other.bold);
                assert_eq!((other.styled, other.removed), (1, 1));
            })
        });
        cx.run_until_parked();
        undo_redo(&view, false, cx);
        assert_eq!(chosen(&view, cx), ["B", "C"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_group_move_keeps_order_and_refuses_its_own_branches() {
        let paths = |list: &[&[usize]]| list.iter().map(|p| p.to_vec()).collect::<Vec<Path>>();
        let order = |items: &[Value]| titles(items).into_iter().map(|(d, t)| format!("{d}{t}"));
        let target = |path: &[usize], position| DropDestination::Target {
            path: path.to_vec(),
            position,
        };
        for (destination, expected) in [
            (target(&[1], DropPosition::Child), "0B 1A 2A1 1C 0D"),
            (target(&[3], DropPosition::Before), "0B 0A 1A1 0C 0D"),
            (target(&[3], DropPosition::After), "0B 0D 0A 1A1 0C"),
        ] {
            let mut items = five();
            edit::move_many(&mut items, &paths(&[&[0], &[2]]), &destination);
            assert_eq!(order(&items).collect::<Vec<_>>().join(" "), expected);
        }
        let mut items = five();
        let inside = target(&[0, 0], DropPosition::After);
        assert!(edit::move_many(&mut items, &paths(&[&[0], &[2]]), &inside).is_none());
        assert_eq!(items, five());
    }

    #[gpui::test]
    fn bookmarks_panel_controls_stay_stable_across_every_frame_on_page_turn(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = super::super::tab::tests::editable_tab("bookmarks-every-frame", cx);
        cx.update(|window, cx| {
            let shared = view.read(cx).shared().expect("shared").clone();
            shared.update(cx, |shared, cx| {
                shared.edits.as_mut().expect("edits").import_metadata(
                    crate::history::metadata::Metadata {
                        bookmarks: Some(vec![
                            json!({"title": "Chapter 1", "pageIndex": 0, "items": []}),
                            json!({"title": "Chapter 2", "pageIndex": 1, "items": []}),
                        ]),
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
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let selectors = ["bookmark-controls"];
        let frames = crate::ui::kept::assert_stable_across_frames(cx, &selectors, |cx| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.run_action(
                        crate::shell::commands::Action::NextPage,
                        crate::shell::commands::Origin::Toolbar,
                        window,
                        cx,
                    );
                });
            });
        });
        assert!(
            frames[0][0] && frames.last().unwrap()[0],
            "expected Bookmarks controls present across every frame: {frames:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The system ends the app while an input method still composes a title.
    #[gpui::test]
    fn a_title_in_composition_is_kept_when_the_system_ends_the_app(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler as _;
        let items = vec![json!({"title": "Original", "pageIndex": 0, "items": []})];
        let (dir, view, cx) = outline_tab("bookmark-composition", items, cx);
        select_path(&view, &[0], cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.start_rename(window, cx);
                let rename = viewer.outline().and_then(|outline| outline.rename.as_ref());
                let field = rename.expect("rename active").field.clone();
                field.update(cx, |field, cx| {
                    field.replace_text_in_range(None, "Chapter ", window, cx);
                    field.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                    assert!(field.is_composing());
                });
                viewer.commit_rename_on_leave(window, cx);
                assert!(viewer.is_typing_bookmark_title());
                viewer.keep_typed_values(window, cx);
                let (_, edits) = viewer.edit_snapshot().unwrap();
                let bookmarks = edits.metadata().bookmarks.as_ref().unwrap();
                assert_eq!(bookmarks[0]["title"], "Chapter ni");
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn bookmark_rename_commits_on_blur_panel_switch_save_and_keeps_old_on_empty_or_escape(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::EntityInputHandler as _;

        let items = vec![
            json!({"title": "Original", "pageIndex": 0, "items": []}),
            json!({"title": "Second", "pageIndex": 1, "items": []}),
        ];
        let (dir, view, cx) = outline_tab("bookmark-rename-rules", items, cx);
        let title_of = |index: usize, cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| {
                view.read(cx)
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .metadata()
                    .bookmarks
                    .as_ref()
                    .unwrap()[index]["title"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
        };
        let start_and_type = |path: &[usize], text: &str, cx: &mut gpui::VisualTestContext| {
            select_path(&view, path, cx);
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.start_rename(window, cx);
                    let field = viewer
                        .outline()
                        .and_then(|o| o.rename.as_ref())
                        .expect("rename active")
                        .field
                        .clone();
                    field.update(cx, |f, cx| f.replace_text_in_range(None, text, window, cx));
                });
            });
            cx.run_until_parked();
        };

        cx.update(|window, _| window.activate_window());

        // A pasted text that is too long ends at the limit, on a whole letter.
        start_and_type(&[0], &"я€".repeat(1_000), cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.finish_rename(true, window, cx));
        });
        assert_eq!(title_of(0, cx), "я€".repeat(819));
        // A click during native preedit unmarks the text before blur.
        cx.update(|window, cx| {
            let long = "a".repeat(MAX_TITLE_BYTES - 1);
            let field = cx.new(|cx| {
                Field::inline_search(&long, "Name".into(), cx).with_max_bytes(MAX_TITLE_BYTES)
            });
            field.update(cx, |field, cx| {
                let end = long.len();
                field.replace_and_mark_text_in_range(Some(end..end), "語", None, window, cx);
                field.unmark_text(window, cx);
                assert_eq!(field.text().len(), long.len());
                field.replace_and_mark_text_in_range(Some(end - 1..end), "a語", None, window, cx);
                field.unmark_text(window, cx);
                assert_eq!(field.text(), long);
            });
        });

        // Where nothing more fits, typing over a selection deletes nothing.
        cx.update(|window, cx| {
            let long = "a".repeat(5_000);
            let field = cx.new(|cx| {
                Field::inline_search(&long, "Name".into(), cx).with_max_bytes(MAX_TITLE_BYTES)
            });
            field.update(cx, |field, cx| {
                field.replace_text_in_range(Some(0..10), "b", window, cx);
                assert_eq!(field.text(), long);
            });
        });

        // 1. Clicking elsewhere (blurring focus to reading surface) commits and closes rename.
        start_and_type(&[0], "After Blur", cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        assert_eq!(title_of(0, cx), "After Blur");
        assert!(cx.read(|cx| {
            view.read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .outline
                .rename
                .is_none()
        }));

        // 2. Switching sidebar panel commits typed text.
        start_and_type(&[0], "After Panel", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.show_sidebar_panel(crate::viewport::tab::Panel::Pages, window, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(title_of(0, cx), "After Panel");

        // 3. Save commits typed text before publishing.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.show_sidebar_panel(crate::viewport::tab::Panel::Bookmarks, window, cx);
            });
        });
        cx.run_until_parked();
        start_and_type(&[0], "After Save", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.run_action(
                    crate::shell::commands::Action::Reader(crate::shell::catalog::Command::Save),
                    crate::shell::commands::Origin::Keyboard,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert_eq!(title_of(0, cx), "After Save");

        // 4. Empty or whitespace-only name keeps the previous name on leave.
        start_and_type(&[0], "   ", cx);
        cx.update(|window, cx| {
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        assert_eq!(title_of(0, cx), "After Save");

        // 5. Escape cancels without committing.
        start_and_type(&[0], "Discarded", cx);
        cx.update(|window, cx| {
            window.dispatch_action(Box::new(field::CancelSearch), cx);
        });
        cx.run_until_parked();
        assert_eq!(title_of(0, cx), "After Save");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn bookmark_rename_ends_on_header_and_toolbar_presses(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("bookmark-rename-outside", five(), cx);
        cx.update(|window, _| window.activate_window());
        let start = |cx: &mut gpui::VisualTestContext| {
            select_path(&view, &[0], cx);
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| viewer.start_rename(window, cx));
                window.draw(cx).clear(cx);
            });
            assert!(cx.read(|cx| view.read(cx).is_typing_bookmark_title()));
        };
        for (selector, changed) in [("bookmark-controls", false), ("reader-toolbar", true)] {
            start(cx);
            if changed {
                cx.simulate_input("New title");
            }
            // The top padding in the header and the left padding in the toolbar hold no control.
            let bounds = cx.debug_bounds(selector).expect(selector);
            let at = bounds.origin + point(px(1.), px(1.));
            cx.simulate_mouse_down(at, MouseButton::Left, Default::default());
            cx.run_until_parked();
            cx.read(|cx| {
                let v = view.read(cx);
                assert!(!v.is_typing_bookmark_title(), "{selector}: closes on press");
                let (_, edits) = v.edit_snapshot().unwrap();
                assert_eq!(edits.can_undo(), changed);
                let title = &edits.metadata().bookmarks.as_ref().unwrap()[0]["title"];
                assert_eq!(
                    title.as_str(),
                    Some(if changed { "New title" } else { "A" })
                );
            });
            cx.simulate_mouse_up(at, MouseButton::Left, Default::default());
        }
        start(cx);
        press_on("icon-button:bookmark-expand-all", cx);
        cx.read(|cx| {
            let v = view.read(cx);
            assert!(!v.is_typing_bookmark_title());
            assert_eq!(
                v.tab.sidebar.as_ref().unwrap().outline.display,
                DisplayMode::ExpandAll
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A test tab with the bookmarks `titles` shown in the Bookmarks panel.
    fn styled_tab<'a>(
        name: &str,
        titles: &[&str],
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        std::path::PathBuf,
        gpui::Entity<Viewer>,
        &'a mut gpui::VisualTestContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab(name, cx);
        let shared = cx.update(|_, cx| view.read(cx).shared().expect("shared").clone());
        let items = titles
            .iter()
            .map(|title| json!({"title": title, "pageIndex": 0, "items": []}))
            .collect();
        cx.update(|_, cx| {
            shared.update(cx, |shared, cx| {
                shared.edits.as_mut().expect("edits").import_metadata(
                    crate::history::metadata::Metadata {
                        bookmarks: Some(items),
                        ..Default::default()
                    },
                );
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(crate::viewport::tab::Panel::Bookmarks, window, cx);
            });
        });
        cx.run_until_parked();
        (dir, view, cx)
    }

    fn open_style_menu(view: &gpui::Entity<Viewer>, cx: &mut gpui::VisualTestContext) {
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let position = gpui::point(gpui::px(60.), gpui::px(120.));
                viewer.bookmark_context_menu(vec![0], position, window, cx);
            });
        });
        cx.run_until_parked();
    }

    fn press_on(selector: &'static str, cx: &mut gpui::VisualTestContext) {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.run_until_parked();
    }

    /// Bold, italic and colour of each root bookmark.
    fn styles(
        view: &gpui::Entity<Viewer>,
        count: usize,
        cx: &mut gpui::VisualTestContext,
    ) -> Vec<(bool, bool, Option<String>)> {
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                (0..count)
                    .map(|index| {
                        let state = viewer.bookmark_menu_state(&[index]).expect("bookmark");
                        (state.bold, state.italic, state.color)
                    })
                    .collect()
            })
        })
    }

    fn undo(view: &gpui::Entity<Viewer>, cx: &mut gpui::VisualTestContext) {
        cx.update(|_, cx| {
            let shared = view.read(cx).shared().expect("shared").clone();
            shared.update(cx, |shared, cx| {
                assert!(shared.edits.as_mut().expect("edits").undo());
                cx.notify();
            });
        });
        cx.run_until_parked();
    }

    fn menu_is_open(view: &gpui::Entity<Viewer>, cx: &mut gpui::VisualTestContext) -> bool {
        cx.update(|_, cx| view.read(cx).menu_open(cx))
    }

    #[gpui::test]
    fn bookmark_style_clicks_leave_the_menu_open(cx: &mut gpui::TestAppContext) {
        let red = Some("#b91c1c".to_owned());
        // Two of one title: the menu has to find the one it was opened on, again and again.
        let (dir, view, cx) = styled_tab("style-menu-mouse", &["A", "A"], cx);
        open_style_menu(&view, cx);
        for selector in [
            "menu-bookmark-swatch-3",
            "menu-bookmark-toggle-0",
            "menu-bookmark-toggle-1",
        ] {
            press_on(selector, cx);
            assert!(menu_is_open(&view, cx), "closed after {selector}");
        }
        assert!(cx.debug_bounds("swatch-check-b91c1c").is_some());
        assert!(cx.debug_bounds("swatch-check-none").is_none());
        let plain = (false, false, None);
        assert_eq!(
            styles(&view, 2, cx),
            [(true, true, red.clone()), plain.clone()]
        );
        // Again takes it away, and the last colour wins.
        press_on("menu-bookmark-toggle-0", cx);
        press_on("menu-bookmark-swatch-2", cx);
        press_on("menu-bookmark-swatch-0", cx);
        assert!(cx.debug_bounds("swatch-check-none").is_some());
        assert!(cx.debug_bounds("swatch-check-b91c1c").is_none());
        assert_eq!(styles(&view, 2, cx), [(false, true, None), plain.clone()]);
        // One Undo step for each of the six clicks.
        for _ in 0..3 {
            undo(&view, cx);
        }
        assert_eq!(styles(&view, 2, cx)[0], (true, true, red.clone()));
        for _ in 0..3 {
            undo(&view, cx);
        }
        assert_eq!(styles(&view, 2, cx), [plain.clone(), plain]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn bookmark_style_keys_keep_the_menu_and_its_focus(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = styled_tab("style-menu-keys", &["A"], cx);
        cx.update(|_, cx| crate::ui::install(cx));
        open_style_menu(&view, cx);
        let focused = |cx: &mut gpui::VisualTestContext| cx.update(|window, cx| window.focused(cx));
        // Down to the Bold toggle, past Edit and the three Add rows.
        cx.simulate_keystrokes("down down down down down");
        let focus = focused(cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(menu_is_open(&view, cx));
        assert_eq!(styles(&view, 1, cx), [(true, false, None)]);
        // The highlight stayed on Bold, so Space takes it away again.
        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        assert_eq!(styles(&view, 1, cx), [(false, false, None)]);
        cx.simulate_keystrokes("right enter");
        cx.run_until_parked();
        assert_eq!(styles(&view, 1, cx), [(false, true, None)]);
        assert!(menu_is_open(&view, cx));
        assert!(focused(cx) == focus);
        // A command still closes.
        cx.simulate_keystrokes("up enter");
        cx.run_until_parked();
        assert!(!menu_is_open(&view, cx));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn several_chosen_bookmarks_take_each_style_from_one_menu(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = styled_tab("style-menu-several", &["A", "B", "A"], cx);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let sidebar = viewer.tab.sidebar.as_mut().expect("sidebar");
                sidebar.outline.selection = Selection::single(Some(vec![0]));
                sidebar.outline.selection.toggle(vec![2]);
                cx.notify();
            });
        });
        cx.run_until_parked();
        // One of the two is coloured: mixed colours check nothing.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.bookmark_identity(&[2]).expect("bookmark");
                let blue = super::super::context_menu::BookmarkChoice::SetColor(Some("#1d4ed8"));
                viewer
                    .tab
                    .sidebar
                    .as_mut()
                    .expect("sidebar")
                    .outline
                    .selection = Selection::single(Some(vec![2]));
                viewer.apply_bookmark_choice(target, blue, window, cx);
                let sidebar = viewer.tab.sidebar.as_mut().expect("sidebar");
                sidebar.outline.selection = Selection::single(Some(vec![0]));
                sidebar.outline.selection.toggle(vec![2]);
            });
        });
        cx.run_until_parked();
        open_style_menu(&view, cx);
        for mark in ["swatch-check-none", "swatch-check-1d4ed8"] {
            assert!(cx.debug_bounds(mark).is_none(), "{mark}");
        }
        press_on("menu-bookmark-toggle-0", cx);
        press_on("menu-bookmark-swatch-3", cx);
        press_on("menu-bookmark-toggle-1", cx);
        assert!(menu_is_open(&view, cx));
        let both = (true, true, Some("#b91c1c".to_owned()));
        assert_eq!(
            styles(&view, 3, cx),
            [both.clone(), (false, false, None), both]
        );
        // A removed target closes the menu and changes nothing.
        cx.update(|_, cx| {
            let shared = view.read(cx).shared().expect("shared").clone();
            shared.update(cx, |shared, cx| {
                let edits = shared.edits.as_mut().expect("edits");
                let mut next = edits.metadata().clone();
                next.bookmarks.as_mut().expect("bookmarks").drain(..);
                edits.set_metadata(next).expect("metadata");
                cx.notify();
            });
        });
        cx.run_until_parked();
        if menu_is_open(&view, cx) {
            press_on("menu-bookmark-toggle-0", cx);
        }
        assert!(!menu_is_open(&view, cx));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn bookmarks_toolbar_has_no_edit_mode_and_exposes_add_directly(cx: &mut gpui::TestAppContext) {
        let (dir, _view, cx) = outline_tab("bookmarks-no-edit-mode", five(), cx);
        cx.simulate_accessibility_activation();
        cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let labels: Vec<String> = cx.update(|window, _| {
            crate::ui::a11y_nodes(window)
                .values()
                .filter_map(|node| node["aria"]["label"].as_str().map(str::to_owned))
                .collect()
        });
        let add_label = cx.read(|cx| text(cx, "bookmarks.addBookmark"));
        let edit_mode_label = cx.read(|cx| text(cx, "bookmarks.enterEditMode"));
        assert!(
            labels.contains(&add_label),
            "Add bookmark button must be shown directly: {labels:?}"
        );
        assert!(
            !labels.contains(&edit_mode_label),
            "Edit bookmarks pencil button must be gone: {labels:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn reading_place_leaves_manual_scrolling_alone_until_the_next_page(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut items = vec![new_entry("Start", 0)];
        items.extend((0..60).map(|i| new_entry(&format!("Section {i}"), 1)));
        let (dir, view, cx) = outline_tab("bookmark-follow", items, cx);
        cx.simulate_resize(gpui::size(px(1200.), px(500.)));
        let list = cx.read(|cx| {
            view.read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .outline
                .scroll
                .0
                .borrow()
                .base_handle
                .clone()
        });
        let turn = |page, cx: &mut gpui::VisualTestContext| {
            view.update(cx, |viewer, cx| {
                viewer.jump(page);
                cx.notify();
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        turn(2, cx);
        let bottom = list.offset().y;
        assert!(bottom < px(-100.));
        cx.simulate_event(gpui::ScrollEvent {
            position: list.bounds().center(),
            delta: gpui::ScrollDelta::Lines(point(0., 5.)),
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(list.offset().y > bottom);
        turn(3, cx);
        assert_eq!(list.offset().y, bottom);
        turn(1, cx);
        assert_eq!(list.offset().y, px(0.));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn plus_opens_closed_parent_scrolls_into_view_escape_cancels_and_empty_blur_uses_page_label(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::EntityInputHandler as _;

        let mut items: Vec<Value> = (0..55)
            .map(|i| new_entry(&format!("Section {i}"), 0))
            .collect();
        items.push(json!({
            "title": "Closed Parent",
            "pageIndex": 1,
            "items": [new_entry("Existing Child", 2)],
        }));
        let (dir, view, cx) = outline_tab("bookmarks-plus-flow", items, cx);
        cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(420.)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.set_display_mode(DisplayMode::TopLevelOnly, cx);
                viewer.jump(3);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Parent [55] starts collapsed in TopLevelOnly, and list sits at the top.
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                let _ = viewer.sync_outline();
                assert!(viewer.outline().unwrap().collapsed.contains(&vec![55]));
            });
        });

        // Clicking + on page 3 inserts [55, 1] inside the closed parent, opens it, and scrolls.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.add_bookmark_from_toolbar(window, cx)
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let expected_default =
            cx.read(|cx| text(cx, "bookmarks.defaultPageTitle").replace("{page}", "3"));
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let (shown, _, _) = viewer.sync_outline().expect("outline");
                let outline = viewer.outline().unwrap();
                assert!(
                    !outline.collapsed.contains(&vec![55]),
                    "+ must open a closed parent"
                );
                let rename = outline.rename.as_ref().expect("pending rename open");
                assert_eq!(rename.path, vec![55, 1]);
                assert_eq!(rename.field.read(cx).text(), expected_default);
                assert!(
                    shown.iter().any(|row| row.path == vec![55, 1]),
                    "pending new bookmark must be shown in the list"
                );
                let offset_y = f32::from(outline.scroll.0.borrow().base_handle.offset().y);
                assert!(
                    offset_y < 0.0,
                    "new bookmark near the end must scroll the list into view, got offset_y={offset_y}"
                );
                assert!(
                    !viewer.edit_snapshot().expect("edits").1.can_undo(),
                    "pending new bookmark must not commit before confirmation"
                );
            });
        });

        // Escape cancels the pending new bookmark without creating an edit.
        cx.update(|window, cx| {
            window.dispatch_action(Box::new(field::CancelSearch), cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                let (shown, _, _) = viewer.sync_outline().expect("outline");
                assert!(!shown.iter().any(|row| row.path == vec![55, 1]));
                assert!(!viewer.edit_snapshot().expect("edits").1.can_undo());
            });
        });

        // Clicking +, clearing the name, and blurring keeps the bookmark as "Page 3" in 1 Undo step.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.add_bookmark_from_toolbar(window, cx);
                let field = viewer
                    .outline()
                    .and_then(|o| o.rename.as_ref())
                    .expect("pending rename")
                    .field
                    .clone();
                field.update(cx, |f, cx| f.replace_text_in_range(None, "   ", window, cx));
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let edits = view.read(cx).edit_snapshot().expect("edits").1;
            let bookmarks = edits.metadata().bookmarks.as_ref().unwrap();
            assert_eq!(bookmarks[55]["items"][1]["title"], expected_default);
            assert!(edits.can_undo());
        });
        undo_redo(&view, false, cx);
        cx.update(|_, cx| {
            let edits = view.read(cx).edit_snapshot().expect("edits").1;
            let bookmarks = edits.metadata().bookmarks.as_ref().unwrap();
            assert_eq!(bookmarks[55]["items"].as_array().unwrap().len(), 1);
            assert!(!edits.can_undo());
        });

        // Custom printed page label is reflected in the default "Page N" fallback.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document.as_mut().unwrap().labels =
                    crate::page_labels::PageLabels::from_ranges(
                        &[crate::history::metadata::LabelRange {
                            start_page: 1,
                            style: Some("r".into()),
                            prefix: String::new(),
                            start_number: 1,
                        }],
                        4,
                    );
                viewer.jump(3);
                viewer.add_bookmark_from_toolbar(window, cx);
                let field = viewer
                    .outline()
                    .and_then(|o| o.rename.as_ref())
                    .expect("pending rename")
                    .field
                    .clone();
                field.update(cx, |f, cx| f.replace_text_in_range(None, "", window, cx));
                viewer.commit_rename_on_leave(window, cx);
            });
        });
        cx.run_until_parked();
        let expected_roman =
            cx.read(|cx| text(cx, "bookmarks.defaultPageTitle").replace("{page}", "iii"));
        cx.update(|_, cx| {
            let edits = view.read(cx).edit_snapshot().expect("edits").1;
            let bookmarks = edits.metadata().bookmarks.as_ref().unwrap();
            assert_eq!(bookmarks[55]["items"][1]["title"], expected_roman);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn back_after_deletion_uses_the_next_surviving_page(cx: &mut gpui::TestAppContext) {
        use crate::history::pages::PageMap;
        use crate::workspace::navigation::Step;
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.viewport = (600., 400.);
            viewer.zoom = crate::viewport::Zoom::Manual(8.);
            viewer.continuous = true;
            viewer.view_mode = crate::layout::ViewMode::Single;
            let doc = viewer.document.as_mut().unwrap();
            doc.pages[1].view_box = [0., 0., 612., 5000.];
            doc.pages[2].view_box = [0., 0., 612., 180.];
            doc.pages_generation += 1;
            viewer.jump_to_page_fraction(2, 0.9, cx);
            viewer.explicit_jump(4, cx);
            let map = PageMap::delete(4, &[1]).unwrap();
            let doc = viewer.document.as_mut().unwrap();
            doc.pages.remove(1);
            doc.pages_generation += 1;
            viewer.tab.history.follow(&map);
            viewer.jump(3);
            viewer.navigate(Step::Back, cx);
            assert_eq!(viewer.page, 2);
            let g = viewer.geometry.as_ref().unwrap();
            let replacement = g.page_rects[1];
            let top = viewer.scroll.top + g.physical_scroll_origin;
            assert!(top <= replacement.top && top + viewer.viewport.1 > replacement.top);
            viewer.navigate(Step::Forward, cx);
            assert_eq!(viewer.page, 3);
        });
    }

    fn check_trailing_crop(cx: &mut gpui::TestAppContext, bounds: [f64; 4], rotation: u16) {
        use crate::workspace::navigation::Step;
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.viewport = (600., 400.);
            viewer.continuous = true;
            viewer.view_mode = crate::layout::ViewMode::Facing;
            viewer.zoom = crate::viewport::Zoom::Manual(8.);
            viewer.jump(2);
            let rect = viewer.geometry.as_ref().unwrap().page_rects[1];
            viewer.scroll.left = rect.left + rect.width * 0.8;
            viewer.scroll.top = rect.top + rect.height * 0.8;
            viewer.explicit_jump(4, cx);
            let doc = viewer.document.as_mut().unwrap();
            doc.pages[1].view_box = bounds;
            doc.pages[1].rotation = rotation;
            doc.pages_generation += 1;
            viewer.jump(4);
            viewer.navigate(Step::Back, cx);
            assert_eq!(viewer.page, 2);
            let g = viewer.geometry.as_ref().unwrap();
            let page = g.page_rects[1];
            let left = viewer.scroll.left;
            let top = viewer.scroll.top + g.physical_scroll_origin;
            let width = (left + 600.).min(page.left + page.width) - left.max(page.left);
            let height = (top + 400.).min(page.top + page.height) - top.max(page.top);
            assert!(
                width > 599. && height > 399.,
                "page 2 visible: {width} x {height}"
            );
        });
    }

    #[gpui::test]
    fn back_after_view_rotation_keeps_the_sheet_beside_the_gutter(cx: &mut gpui::TestAppContext) {
        use crate::{layout::ViewMode, viewport::Zoom, workspace::navigation::Step};
        for mode in [ViewMode::Single, ViewMode::Facing] {
            for turns in [3, 1, 2] {
                crate::viewport::tab::tests::with_reader(cx, |v, _, cx| {
                    v.viewport = (652., 500.);
                    v.continuous = true;
                    v.view_mode = mode;
                    v.zoom = Zoom::Manual(1.);
                    v.jump(1);
                    v.explicit_jump(4, cx);
                    v.rotate(turns);
                    v.fit(v.viewport, 1., cx);
                    v.navigate(Step::Back, cx);
                    let g = v.fit(v.viewport, 1., cx);
                    assert_eq!(v.page, 1, "{mode:?}, {turns} turns");
                    assert!(g.visible_area(&g.page_rects[0], v.scroll, 0.) > 0.);
                    v.navigate(Step::Forward, cx);
                    v.fit(v.viewport, 1., cx);
                    assert_eq!(v.page, 4);
                });
            }
        }
    }

    #[gpui::test]
    fn back_after_lower_crop(cx: &mut gpui::TestAppContext) {
        check_trailing_crop(cx, [0., 400., 612., 792.], 0);
    }

    #[gpui::test]
    fn back_after_right_crop(cx: &mut gpui::TestAppContext) {
        check_trailing_crop(cx, [0., 0., 350., 792.], 0);
    }

    #[gpui::test]
    fn back_after_rotated_crop(cx: &mut gpui::TestAppContext) {
        check_trailing_crop(cx, [0., 0., 350., 792.], 90);
    }

    #[gpui::test]
    fn back_projects_a_removed_point_onto_the_crop_edge(cx: &mut gpui::TestAppContext) {
        use crate::workspace::navigation::Step;
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.viewport = (600., 400.);
            viewer.continuous = true;
            viewer.view_mode = crate::layout::ViewMode::Single;
            viewer.zoom = crate::viewport::Zoom::Manual(8.);
            viewer.jump_to_page_fraction(2, 0.25, cx);
            let [x, y] = viewer.reading_point(2, false).unwrap();
            assert!(y > 400.);
            viewer.explicit_jump(4, cx);
            let doc = viewer.document.as_mut().unwrap();
            doc.pages[1].view_box = [0., 0., 612., 400.];
            doc.pages_generation += 1;
            viewer.jump(4);
            viewer.navigate(Step::Back, cx);
            assert_eq!(viewer.page, 2);
            let [left, top] = viewer.reading_point(2, false).unwrap();
            assert!((left - x).abs() < 0.1 && (top - 400.).abs() < 0.1);
        });
    }

    #[gpui::test]
    fn destination_zoom_fits_a_rotated_cropped_bookmark(cx: &mut gpui::TestAppContext) {
        use crate::viewport::Zoom;
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.viewport = (600., 400.);
            viewer.zoom = Zoom::FitHeight;
            let doc = viewer.document.as_mut().unwrap();
            let page = &mut doc.pages[1];
            page.view_box = [50., 100., 650., 900.];
            page.rotation = 90;
            page.user_unit = 2.;
            doc.pages_generation += 1;
            viewer.jump(1);
            let entry = json!({"title":"Detail","pageIndex":1,"items":[],
                "originalDestination":{"kind":"FitR","coordinates":[150,240,250,440]}});
            viewer.go_to_bookmark(&rows(&[entry], &BTreeSet::new())[0], cx);
            assert_eq!(viewer.zoom, Zoom::Manual(1.5));
            let geometry = viewer.geometry.as_ref().unwrap();
            let rect = geometry.page_rects[1];
            // Turned PDF y spans the viewport width, x fits inside its height.
            let left = rect.left + 140. * 3. - viewer.scroll.left;
            let top = rect.top + 100. * 3. - geometry.physical_scroll_origin - viewer.scroll.top;
            assert!(
                left.abs() < 0.01 && (-0.01..=100.01).contains(&top),
                "{left}, {top}"
            );
        });
    }

    #[gpui::test]
    fn destination_zoom_back_and_forward_restore_the_view(cx: &mut gpui::TestAppContext) {
        use crate::{viewport::Zoom, workspace::navigation::Step};
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.viewport = (600., 400.);
            viewer.zoom = Zoom::Manual(2.);
            viewer.jump(1);
            viewer.scroll_by(90., 120.);
            let before = viewer.reading_point(1, false).unwrap();
            let entry = json!({"title":"Detail","pageIndex":2,"items":[],
                "originalDestination":{"kind":"XYZ","coordinates":[75,650,4]}});
            viewer.go_to_bookmark(&rows(&[entry], &BTreeSet::new())[0], cx);
            viewer.navigate(Step::Back, cx);
            assert_eq!((viewer.page, viewer.zoom), (1, Zoom::Manual(2.)));
            assert_eq!(viewer.reading_point(1, false).unwrap(), before);
            viewer.navigate(Step::Forward, cx);
            assert_eq!((viewer.page, viewer.zoom), (3, Zoom::Manual(4.)));
        });
    }

    #[gpui::test]
    fn held_zoom_uses_painted_picture_for_bookmarks_inherited_links_and_back(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::ViewMode;
        use crate::selection::layer::{Destination, LinkTarget};
        use crate::viewport::{Zoom, tests::deliver_tiles};
        use crate::workspace::navigation::Step;
        use gpui::{Bounds, point, size};

        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(600.), px(400.)));
        for (continuous, view_mode, rotation, start_page) in [
            (true, ViewMode::Single, 0u16, 1usize),
            (false, ViewMode::Facing, 90u16, 2usize),
        ] {
            crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
                let mut generation = 1;
                viewer.viewport = (600., 400.);
                viewer.continuous = continuous;
                viewer.view_mode = view_mode;
                viewer.rotation = rotation;
                viewer.zoom = Zoom::Manual(2.0);
                viewer.jump(start_page);
                let local = viewer.geometry_page(start_page) - 1;
                let rect = viewer.geometry.as_ref().unwrap().page_rects[local];
                viewer.scroll.left = rect.left + rect.width * 0.2;
                viewer.scroll.top = rect.top + rect.height * 0.3;

                // Settle and paint the 2.0x picture completely.
                let _ = viewer.prepare(bounds, 2.0, false, cx);
                deliver_tiles(viewer, &mut generation);
                let settled = viewer.prepare(bounds, 2.0, false, cx);
                let keys: Vec<_> = settled
                    .images
                    .iter()
                    .filter_map(|(_, _, k)| k.clone())
                    .collect();
                let _ = viewer.retire_painted_tiles(&keys, cx);
                assert!((settled.zoom - 2.0).abs() < 1e-4);

                let painted = viewer.reading_point(start_page, false).unwrap();

                // Zoom about an off-centre point while holding the engine answer (no deliver_tiles).
                viewer.zoom_to(Zoom::Manual(5.0), (480.0, 340.0));
                let held = viewer.prepare(bounds, 2.0, false, cx);
                assert!(viewer.zoom_hold_before().is_some());
                assert!((held.zoom - 2.0).abs() < 1e-4);

                let target_point = viewer.reading_point(start_page, false).unwrap();
                assert!(
                    (target_point[0] - painted[0]).abs() > 20.0
                        && (target_point[1] - painted[1]).abs() > 20.0,
                    "invisible zoom target {target_point:?} must differ from painted {painted:?}"
                );

                // 1. Add Bookmark records the painted picture's PDF point, not the invisible target.
                let bookmark = viewer.current_bookmark("Held");
                let coords = bookmark["originalDestination"]["coordinates"]
                    .as_array()
                    .expect("XYZ coordinates");
                let bx = coords[0].as_f64().unwrap();
                let by = coords[1].as_f64().unwrap();
                assert!(
                    (bx - painted[0]).abs() < 0.1 && (by - painted[1]).abs() < 0.1,
                    "bookmark recorded {bx:?},{by:?} instead of painted {painted:?} (target {target_point:?})"
                );

                // 2. Following an internal XYZ link with a null axis inherits from the painted picture
                //    (both for same-page links, where `keep` must not copy the invisible target scroll,
                //    and for cross-page links).
                let dest = Destination::bookmark(&json!({
                    "kind": "XYZ",
                    "coordinates": [null, 600.0, null]
                }));
                assert_eq!(
                    viewer.pdf_anchor(start_page, dest, None).unwrap().keep,
                    [false, false],
                    "same-page link during held zoom must not keep invisible target scroll"
                );
                viewer.activate_link(LinkTarget::Page(4, dest), "test", cx);
                assert_eq!(viewer.page, 4);
                let landed = viewer.reading_point(4, false).unwrap();
                assert!(
                    (landed[0] - painted[0]).abs() < 0.5 && (landed[1] - 600.0).abs() < 0.5,
                    "inherited link landed at {landed:?}, expected x={} y=600 (target x={})",
                    painted[0],
                    target_point[0]
                );

                // 3. Going Back returns to the painted picture's departure PDF point.
                viewer.navigate(Step::Back, cx);
                assert_eq!(viewer.page, start_page);
                let back = viewer.reading_point(start_page, false).unwrap();
                assert!(
                    (back[0] - painted[0]).abs() < 0.5 && (back[1] - painted[1]).abs() < 0.5,
                    "Back returned to {back:?}, expected painted {painted:?} (target {target_point:?})"
                );

                // 4. Once a zoom completes and drops its hold, bookmarks reflect the newly painted target.
                viewer.zoom_to(Zoom::Manual(2.0), (480.0, 340.0));
                let _ = viewer.prepare(bounds, 2.0, false, cx);
                deliver_tiles(viewer, &mut generation);
                let _ = viewer.prepare(bounds, 2.0, false, cx);
                assert!(viewer.zoom_hold_before().is_none());
                let after = viewer.reading_point(start_page, true).unwrap();
                let bookmark_after = viewer.current_bookmark("After");
                let coords_after = bookmark_after["originalDestination"]["coordinates"]
                    .as_array()
                    .expect("XYZ coordinates");
                assert!((coords_after[0].as_f64().unwrap() - after[0]).abs() < 0.1);
                assert!((coords_after[1].as_f64().unwrap() - after[1]).abs() < 0.1);
            });
        }
    }

    #[gpui::test]
    fn held_bookmark_jump_preserves_back_across_the_settle_timer(cx: &mut gpui::TestAppContext) {
        use crate::viewport::{Zoom, tab::tests::editable_tab, tests::deliver_tiles};
        use crate::workspace::navigation::Step;
        use gpui::{Modifiers, MouseButton};

        let (dir, view, cx) = editable_tab("held-bookmark", cx);
        let mut generation = 1000;
        let draw =
            |cx: &mut gpui::VisualTestContext| cx.update(|window, cx| window.draw(cx).clear(cx));
        view.update(cx, |v, _| {
            v.zoom = Zoom::Manual(4.);
            v.continuous = true;
            v.view_mode = crate::layout::ViewMode::Single;
            v.jump(1);
            let bottom = v.geometry.as_ref().unwrap().page_rects[0].bottom();
            v.scroll_by(0., bottom - 100.);
        });
        draw(cx);
        view.update(cx, |v, _| deliver_tiles(v, &mut generation));
        draw(cx);
        let (from, to, press) = view.update(cx, |v, cx| {
            assert_eq!(v.page, 2);
            assert_eq!(v.live_anchor().page, 1);
            let from = v.scroll.top;
            let item = json!({"title":"Midway", "pageIndex":1, "pageYRatio":0.5, "items":[]});
            v.go_to_bookmark(&rows(&[item], &BTreeSet::new())[0], cx);
            (
                from,
                v.scroll.top,
                v.page_hitbox.as_ref().unwrap().bounds.center(),
            )
        });
        draw(cx);
        cx.simulate_mouse_down(press, MouseButton::Middle, Modifiers::none());
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(1100));
        cx.run_until_parked();
        view.update(cx, |v, _| {
            assert_eq!(v.history_anchor().sheet, 1);
            deliver_tiles(v, &mut generation);
        });
        cx.simulate_mouse_up(press, MouseButton::Middle, Modifiers::none());
        draw(cx);
        view.update(cx, |v, cx| {
            assert_eq!(v.history_anchor().sheet, 2);
            assert!(v.can_navigate(Step::Back, cx));
            v.navigate(Step::Back, cx);
            assert!((v.scroll.top - from).abs() < 0.01);
            v.navigate(Step::Forward, cx);
            assert!((v.scroll.top - to).abs() < 0.01);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn same_page_jump_hold_uses_painted_picture_for_bookmarks_inherited_links_and_back(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::ViewMode;
        use crate::selection::layer::{Destination, LinkTarget};
        use crate::viewport::{HoldKind, Zoom, tests::deliver_tiles};
        use crate::workspace::navigation::Step;
        use gpui::{Bounds, point, size};

        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(600.), px(400.)));
        for (continuous, view_mode, rotation, start_page) in [
            (true, ViewMode::Single, 0u16, 1usize),
            (false, ViewMode::Facing, 90u16, 2usize),
        ] {
            crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
                let mut generation = 1;
                viewer.viewport = (600., 400.);
                viewer.continuous = continuous;
                viewer.view_mode = view_mode;
                viewer.rotation = rotation;
                viewer.zoom = Zoom::Manual(5.0);
                viewer.jump(start_page);
                let local = viewer.geometry_page(start_page) - 1;
                let rect = viewer.geometry.as_ref().unwrap().page_rects[local];
                viewer.scroll.left = rect.left + rect.width * 0.15;
                viewer.scroll.top = rect.top + rect.height * 0.15;

                // Settle and paint the 5.0x picture completely at the upper-left passage.
                let _ = viewer.prepare(bounds, 2.0, false, cx);
                deliver_tiles(viewer, &mut generation);
                let settled = viewer.prepare(bounds, 2.0, false, cx);
                let keys: Vec<_> = settled
                    .images
                    .iter()
                    .filter_map(|(_, _, k)| k.clone())
                    .collect();
                let _ = viewer.retire_painted_tiles(&keys, cx);
                assert!((settled.zoom - 5.0).abs() < 1e-4);

                let painted = viewer.reading_point(start_page, false).unwrap();

                // Follow a bookmark to a distant place on the SAME page while holding engine tiles.
                let far = json!({
                    "title": "Far",
                    "pageIndex": start_page - 1,
                    "pageYRatio": 0.75,
                    "items": [],
                    "originalDestination": {"kind": "XYZ", "coordinates": [420.0, 200.0, null]}
                });
                viewer.go_to_bookmark(&rows(&[far], &BTreeSet::new())[0], cx);
                let held = viewer.prepare(bounds, 2.0, false, cx);
                assert_eq!(viewer.page, start_page);
                assert!(
                    matches!(
                        viewer.page_turn_hold.as_ref().map(|h| &h.kind),
                        Some(HoldKind::Turn(true))
                    ),
                    "same-page jump must hold the painted picture interactively as HoldKind::Turn(true)"
                );
                assert!(viewer.zoom_hold_before().is_none());
                assert!(!held.images.is_empty());

                let target_point = viewer.reading_point(start_page, false).unwrap();
                assert!(
                    (target_point[0] - painted[0]).abs() > 20.0
                        && (target_point[1] - painted[1]).abs() > 20.0,
                    "hidden same-page destination {target_point:?} must differ from painted {painted:?}"
                );

                // 1. Add Bookmark records the painted picture's PDF point, not the hidden jump destination.
                let bookmark = viewer.current_bookmark("SamePageHeld");
                let coords = bookmark["originalDestination"]["coordinates"]
                    .as_array()
                    .expect("XYZ coordinates");
                let bx = coords[0].as_f64().unwrap();
                let by = coords[1].as_f64().unwrap();
                assert!(
                    (bx - painted[0]).abs() < 0.1 && (by - painted[1]).abs() < 0.1,
                    "bookmark recorded {bx:?},{by:?} instead of painted {painted:?} (target {target_point:?})"
                );

                // 2. Same-page null-axis link must not copy hidden target scroll, and cross-page
                //    null-axis link must inherit from the painted picture.
                let dest = Destination::bookmark(&json!({
                    "kind": "XYZ",
                    "coordinates": [null, 600.0, null]
                }));
                assert_eq!(
                    viewer.pdf_anchor(start_page, dest, None).unwrap().keep,
                    [false, false],
                    "same-page link during held same-page jump must not keep hidden target scroll"
                );
                viewer.activate_link(LinkTarget::Page(4, dest), "test", cx);
                assert_eq!(viewer.page, 4);
                let landed = viewer.reading_point(4, false).unwrap();
                assert!(
                    (landed[0] - painted[0]).abs() < 0.5 && (landed[1] - 600.0).abs() < 0.5,
                    "inherited link landed at {landed:?}, expected x={} y=600 (target x={})",
                    painted[0],
                    target_point[0]
                );

                // 3. Back returns to the painted picture's departure PDF point, not the hidden jump destination.
                viewer.navigate(Step::Back, cx);
                assert_eq!(viewer.page, start_page);
                let back = viewer.reading_point(start_page, false).unwrap();
                assert!(
                    (back[0] - painted[0]).abs() < 0.5 && (back[1] - painted[1]).abs() < 0.5,
                    "Back returned to {back:?}, expected painted {painted:?} (target {target_point:?})"
                );

                // 4. Non-interactive turn to ANOTHER page keeps target coordinates.
                deliver_tiles(viewer, &mut generation);
                let settled2 = viewer.prepare(bounds, 2.0, false, cx);
                let keys2: Vec<_> = settled2
                    .images
                    .iter()
                    .filter_map(|(_, _, k)| k.clone())
                    .collect();
                let _ = viewer.retire_painted_tiles(&keys2, cx);
                viewer.jump(4);
                assert!(matches!(
                    viewer.page_turn_hold.as_ref().map(|h| &h.kind),
                    Some(HoldKind::Turn(false))
                ));
                assert_eq!(viewer.displayed_page(), 4);
                assert_eq!(
                    viewer.displayed_reading_point(4, false),
                    viewer.reading_point(4, false)
                );
            });
        }
    }

    #[gpui::test]
    fn back_and_forward_keep_the_bookmarked_point_through_turns(cx: &mut gpui::TestAppContext) {
        use crate::engine::{DjvuDocument, DjvuPageSize};
        use crate::layout::ViewMode;
        use crate::shell::commands::Action;
        use crate::viewport::Zoom;
        use crate::viewport::tab::tests::{linked, operated};
        use crate::workspace::navigation::Step;
        for case in ["menu", "assistant", "djvu"] {
            let (tabs, cx) = linked(cx, &format!("physical-history-{case}"));
            let (view, log, dir) = cx.read(|cx| {
                let tabs = tabs.read(cx);
                (tabs.a.clone(), tabs.log.clone(), tabs.dir.clone())
            });
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    if case == "djvu" {
                        let size = DjvuPageSize {
                            width: 600,
                            height: 800,
                            dpi: 96,
                            rotation: 0,
                        };
                        let (source, pages) = crate::viewport_djvu::Djvu::new(DjvuDocument {
                            epoch: 1,
                            page_count: 4,
                            doc_type: "single".into(),
                            pages: vec![Some(size); 4],
                        })
                        .unwrap();
                        let doc = viewer.document.as_mut().unwrap();
                        doc.source = Source::Djvu(source);
                        doc.pages = pages;
                        doc.pages_generation += 1;
                    }
                    viewer.viewport = (600., 400.);
                    viewer.view_mode = ViewMode::Facing;
                    viewer.continuous = true;
                    viewer.zoom = Zoom::Manual(10.);
                    viewer.jump(2);
                    let rect = viewer.geometry.as_ref().unwrap().page_rects[1];
                    viewer.scroll.left = rect.left + rect.width * 0.32;
                    viewer.scroll.top = rect.top + rect.height * 0.78;
                    let start = viewer.reading_point(viewer.page, false).unwrap();
                    let item = json!({"title":"Low","pageIndex":3,"pageYRatio":0.8,"items":[],
                    "originalDestination":{"kind":"XYZ","coordinates":[180,120,null]}});
                    viewer.go_to_bookmark(&rows(&[item], &BTreeSet::new())[0], cx);
                    assert_eq!(viewer.page, 4);
                    if case == "djvu" {
                        viewer.rotate(1);
                    } else {
                        if case == "menu" {
                            viewer.page_menu(Some(2), gpui::point(px(10.), px(10.)), window, cx);
                            let choice = viewer
                                .controls
                                .menu_choice(Action::RotatePagesClockwise, cx)
                                .unwrap();
                            viewer.chosen(choice, window, cx);
                        } else {
                            let input = json!({"pages":[2]});
                            let _ = viewer
                                .agent_action(
                                    "page_ops.rotate_cw_selected",
                                    input.as_object().unwrap(),
                                    false,
                                    window,
                                    cx,
                                )
                                .unwrap();
                        }
                        assert_eq!(operated(&log, "tab-a"), [json!([2])]);
                        // The linked reader is inert. Supply the changed page box
                        // that the engine returns after the dispatched quarter turn.
                        let doc = viewer.document.as_mut().unwrap();
                        doc.pages[1].rotation = 90;
                        doc.pages_generation += 1;
                    }
                    let end = viewer.reading_point(viewer.page, false).unwrap();
                    let check = |v: &Viewer, page, expected: [f64; 2]| {
                        assert_eq!(v.page, page);
                        let actual = v.reading_point(v.page, false).unwrap();
                        for (got, want) in actual.into_iter().zip(expected) {
                            assert!(
                                (got - want).abs() < 0.1,
                                "page {page}: {actual:?} vs {expected:?}"
                            );
                        }
                    };
                    viewer.navigate(Step::Back, cx);
                    check(viewer, 2, start);
                    viewer.rotate(1);
                    viewer.navigate(Step::Forward, cx);
                    check(viewer, 4, end);
                })
            });
            cx.run_until_parked();
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[gpui::test]
    #[ignore = "requires evb-engine, qpdf and the page process test directories"]
    fn qpdf_reads_the_turned_bookmarks_window_edges(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages[0].view_box = [0., 0., 300., 200.];
            doc.pages_generation += 1;
            viewer.rotation = 90;
            viewer.zoom = crate::viewport::Zoom::Manual(20.);
            viewer.jump(1);
            let sheet = viewer.geometry.as_ref().unwrap().page_rects[0];
            viewer.scroll.left = sheet.left + sheet.width * 0.4;
            viewer.scroll.top = sheet.top + sheet.height * 0.25;
            let entry = viewer.current_bookmark("Edges");
            let reopened = crate::pilot_edit::page_process_tests::saved_outline(entry);
            viewer.rotation = 0;
            viewer.jump(2);
            viewer.go_to_bookmark(&rows(&[reopened], &BTreeSet::new())[0], cx);
            let rect = viewer.geometry.as_ref().unwrap().page_rects[0];
            assert!((viewer.scroll.left - rect.left - rect.width * 0.25).abs() < 1.);
            assert!((viewer.scroll.top - rect.top - rect.height * 0.6).abs() < 1.);
        });
    }

    #[gpui::test]
    fn a_turned_bookmark_keeps_its_pdf_point_after_the_view_turns(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("turned-bookmark", Vec::new(), cx);
        cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(500.)));
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, cx| {
                viewer.zoom = crate::viewport::Zoom::Manual(6.);
                viewer.continuous = true;
                viewer.rotation = 90;
                viewer.jump(2);
                let g = viewer.geometry.as_ref().unwrap();
                let rect = g.page_rects[1];
                viewer.scroll.left = rect.left + rect.width * 0.5;
                viewer.scroll.top = rect.top + rect.height * 0.25 - g.physical_scroll_origin;
                viewer.add_bookmark_from_toolbar(window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_input("Corner");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        for (rotation, x, y) in [(0, 0.25, 0.5), (180, 0.75, 0.5), (270, 0.5, 0.75)] {
            view.update(cx, |viewer, cx| {
                viewer.rotation = rotation;
                viewer.jump(1);
                cx.notify();
            });
            cx.run_until_parked();
            press_title(0, 1, cx);
            cx.run_until_parked();
            cx.read(|cx| {
                let viewer = view.read(cx);
                let g = viewer.geometry.as_ref().unwrap();
                let rect = g.page_rects[1];
                let left = rect.left + x * rect.width - viewer.scroll.left;
                let top = rect.top + y * rect.height - g.physical_scroll_origin - viewer.scroll.top;
                assert_eq!(viewer.page, 2);
                assert!(left.abs() < 1., "{rotation}: {left}");
                assert!(top.abs() < 1., "{rotation}: {top}");
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_first_bookmark_is_typed_in_the_add_button_slot(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("first-bookmark-slot", vec![], cx);
        let slot = cx.debug_bounds("bookmark-first-slot").unwrap();
        cx.simulate_click(slot.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).is_typing_bookmark_title()));
        assert_eq!(cx.debug_bounds("bookmark-first-slot"), Some(slot));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("bookmark-first-slot"), Some(slot));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn clicked_bookmark_stays_current_through_landing(cx: &mut gpui::TestAppContext) {
        use crate::layout::ViewMode::{FacingFirstSingle, Single};
        let items = vec![
            json!({"title":"Low","pageIndex":1,"pageYRatio":0.95,"items":[]}),
            json!({"title":"Right","pageIndex":2,"pageYRatio":0.4,"items":[]}),
            json!({"title":"Last","pageIndex":3,"pageYRatio":0.95,"items":[]}),
        ];
        let (dir, view, cx) = outline_tab("bookmark-landings", items, cx);
        cx.simulate_resize(gpui::size(px(1400.), px(500.)));
        let mut current = Vec::new();
        for (mode, id) in [
            (Single, "bookmark-row-0"),
            (FacingFirstSingle, "bookmark-row-1"),
            (Single, "bookmark-row-2"),
        ] {
            view.update(cx, |viewer, cx| {
                viewer.view_mode = mode;
                viewer.continuous = true;
                viewer.zoom = crate::viewport::Zoom::FitWidth;
                viewer.jump(1);
                cx.notify();
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let mut landing = None;
            for _ in 0..2 {
                press_on(id, cx);
                for _ in 0..3 {
                    cx.update(|window, cx| window.draw(cx).clear(cx));
                }
                let scroll = cx.read(|cx| view.read(cx).scroll);
                assert!(scroll.top > 0., "{id}");
                assert_eq!(*landing.get_or_insert(scroll), scroll, "{id}");
                current.push(marked(&view, cx).unwrap_or_default());
            }
            if id == "bookmark-row-0" {
                view.update(cx, |viewer, cx| {
                    viewer.scroll_by(0., 80.);
                    cx.notify();
                });
                cx.update(|window, cx| window.draw(cx).clear(cx));
                assert_eq!(marked(&view, cx).as_deref(), Some("Right"));
            }
        }
        assert_eq!(current, ["Low", "Low", "Right", "Right", "Last", "Last"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn selecting_a_page_only_bookmark_keeps_the_current_place_once(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("bookmark-keep-place", five(), cx);
        cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(500.)));
        let before = cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                viewer.zoom = crate::viewport::Zoom::Manual(1.5);
                viewer.jump(2);
                let rect = viewer.geometry.as_ref().unwrap().page_rects[1];
                viewer.scroll.top = rect.top + rect.height * 0.45;
                viewer.scroll
            })
        });
        click(&view, "B", gpui::Modifiers::none(), cx);
        assert_eq!(cx.read(|cx| view.read(cx).scroll), before);
        view.update(cx, |viewer, _| {
            viewer.jump(3);
            viewer.jump(2);
            viewer.scroll = before;
        });
        click(&view, "B", gpui::Modifiers::none(), cx);
        assert_eq!(cx.read(|cx| view.read(cx).scroll), before);
        click(&view, "B", gpui::Modifiers::none(), cx);
        assert_ne!(cx.read(|cx| view.read(cx).scroll), before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn bookmark_captures_place_on_page_and_click_restores_place_without_changing_zoom(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = outline_tab("bookmarks-place-and-zoom", Vec::new(), cx);
        cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(500.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Zoom in on page 2 and scroll partway down page 2.
        let captured_ratio = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.zoom = crate::viewport::Zoom::Manual(1.5);
                viewer.jump(2);
                let geometry = viewer.geometry.as_ref().expect("geometry");
                let rect = geometry.page_rects[1];
                viewer.scroll.top = rect.top + rect.height * 0.45;
                let ratio = viewer.live_anchor().page_y_fraction;
                assert!(
                    (ratio - 0.45).abs() < 0.01,
                    "expected live anchor near 0.45, got {ratio}"
                );
                viewer.add_bookmark_from_toolbar(window, cx);
                ratio
            })
        });
        cx.run_until_parked();
        cx.simulate_input("Mid section");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        // Confirm the saved bookmark captured the exact page and pageYRatio.
        cx.update(|_, cx| {
            let edits = view.read(cx).edit_snapshot().expect("edits").1;
            let bookmarks = edits.metadata().bookmarks.as_ref().unwrap();
            assert_eq!(bookmarks[0]["title"], "Mid section");
            assert_eq!(bookmarks[0]["pageIndex"], 1);
            let saved_ratio = bookmarks[0]["pageYRatio"].as_f64().expect("pageYRatio");
            assert!(
                (saved_ratio - captured_ratio).abs() < 0.01,
                "expected saved pageYRatio {captured_ratio}, got {saved_ratio}"
            );
        });

        // Move away to page 4 and change zoom to a different manual zoom.
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                viewer.zoom = crate::viewport::Zoom::Manual(2.0);
                viewer.jump(4);
            });
        });
        assert_eq!(cx.read(|cx| view.read(cx).page), 4);

        // Click the bookmark: exact place on page 2 returns to the top edge, and zoom stays 2.0.
        click(&view, "Mid section", Default::default(), cx);
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.page, 2);
            assert_eq!(
                viewer.zoom,
                crate::viewport::Zoom::Manual(2.0),
                "following a bookmark must leave the reader's zoom alone"
            );
            let restored = viewer.live_anchor();
            assert_eq!(restored.page, 2);
            assert!(
                (restored.page_y_fraction - captured_ratio).abs() < 0.02,
                "expected restored page_y_fraction near {captured_ratio}, got {}",
                restored.page_y_fraction
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn removing_bookmarks_offers_undo_toast_that_restores_and_clears_on_later_edit(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = outline_tab("bookmarks-remove-toast", five(), cx);
        select_path(&view, &[1], cx);
        cx.simulate_keystrokes("delete");
        cx.run_until_parked();

        // Single deletion emits "Bookmark removed" toast with Undo.
        let removed_title = cx.read(|cx| format!("{} · B", text(cx, "bookmarks.removed")));
        let undo_label = cx.read(|cx| text(cx, "menu.undo"));
        let undo_click = cx.update(|_, cx| {
            let toasts = view.read(cx).collect_toasts("tab-1", &view, cx);
            let toast = toasts
                .into_iter()
                .find(|t| t.title.as_ref() == removed_title)
                .expect("bookmark removed toast");
            let action = toast
                .actions
                .into_iter()
                .find(|a| a.label.as_ref() == undo_label)
                .expect("Undo action on toast");
            action.on_click
        });
        cx.update(|window, cx| undo_click(window, cx));
        cx.run_until_parked();

        cx.update(|_, cx| {
            let edits = view.read(cx).edit_snapshot().expect("edits").1;
            let bookmarks = edits.metadata().bookmarks.as_ref().unwrap();
            assert_eq!(
                bookmarks[1]["title"], "B",
                "toast Undo must restore bookmark"
            );
            assert!(
                view.read(cx)
                    .collect_toasts("tab-1", &view, cx)
                    .iter()
                    .all(|t| t.title.as_ref() != removed_title),
                "toast must clear after clicking Undo"
            );
        });

        // Multi-deletion shows plural toast and restores all deleted bookmarks.
        click(&view, "B", Default::default(), cx);
        click(&view, "C", gpui::Modifiers::shift(), cx);
        cx.simulate_keystrokes("delete");
        cx.run_until_parked();
        let multi_title = cx.read(|cx| {
            cx.global::<Settings>()
                .active
                .strings
                .count("bookmarks.removedMany", 2)
        });
        let multi_undo = cx.update(|_, cx| {
            let toasts = view.read(cx).collect_toasts("tab-1", &view, cx);
            let toast = toasts
                .into_iter()
                .find(|t| t.title.as_ref() == multi_title)
                .expect("plural bookmark removed toast");
            toast.actions[0].on_click.clone()
        });
        cx.update(|window, cx| multi_undo(window, cx));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let edits = view.read(cx).edit_snapshot().expect("edits").1;
            assert_eq!(edits.metadata().bookmarks.as_ref().unwrap().len(), 4);
        });

        // A subsequent edit supersedes and hides the stale removal toast.
        select_path(&view, &[1], cx);
        cx.simulate_keystrokes("delete");
        cx.run_until_parked();
        assert!(cx.read(|cx| {
            view.read(cx)
                .collect_toasts("tab-1", &view, cx)
                .iter()
                .any(|t| t.title.as_ref() == removed_title)
        }));
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.edit_outline("rename", cx, |items| edit::rename(items, &[0], "Renamed"));
            });
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| {
            view.read(cx)
                .collect_toasts("tab-1", &view, cx)
                .iter()
                .all(|t| t.title.as_ref() != removed_title)
        }));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn drag_handle_and_current_bookmark_meet_contrast_and_soft_blue_rules() {
        fn luminance(color: u32) -> f32 {
            let [r, g, b, _] = color.to_be_bytes();
            let [r, g, b] = [r, g, b].map(|v| {
                let c = f32::from(v) / 255.0;
                if c <= 0.04045 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        }
        fn contrast_ratio(a: u32, b: u32) -> f32 {
            let (la, lb) = (luminance(a) + 0.05, luminance(b) + 0.05);
            la.max(lb) / la.min(lb)
        }

        for dark in [false, true] {
            let tokens = crate::ui::contrast::palette(dark);
            let grip = drag_grip_color(dark);
            let (current_bg, current_hover) = (tokens.state_bar_on, tokens.state_bar_on_hover);
            // Current bookmark fill is soft blue (blue channel > red channel).
            let [r, _, b, _] = current_bg.to_be_bytes();
            assert!(
                b > r,
                "current bookmark fill must be soft blue (dark={dark}), got {current_bg:#010x}"
            );
            // Primary ink on current soft blue reaches AA text contrast (>= 4.5).
            assert!(
                contrast_ratio(tokens.primary, current_bg) >= 4.5,
                "primary ink on current_bg below 4.5 (dark={dark})"
            );
            assert!(
                contrast_ratio(tokens.primary, current_hover) >= 4.5,
                "primary ink on current_hover below 4.5 (dark={dark})"
            );
            // Drag handle reaches >= 3.0 on every bookmark row surface.
            for (name, bg) in [
                ("toolbar_bg", tokens.toolbar_bg),
                ("hover", tokens.state_bar_hover),
                ("current_bg", current_bg),
                ("current_hover", current_hover),
                ("pressed", tokens.state_bar_pressed),
            ] {
                let ratio = contrast_ratio(grip, bg);
                assert!(
                    ratio >= 3.0,
                    "drag handle contrast on {name} (dark={dark}) must be >= 3.0, got {ratio:.2}"
                );
            }
        }
    }

    #[gpui::test]
    fn bookmark_actions_keyboard_opens_menu_at_button_without_navigating_or_leaking_keys(
        cx: &mut gpui::TestAppContext,
    ) {
        let items = vec![
            json!({"title": "B0", "pageIndex": 0, "items": []}),
            json!({"title": "B1", "pageIndex": 0, "items": []}),
            json!({"title": "B2", "pageIndex": 1, "items": []}),
            json!({"title": "B3", "pageIndex": 1, "items": []}),
            json!({"title": "B4", "pageIndex": 2, "items": []}),
            json!({
                "title": "B5",
                "pageIndex": 3,
                "items": []
            }),
            json!({
                "title": "External",
                "pageIndex": null,
                "items": [],
                "originalAction": {"dict": [
                    ["S", {"name": "URI"}],
                    ["URI", {"literal": "https://example.org".as_bytes().to_vec()}]
                ]}
            }),
        ];
        let (dir, view, cx) = outline_tab("bookmarks-actions-kbd", items, cx);
        cx.simulate_resize(gpui::size(px(1400.), px(900.)));
        let focus_outline = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                let focus = view
                    .read(cx)
                    .tab
                    .sidebar
                    .as_ref()
                    .expect("sidebar")
                    .focuses
                    .outline
                    .clone();
                window.focus(&focus, cx);
                window.draw(cx).clear(cx);
            });
            cx.run_until_parked();
        };

        let tab_next = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                window.focus_next(cx);
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let outline = &view.read(cx).tab.sidebar.as_ref().unwrap().focuses.outline;
                assert!(!outline.is_focused(window));
                assert!(outline.contains_focused(window, cx));
            });
        };
        let activate_key = |cx: &mut gpui::VisualTestContext, key: &str| {
            let keystroke = cx.update(|_, cx| {
                gpui::Keystroke::parse_with_os(key, cx.platform_info().os).unwrap()
            });
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
            cx.run_until_parked();
        };

        // 1. With cursor == None on page 4, Tab lands directly on the current row's `⋯` (row 5),
        // not a duplicate tab stop on row 0, and opens the menu anchored to row 5's button.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.jump(4);
                viewer.outline().expect("outline").selection = Selection::default();
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        focus_outline(cx);
        tab_next(cx);

        let row0_btn = cx
            .debug_bounds("bookmark-actions-0")
            .expect("row 0 actions button");
        let row5_btn = cx
            .debug_bounds("bookmark-actions-5")
            .expect("row 5 actions button");
        assert!(
            row5_btn.origin.y > row0_btn.bottom() + px(120.),
            "row 5 button must sit well below row 0"
        );
        activate_key(cx, "enter");
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let menu_bounds = cx
            .debug_bounds("menu-rich-panel")
            .expect("keyboard Enter on actions button must open menu");
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(viewer.controls.menu_open(cx));
            let choices = viewer.controls.choices(cx);
            assert!(
                choices.contains(&"bookmark-move-up") && choices.contains(&"bookmark-move-down"),
                "Tab with cursor=None must land on current row 5 (middle item), not row 0: {choices:?}"
            );
            let header_anchor = viewer.bookmark_keyboard_anchor(window);
            assert!(
                menu_bounds.origin.y > header_anchor.y + px(80.),
                "keyboard-opened menu ({:?}) must anchor near row 5 button ({:?}), not near header ({:?})",
                menu_bounds,
                row5_btn,
                header_anchor
            );
            assert!(
                (f32::from(menu_bounds.origin.x) - f32::from(row5_btn.origin.x)).abs() < 260.0,
                "menu x ({:?}) should stay near actions button ({:?})",
                menu_bounds,
                row5_btn
            );
        });

        // 2. While focused on row 5's `⋯` from page 1, Delete/F2 do not leak to `outline_key`,
        // and Enter / Space open the menu without jumping to row 5's page (page 4).
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.jump(1);
                viewer.outline().expect("outline").selection = Selection::single(Some(vec![5]));
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        focus_outline(cx);
        tab_next(cx);

        cx.simulate_keystrokes("delete");
        cx.simulate_keystrokes("f2");
        cx.run_until_parked();
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            let count = viewer
                .edit_snapshot()
                .expect("edits")
                .1
                .metadata()
                .bookmarks
                .as_ref()
                .expect("bookmarks")
                .len();
            assert_eq!(count, 7, "Delete on focused actions button must not delete");
            assert!(
                !viewer.is_typing_bookmark_title(),
                "F2 on focused actions button must not start rename"
            );
        });

        for key in ["enter", "space"] {
            activate_key(cx, key);
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.update(|_, cx| {
                let viewer = view.read(cx);
                assert!(
                    viewer.controls.menu_open(cx),
                    "{key} on focused actions button must open menu"
                );
                assert_eq!(
                    viewer.page, 1,
                    "{key} on focused actions button must not run go_to_bookmark"
                );
            });
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            focus_outline(cx);
            tab_next(cx);
        }

        // 3. On an external-URI bookmark, Enter on its `⋯` button opens the menu without
        // launching the external URL.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.outline().expect("outline").selection = Selection::single(Some(vec![6]));
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        focus_outline(cx);
        tab_next(cx);
        activate_key(cx, "enter");
        assert_eq!(
            cx.opened_url(),
            None,
            "Enter on URI bookmark's actions button must not open external URL"
        );
        assert!(cx.read(|cx| view.read(cx).controls.menu_open(cx)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn pending_new_bookmark_skipped_or_failed_commit_never_targets_wrong_bookmark(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::EntityInputHandler as _;

        let items = vec![
            json!({"title": "Alpha", "pageIndex": 1, "items": [
                {"title": "Alpha.1", "pageIndex": 1, "items": []}
            ]}),
            json!({"title": "Beta", "pageIndex": 2, "items": [
                {"title": "Beta.1", "pageIndex": 2, "items": []}
            ]}),
            json!({"title": "Gamma", "pageIndex": 3, "items": []}),
        ];
        let (dir, view, cx) = outline_tab("bookmarks-pending-target", items, cx);

        // Collapse both Alpha and Beta in TopLevelOnly so rows are [Alpha, Beta, Gamma].
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_display_mode(DisplayMode::TopLevelOnly, cx);
                let _ = viewer.sync_outline();
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        let open_pending_above_alpha = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.finish_rename(false, window, cx);
                    viewer.editor.set_busy_for_test(false);
                    viewer.start_new_bookmark(NewBookmarkPlacement::Before(vec![0]), window, cx);
                    let _ = viewer.sync_outline();
                });
                window.draw(cx).clear(cx);
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };

        let click_with_redraw = |pos: Point<Pixels>, cx: &mut gpui::VisualTestContext| {
            cx.simulate_mouse_down(pos, MouseButton::Left, gpui::Modifiers::none());
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.simulate_mouse_up(pos, MouseButton::Left, gpui::Modifiers::none());
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };

        // --- A. IME composition skips commit: clicking Alpha (shifted to index 1) must never
        // act on Beta (cache.tree[1]). ---
        open_pending_above_alpha(cx);
        cx.update(|window, cx| {
            let field = view
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .outline
                .rename
                .as_ref()
                .expect("pending new")
                .field
                .clone();
            field.update(cx, |f, cx| {
                f.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                assert!(f.is_composing());
            });
            window.draw(cx).clear(cx);
        });

        let alpha_row = cx.debug_bounds("bookmark-row-1").expect("alpha row");
        let alpha_toggle = cx.debug_bounds("bookmark-toggle-1").expect("alpha toggle");
        let alpha_actions = cx
            .debug_bounds("bookmark-actions-1")
            .expect("alpha actions");

        // Right-click Alpha while composing -> menu must stay closed.
        cx.simulate_mouse_down(
            alpha_row.center(),
            MouseButton::Right,
            gpui::Modifiers::none(),
        );
        cx.run_until_parked();
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert!(
                !viewer.controls.menu_open(cx),
                "right-click during IME composition must not open menu on Beta"
            );
            assert!(viewer.has_pending_new_bookmark());
        });

        // Click Alpha's `⋯` while composing -> menu must stay closed.
        click_with_redraw(alpha_actions.center(), cx);
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert!(
                !viewer.controls.menu_open(cx),
                "actions click during IME composition must not open menu on Beta"
            );
            assert!(viewer.has_pending_new_bookmark());
        });

        // Click Alpha's chevron while composing -> Beta must stay collapsed.
        click_with_redraw(alpha_toggle.center(), cx);
        cx.update(|_, cx| {
            let outline = &view.read(cx).tab.sidebar.as_ref().unwrap().outline;
            assert!(
                outline.collapsed.contains(&vec![2]),
                "chevron click during IME composition must not expand Beta"
            );
            assert!(view.read(cx).has_pending_new_bookmark());
        });

        // Left-click Alpha row while composing -> must not jump to Beta's page (page 3).
        click_with_redraw(alpha_row.center(), cx);
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert_eq!(
                viewer.page, 1,
                "row click during IME composition must not navigate to Beta's page"
            );
            assert!(viewer.has_pending_new_bookmark());
        });

        // Dismiss composing pending bookmark cleanly before testing failed commits.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.finish_rename(false, window, cx));
        });
        cx.run_until_parked();

        // --- B. Failed commit (`editor.busy()`): even with a frame redraw between MouseDown and
        // MouseUp, the draft stays in place and none of right-click, `⋯`,
        // chevron, row click, or right-clicking the pending row itself may target Beta or Alpha. ---
        // B1. Right-click on Alpha (index 1).
        open_pending_above_alpha(cx);
        let alpha_row = cx.debug_bounds("bookmark-row-1").expect("alpha row");
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| viewer.editor.set_busy_for_test(true));
        });
        cx.simulate_mouse_down(
            alpha_row.center(),
            MouseButton::Right,
            gpui::Modifiers::none(),
        );
        cx.run_until_parked();
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert!(
                !viewer.controls.menu_open(cx),
                "failed commit on right-click must not open menu on Beta"
            );
            assert!(viewer.has_pending_new_bookmark());
            assert_eq!(
                viewer.selected_bookmark(),
                Some(vec![0]),
                "cursor stays on the draft"
            );
        });

        // B2. Click Alpha's `⋯` (index 1) with redraw between MouseDown and MouseUp.
        open_pending_above_alpha(cx);
        let alpha_actions = cx
            .debug_bounds("bookmark-actions-1")
            .expect("alpha actions");
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| viewer.editor.set_busy_for_test(true));
        });
        click_with_redraw(alpha_actions.center(), cx);
        cx.update(|_, cx| {
            assert!(
                !view.read(cx).controls.menu_open(cx),
                "failed commit on actions click must not open menu on Beta after redraw"
            );
        });

        // B3. Click Alpha's chevron (index 1) with redraw between MouseDown and MouseUp.
        open_pending_above_alpha(cx);
        let alpha_toggle = cx.debug_bounds("bookmark-toggle-1").expect("alpha toggle");
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| viewer.editor.set_busy_for_test(true));
        });
        click_with_redraw(alpha_toggle.center(), cx);
        cx.update(|_, cx| {
            let outline = &view.read(cx).tab.sidebar.as_ref().unwrap().outline;
            assert!(
                outline.collapsed.contains(&vec![1]) && outline.collapsed.contains(&vec![2]),
                "failed commit on chevron click must not expand Alpha or Beta"
            );
        });

        // B4. Left-click Alpha's row (index 1) with redraw between MouseDown and MouseUp.
        open_pending_above_alpha(cx);
        let alpha_row = cx.debug_bounds("bookmark-row-1").expect("alpha row");
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| viewer.editor.set_busy_for_test(true));
        });
        click_with_redraw(alpha_row.center(), cx);
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert_eq!(
                viewer.page, 1,
                "failed commit on row click must not navigate to Beta's page"
            );
            assert!(viewer.tab.sidebar.as_ref().unwrap().outline.drag.is_none());
        });

        // B5. Right-click pending new row itself (index 0) when commit fails -> must not open
        // menu on Alpha (cache.tree[0]).
        open_pending_above_alpha(cx);
        let pending_row = cx.debug_bounds("bookmark-row-0").expect("pending row");
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| viewer.editor.set_busy_for_test(true));
        });
        cx.simulate_mouse_down(
            pending_row.center(),
            MouseButton::Right,
            gpui::Modifiers::none(),
        );
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(
                !view.read(cx).controls.menu_open(cx),
                "failed commit on pending row must not open menu on Alpha"
            );
        });

        // --- C. Normal commit succeeds: clicking Alpha's `⋯` commits the new bookmark AND opens
        // the menu targeting Alpha (not Beta). ---
        open_pending_above_alpha(cx);
        cx.update(|window, cx| {
            let field = view
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .outline
                .rename
                .as_ref()
                .expect("pending new")
                .field
                .clone();
            field.update(cx, |f, cx| {
                f.replace_text_in_range(None, "New Top", window, cx);
            });
            window.draw(cx).clear(cx);
        });
        let alpha_actions = cx
            .debug_bounds("bookmark-actions-1")
            .expect("alpha actions");
        click_with_redraw(alpha_actions.center(), cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert!(
                    viewer.controls.menu_open(cx),
                    "successful commit must open menu on Alpha"
                );
                let bold = viewer
                    .controls
                    .choice("bookmark-toggle-bold", cx)
                    .expect("toggle bold choice");
                viewer.chosen(bold, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let bookmarks = view
                .read(cx)
                .edit_snapshot()
                .expect("edits")
                .1
                .metadata()
                .bookmarks
                .clone()
                .expect("bookmarks");
            assert_eq!(bookmarks.len(), 4);
            assert_eq!(bookmarks[0]["title"], "New Top");
            assert_eq!(bookmarks[1]["title"], "Alpha");
            assert_eq!(
                bookmarks[1]["bold"], true,
                "menu opened from Alpha's actions button must style Alpha"
            );
            assert_ne!(
                bookmarks[2]["bold"], true,
                "Beta must not be styled when Alpha's actions button was clicked"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_identical_sibling_inserted_during_a_press_cannot_take_the_click(
        cx: &mut gpui::TestAppContext,
    ) {
        let alpha = json!({"title": "Alpha", "pageIndex": 1, "items": []});
        let (dir, view, cx) = outline_tab("bookmarks-held-click", vec![alpha.clone()], cx);
        let shared = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.start_new_bookmark(NewBookmarkPlacement::Before(vec![0]), window, cx);
            });
            window.draw(cx).clear(cx);
            view.read(cx).shared().expect("shared").clone()
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let button = cx.debug_bounds("bookmark-actions-1").unwrap().center();
        cx.simulate_mouse_down(button, MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|_, cx| {
            shared.update(cx, |shared, cx| {
                let edits = shared.edits.as_mut().unwrap();
                let mut next = edits.metadata().clone();
                let items = next.bookmarks.as_mut().unwrap();
                assert_eq!(items.len(), 2, "press commits the preview");
                items.insert(1, alpha);
                edits.set_metadata(next).unwrap();
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_up(button, MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(!cx.read(|cx| view.read(cx).controls.menu_open(cx)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn external_edit_in_top_level_only_keeps_pending_child_parent_expanded(
        cx: &mut gpui::TestAppContext,
    ) {
        let items = vec![json!({"title": "Chapter 1", "pageIndex": 0, "items": []})];
        let (dir, view, cx) = outline_tab("bookmarks-toplevel-ext", items, cx);
        let shared = cx.update(|_, cx| view.read(cx).shared().expect("shared").clone());

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_display_mode(DisplayMode::TopLevelOnly, cx);
                viewer.start_new_bookmark(NewBookmarkPlacement::Child(vec![0]), window, cx);
                let (shown, _, _) = viewer.sync_outline().expect("outline");
                assert!(shown.iter().any(|r| r.path == vec![0, 0]));
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        // Simulate an external edit (linked view / agent) inserting "Preface" before "Chapter 1",
        // which remains a leaf in committed metadata.
        cx.update(|_, cx| {
            shared.update(cx, |shared, cx| {
                let edits = shared.edits.as_mut().expect("edits");
                let mut next = edits.metadata().clone();
                next.bookmarks = Some(vec![
                    json!({"title": "Preface", "pageIndex": 0, "items": []}),
                    json!({"title": "Chapter 1", "pageIndex": 0, "items": []}),
                ]);
                edits.set_metadata(next).expect("set metadata");
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, _| {
                let (shown, _, _) = viewer.sync_outline().expect("outline");
                let outline = &viewer.tab.sidebar.as_ref().unwrap().outline;
                assert_eq!(
                    outline.rename.as_ref().map(|r| &r.path),
                    Some(&vec![1, 0]),
                    "pending child must relocate under shifted Chapter 1"
                );
                assert!(
                    !outline.collapsed.contains(&vec![1]),
                    "leaf parent of pending child must stay expanded in TopLevelOnly"
                );
                assert!(
                    shown.iter().any(|r| r.path == vec![1, 0]),
                    "pending child row must remain visible and mounted"
                );
            });
            window.draw(cx).clear(cx);
        });

        // Escape must dismiss the visible inline editor cleanly.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert!(
                !viewer.is_typing_bookmark_title(),
                "Escape must dismiss the relocated pending child editor"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn bookmark_captures_vertical_place_on_right_page_in_facing_mode(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = outline_tab("bookmarks-facing-ratio", Vec::new(), cx);
        cx.simulate_resize(gpui::size(px(1400.), px(500.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let expected_ratio = 0.45_f64;

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.view_mode = crate::layout::ViewMode::FacingFirstSingle;
                viewer.zoom = crate::viewport::Zoom::FitWidth;
                viewer.jump(3);
                let geometry = viewer.layout(viewer.viewport, viewer.scale_factor);
                let geom_page = viewer.geometry_page(3);
                let rect = geometry.page_rects[geom_page - 1];
                viewer.scroll.top = rect.top + rect.height * expected_ratio;
                viewer.geometry = Some(geometry);
                // Sanity check: live_anchor() breaks equal-height spread ties in favor of left
                // page 2, confirming this test covers the right-hand page regression.
                assert_eq!(viewer.page, 3);
                assert_eq!(viewer.live_anchor().page, 2);
                viewer.add_bookmark_from_toolbar(window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        cx.update(|_, cx| {
            let bookmarks = view
                .read(cx)
                .edit_snapshot()
                .expect("edits")
                .1
                .metadata()
                .bookmarks
                .clone()
                .expect("bookmarks");
            assert_eq!(bookmarks.len(), 1);
            assert_eq!(bookmarks[0]["pageIndex"], 2);
            let ratio = bookmarks[0]["pageYRatio"]
                .as_f64()
                .expect("right-hand page in Facing mode must record pageYRatio");
            assert!(
                (ratio - expected_ratio).abs() < 0.02,
                "expected pageYRatio near {expected_ratio}, got {ratio}"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn add_child_is_disabled_and_refused_at_max_bookmark_depth(cx: &mut gpui::TestAppContext) {
        let mut chain = new_entry("Leaf64", 0);
        for level in (1..MAX_BOOKMARK_DEPTH).rev() {
            chain = json!({"title": format!("L{level}"), "pageIndex": 0, "items": [chain]});
        }
        let mut tree = vec![chain.clone()];
        let depth63 = vec![0; MAX_BOOKMARK_DEPTH - 1];
        let depth64 = vec![0; MAX_BOOKMARK_DEPTH];
        assert!(edit::can_add_child(&depth63));
        assert!(!edit::can_add_child(&depth64));
        assert!(edit::add_child(&mut tree, &depth64, new_entry("TooDeep", 0)).is_none());

        let (dir, view, cx) = outline_tab("bookmarks-max-depth", vec![chain], cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let state63 = viewer.bookmark_menu_state(&depth63).expect("depth 63");
                assert!(state63.can_add_child);
                let state64 = viewer.bookmark_menu_state(&depth64).expect("depth 64");
                assert!(!state64.can_add_child);

                viewer.bookmark_context_menu(depth63.clone(), point(px(60.), px(120.)), window, cx);
                assert!(
                    viewer.controls.choices(cx).contains(&"bookmark-add-child"),
                    "Add child must remain enabled at depth 63"
                );
                viewer.bookmark_context_menu(depth64.clone(), point(px(60.), px(120.)), window, cx);
                assert!(
                    !viewer.controls.choices(cx).contains(&"bookmark-add-child"),
                    "Add child must be disabled at MAX_BOOKMARK_DEPTH (64)"
                );

                let id64 = viewer.bookmark_identity(&depth64).expect("depth 64 id");
                viewer.apply_bookmark_choice(
                    id64,
                    crate::viewport::context_menu::BookmarkChoice::AddChild,
                    window,
                    cx,
                );
                assert!(
                    !viewer.is_typing_bookmark_title(),
                    "Add child at depth 64 must not open an inline editor"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }
    #[gpui::test]
    fn draft_survives_busy_commit_and_retries(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("outline-retry", five(), cx);
        select_path(&view, &[1], cx);
        for new in [false, true] {
            cx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    if new {
                        v.start_new_bookmark(NewBookmarkPlacement::Child(vec![0]), window, cx);
                    } else {
                        v.start_rename(window, cx);
                    }
                })
            });
            cx.run_until_parked();
            cx.simulate_input("Keep this");
            cx.update(|_, cx| view.update(cx, |v, _| v.editor.set_busy_for_test(true)));
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            cx.update(|_, cx| {
                view.update(cx, |v, cx| {
                    let draft = v.outline().unwrap().rename.as_ref().expect("draft lost");
                    assert_eq!(draft.field.read(cx).text(), "Keep this");
                    v.editor.set_busy_for_test(false);
                })
            });
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            cx.read(|cx| {
                let v = view.read(cx);
                assert!(!v.is_typing_bookmark_title());
                let edits = v.edit_snapshot().unwrap().1;
                let tree = edits.metadata().bookmarks.as_ref().unwrap();
                let item = if new { &tree[0]["items"][1] } else { &tree[1] };
                assert_eq!(item["title"], "Keep this");
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn draft_survives_parent_loss_until_another_parent_is_chosen(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("outline-reparent", five(), cx);
        let shared = cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.start_new_bookmark(NewBookmarkPlacement::Child(vec![0]), window, cx);
                v.shared().unwrap().clone()
            })
        });
        cx.run_until_parked();
        cx.simulate_input("Retained");
        cx.update(|_, cx| {
            shared.update(cx, |s, cx| {
                let edits = s.edits.as_mut().unwrap();
                let mut next = edits.metadata().clone();
                next.bookmarks.as_mut().unwrap().remove(0);
                edits.set_metadata(next).unwrap();
                cx.notify();
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("bookmark-choose-parent").is_some());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| shared
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .metadata()
                .bookmarks
                .as_ref()
                .unwrap()
                .len()),
            3
        );
        let row = cx.debug_bounds("bookmark-row-1").unwrap().center();
        cx.simulate_mouse_down(row, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_up(row, MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.read(|cx| {
            let tree = shared
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .metadata()
                .bookmarks
                .as_ref()
                .unwrap();
            assert_eq!(tree[1]["title"], "C");
            assert_eq!(tree[1]["items"][0]["title"], "Retained");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn removal_undo_checks_shared_history_before_projection_refresh(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("outline-live-undo", five(), cx);
        let shared = cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.remove_bookmarks(&[vec![1]], cx);
                v.shared().unwrap().clone()
            })
        });
        cx.run_until_parked();
        let undo = cx.read(|cx| {
            view.read(cx)
                .bookmark_toast("tab", &view, cx)
                .unwrap()
                .actions[0]
                .on_click
                .clone()
        });
        cx.update(|window, cx| {
            shared.update(cx, |s, cx| {
                let edits = s.edits.as_mut().unwrap();
                let mut next = edits.metadata().clone();
                next.bookmarks.as_mut().unwrap()[0]["title"] = json!("Other pane");
                edits.set_metadata(next).unwrap();
                cx.notify();
            });
            undo(window, cx);
            let tree = shared
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .metadata()
                .bookmarks
                .as_ref()
                .unwrap();
            assert_eq!(tree[0]["title"], "Other pane");
            assert_eq!(tree.len(), 3);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn removal_undo_stays_available_while_busy(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("outline-busy-undo", five(), cx);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.remove_bookmarks(&[vec![1]], cx);
                v.editor.set_busy_for_test(true);
            });
            let undo = view
                .read(cx)
                .bookmark_toast("tab", &view, cx)
                .unwrap()
                .actions[0]
                .on_click
                .clone();
            undo(window, cx);
            assert!(view.read(cx).bookmark_toast("tab", &view, cx).is_some());
            view.update(cx, |v, _| v.editor.set_busy_for_test(false));
            undo(window, cx);
            assert_eq!(
                view.read(cx)
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .metadata()
                    .bookmarks
                    .as_ref()
                    .unwrap()
                    .len(),
                4
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn identical_menu_target_cannot_follow_an_ordinal_across_a_move(cx: &mut gpui::TestAppContext) {
        let twin = json!({"title":"Same","pageIndex":0,"items":[]});
        let items = vec![
            json!({"title":"A","items":[twin]}),
            json!({"title":"B","items":[twin]}),
        ];
        let (dir, view, cx) = outline_tab("outline-twins", items, cx);
        let (shared, remove) = cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.bookmark_context_menu(vec![0, 0], point(px(60.), px(120.)), window, cx);
                (
                    v.shared().unwrap().clone(),
                    v.controls.choice("bookmark-remove", cx).unwrap(),
                )
            })
        });
        cx.update(|_, cx| {
            shared.update(cx, |s, cx| {
                let edits = s.edits.as_mut().unwrap();
                let mut next = edits.metadata().clone();
                let items = next.bookmarks.as_mut().unwrap();
                items[0]["items"] = json!([]);
                items[1]["items"] = json!([twin, twin]);
                edits.set_metadata(next).unwrap();
                cx.notify();
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            !cx.read(|cx| view.read(cx).controls.menu_open(cx)),
            "ambiguous menu must close"
        );
        cx.update(|window, cx| view.update(cx, |v, cx| v.chosen(remove, window, cx)));
        cx.run_until_parked();
        cx.read(|cx| {
            let tree = shared
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .metadata()
                .bookmarks
                .as_ref()
                .unwrap();
            assert_eq!(tree[1]["items"], json!([twin, twin]));
            assert!(!view.read(cx).controls.menu_open(cx));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ordinary_press_cannot_open_a_shifted_siblings_menu(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("outline-held-ordinary", five(), cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let button = cx.debug_bounds("bookmark-actions-2").unwrap().center();
        cx.simulate_mouse_down(button, MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|_, cx| {
            let shared = view.read(cx).shared().unwrap().clone();
            shared.update(cx, |s, cx| {
                let edits = s.edits.as_mut().unwrap();
                let mut next = edits.metadata().clone();
                next.bookmarks
                    .as_mut()
                    .unwrap()
                    .insert(0, new_entry("Inserted", 0));
                edits.set_metadata(next).unwrap();
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_up(button, MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(!cx.read(|cx| view.read(cx).controls.menu_open(cx)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn draft_survives_missing_history_and_metadata_refusal(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler as _;
        let mut chain = new_entry("Leaf", 0);
        for _ in 0..MAX_BOOKMARK_DEPTH {
            chain = json!({"title":"Parent","items":[chain]});
        }
        let (dir, view, cx) = outline_tab("outline-refused", vec![chain], cx);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_display_mode(DisplayMode::TopLevelOnly, cx);
                v.start_new_bookmark(NewBookmarkPlacement::After(None), window, cx);
                let field = v.outline().unwrap().rename.as_ref().unwrap().field.clone();
                field.update(cx, |f, cx| {
                    f.replace_text_in_range(None, "Not saved yet", window, cx)
                });
                let edits = v.document.as_mut().unwrap().edits.take();
                v.commit_rename_on_leave(window, cx);
                v.document.as_mut().unwrap().edits = edits;
                assert!(
                    v.is_typing_bookmark_title(),
                    "missing history must keep the draft"
                );
                v.finish_rename(true, window, cx);
                assert_eq!(
                    v.outline()
                        .unwrap()
                        .rename
                        .as_ref()
                        .expect("depth refusal must keep the draft")
                        .field
                        .read(cx)
                        .text(),
                    "Not saved yet"
                );
                v.finish_rename(false, window, cx);
                assert!(!v.is_typing_bookmark_title());
                assert!(!v.edit_snapshot().unwrap().1.can_undo());
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn removal_undo_checks_that_the_offer_is_still_active(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = outline_tab("outline-dismissed", five(), cx);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.remove_bookmarks(&[vec![1]], cx));
            let toast = view.read(cx).bookmark_toast("tab", &view, cx).unwrap();
            let undo = toast.actions[0].on_click.clone();
            view.update(cx, |v, cx| {
                let seq = v
                    .outline()
                    .unwrap()
                    .bookmark_edit_toast
                    .as_ref()
                    .unwrap()
                    .seq;
                v.clear_bookmark_edit_toast(seq, cx);
            });
            undo(window, cx);
            assert_eq!(
                view.read(cx)
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .metadata()
                    .bookmarks
                    .as_ref()
                    .unwrap()
                    .len(),
                3
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn bookmark_actions_button_uses_row_control_states_without_hover_border(
        cx: &mut gpui::TestAppContext,
    ) {
        let items = vec![
            json!({"title": "Alpha", "pageIndex": 0, "items": []}),
            json!({"title": "Beta", "pageIndex": 1, "items": []}),
        ];
        let (dir, _view, cx) = outline_tab("bookmark-actions-hover", items, cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let bounds = cx.debug_bounds("bookmark-actions-0").unwrap();
        let theme = cx.read(|cx| Theme::new(cx.global::<Settings>().active.dark));

        cx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let scaled = bounds.scale(window.scale_factor());
            let quad = window
                .painted_quads()
                .into_iter()
                .find(|q| q.bounds == scaled && q.background.as_solid() == Some(theme.row.hover))
                .expect("hovered bookmark actions button must paint theme.row.hover");
            assert_eq!(
                quad.border_color.a, 0.0,
                "hovered bookmark actions button must not paint a manual hover border"
            );
        });

        let _ = std::fs::remove_dir_all(dir);
    }
}
