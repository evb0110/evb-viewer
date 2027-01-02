//! A reader as one tab of a window (M14): how it starts (a seed), what it keeps when it moves, is
//! linked or comes back after a crash (its view), its document shared with linked views, its Back and
//! Forward history, and its sidebar.
//!
//! The sidebar (A26) holds the search query. Without one it lists the pages as thumbnails (M15);
//! with one it shows the search results (M16, `find.rs`). Hiding it keeps the query, the results,
//! the selected page and the reading position; only the page area's width changes, and the layout
//! holds its anchor through that as through any resize.
use super::{Document, Error, Opened, PilotEdit, Status, Viewer, Zoom};
use crate::ui::ControlStates as _;
use crate::{
    bounded_json::shown,
    field::{self, Field},
    history::pages::PageMap,
    jobs::files,
    layout::{Anchor, ViewMode},
    ledger::Tier,
    pilot_edit::{NoteDraft, combine::FileLoss},
    shell::{
        commands::{Action, Origin},
        settings::{PreferenceEdit, SIDEBAR_WIDTH_MAX, SIDEBAR_WIDTH_MIN, Settings},
        theme::{KeyboardControl, Theme},
    },
    ui::{self, tokens},
    workspace::{
        checkpoint::{ScanCheckpoint, TabState},
        close::{Changes, Scope},
        document::{self, SharedDocument},
        navigation::{self, Distance, History, Step},
        recent::{ReadingMode, ReadingView},
        session,
    },
};
use evb_ui::Look;
use gpui::{
    AnyElement, AppContext, Axis, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, IntoElement, KeyDownEvent, ParentElement, Pixels, Role, Styled,
    Subscription, Task, Window, div, prelude::*, px,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

/// Stable's sidebar dock threshold (`WorkspaceDocumentSidebar.vue` / C6):
/// below 548 px the sidebar opens as an overlay with a scrim backdrop; at
/// 548 px and above it docks beside the document canvas.
pub const SIDEBAR_DOCK_THRESHOLD: f32 = 548.0;
/// Minimum horizontal space kept for the document canvas beside a docked
/// sidebar (`PDF_SIDEBAR_MIN_VIEWER_WIDTH` in Stable).
pub const SIDEBAR_MIN_DOCUMENT_WIDTH: f32 = 320.0;
/// Holds a sidebar panel's heading, a piece of its list and the part below the list.
const SIDEBAR_PANEL_MIN_HEIGHT: f32 = 220.0;
/// Below this pane height the open Number Pages form has no room for its own scrolling fields.
const NUMBERING_PANE_MIN_HEIGHT: f32 = 330.0;
/// Holds the heading and the whole Number Pages form.
const NUMBERING_PANEL_HEIGHT: f32 = 620.0;

/// The width `columns` of halves side by side need beyond the first one's.
fn more_columns(columns: usize) -> f32 {
    columns.saturating_sub(1) as f32 * (SIDEBAR_MIN_DOCUMENT_WIDTH + ui::Sash::GAP)
}

/// Whether a window body of `width` pixels with `columns` of halves side by side shows the sidebar
/// as an overlay instead of docking it beside them.
pub fn sidebar_is_overlay(width: f32, columns: usize) -> bool {
    width < SIDEBAR_DOCK_THRESHOLD + more_columns(columns)
}

/// Whether the sidebar and the Assistant of a window are open. All its tabs hold the same answer.
#[derive(Clone, Default)]
pub(crate) struct Sides {
    sidebar: Rc<Cell<bool>>,
    assistant: Rc<Cell<bool>>,
    sash: SashKey,
}

impl Sides {
    pub(crate) fn sidebar_open(&self) -> bool {
        self.sidebar.get()
    }

    pub(crate) fn assistant_open(&self) -> bool {
        self.assistant.get()
    }

    pub(crate) fn open_assistant(&self, open: bool) {
        self.assistant.set(open);
    }

    /// For a window being built, before anything shows them.
    pub(crate) fn start(&self, sidebar: bool, assistant: bool) {
        self.sidebar.set(sidebar);
        self.assistant.set(assistant);
    }
}

/// How the sidebar stands in its window in this frame.
#[derive(Clone, Copy)]
pub(crate) struct SidebarPlace {
    pub width: Pixels,
    /// How wide its edge can be dragged.
    limit: f32,
    height: Pixels,
    pub overlay: bool,
}

impl SidebarPlace {
    /// The width it takes from the halves beside it, its edge included.
    pub(crate) fn taken(&self, window: &Window) -> Pixels {
        if self.overlay {
            return px(0.0);
        }
        self.width + window.pixel_snap(px(ui::Sash::GAP))
    }
}

/// One explicitly linked checkpoint document. Only the
/// first successful reader supplies its owner. No reader or document is kept alive here.
#[derive(Default)]
pub(crate) struct RestoreGroup {
    owner: RefCell<Option<gpui::WeakEntity<SharedDocument>>>,
    pending: RefCell<Vec<gpui::WeakEntity<Viewer>>>,
}

/// How a tab starts.
#[derive(Default)]
pub struct TabSeed {
    pub(crate) picture_open: Option<Rc<session::PictureGroup>>,
    pub tab_id: Option<String>,
    /// A document an activation already opened.
    pub initial: Option<Result<Opened, Error>>,
    /// A file to open.
    pub path: Option<PathBuf>,
    /// Open the on-disk bytes independently of any pending edits.
    pub from_disk: bool,
    pub(crate) restore_group: Option<Rc<RestoreGroup>>,
    /// The document this view joins: a linked view, a moved tab, a recovered document.
    pub shared: Option<Entity<SharedDocument>>,
    /// The generation of the shared document whose pages the rest of this seed names, when it was
    /// taken from a view. The document can move on before the new view joins it.
    pub generation: Option<u64>,
    pub view: Option<ViewState>,
    pub(crate) history: History,
    pub notes: Vec<NoteDraft>,
    pub(crate) note_fields: Vec<Entity<Field>>,
    /// A clean hidden restore may defer opening this checkpoint on the constrained tier.
    pub cold_checkpoint: Option<TabState>,
    /// Cloned visible painted tiles from the source pane (split or tab move)
    /// so Frame 1 shows real content with zero blank flash or opening indicator.
    pub stand_ins: Vec<(crate::tiles::TileKey, std::sync::Arc<gpui::RenderImage>)>,
    /// Shared #2926 preview cache handle and preloaded JPEGs cloned from the source pane
    /// so a split view or moved tab opens its Pages sidebar complete on Frame 1.
    pub preview_seed: Option<PreviewSeed>,
    /// Export toast outcome carried across a tab transfer to another window.
    pub export_outcome: Option<super::export::ExportOutcome>,
    /// How many windows took this tab from another one (`TabState::holders`).
    pub holders: u64,
    pub lost_work: Option<LostWork>,
    /// The drive of the file does not answer: nothing opens it before the reader asks for it.
    pub silent: Option<Silent>,
    /// The Settings, Combine or Task Manager page of a moved tab.
    pub tool: super::controls::ToolPage,
    /// What is open in the tab's window.
    pub(crate) sides: Sides,
}

/// Unsaved work of this tab that the last start could not open. A later start brings it back into the
/// tab, as long as the tab still shows the same file without work of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LostWork {
    pub directory: String,
    pub source_ref: Option<String>,
}

/// A tab whose file is on a drive that does not answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Silent {
    /// The unsaved work of the tab waits for the drive too.
    pub unsaved: bool,
    /// The drive is being asked again.
    pub asking: bool,
    /// The file is on its way (`reach::is_arriving`), and the tab opens when it has come.
    pub arrives: bool,
}

/// How often a tab looks whether its file has arrived.
const ARRIVAL: std::time::Duration = std::time::Duration::from_secs(2);

pub struct PreviewSeed {
    pub(in crate::viewport) cache: Option<std::sync::Arc<crate::preview_cache::DocCache>>,
    pub(in crate::viewport) pages: std::collections::HashSet<u32>,
    pub(in crate::viewport) jpegs: std::collections::HashMap<u32, std::sync::Arc<[u8]>>,
    pub(in crate::viewport) jpeg_bytes: usize,
}

pub use crate::shell::settings::TabMemoryPolicy;

/// Lifecycle temperature of a tab under W22 (`resolveTabLifecycleStates.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabTemperature {
    /// Active in a visible pane.
    Hot,
    /// Background tab kept open (within warm budget or eviction-protected).
    Warm,
    /// Background tab whose engine session and tiles are released; resumable at page & zoom.
    Cold,
}

/// Number of unprotected background tabs kept warm per host tier and policy
/// (mirrors Stable's `workspaceMemoryBudget.ts` + `resolveTabLifecycleStates.ts`).
pub fn target_warm_viewers(tier: Tier, policy: TabMemoryPolicy) -> usize {
    match policy {
        TabMemoryPolicy::Aggressive => 0,
        TabMemoryPolicy::Conservative => match tier {
            Tier::Constrained => 0,
            Tier::Small => 1,
            Tier::Medium => 2,
            Tier::Large => 5,
        },
    }
}

/// Inputs for one tab to `resolve_tab_lifecycle`.
#[derive(Clone, Debug)]
pub struct TabLifecycleInput<'a> {
    pub id: &'a str,
    pub visible: bool,
    pub has_document: bool,
    pub protected: bool,
}

/// Resolves each tab's temperature (`Hot`, `Warm`, or `Cold`) from pane
/// visibility, recent activation order, protection flags, host tier, and policy.
pub fn resolve_tab_lifecycle(
    tabs: &[TabLifecycleInput<'_>],
    activation_order: &[String],
    tier: Tier,
    policy: TabMemoryPolicy,
) -> Vec<(String, TabTemperature)> {
    let warm_cap = target_warm_viewers(tier, policy);
    let mut warm_ids: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for id in activation_order {
        if warm_ids.len() >= warm_cap {
            break;
        }
        if tabs
            .iter()
            .any(|tab| tab.id == id && !tab.visible && tab.has_document)
        {
            warm_ids.insert(id.as_str());
        }
    }
    tabs.iter()
        .map(|tab| {
            let temperature = if tab.visible {
                TabTemperature::Hot
            } else if tab.protected || warm_ids.contains(tab.id) {
                TabTemperature::Warm
            } else {
                TabTemperature::Cold
            };
            (tab.id.to_owned(), temperature)
        })
        .collect()
}

/// The same layout travels with a live tab and its checkpoint. Search text stays in memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Panels {
    /// The window owns whether either side is open. Each tab writes it down too: a window saved
    /// by 0.2.7 or a moved tab has no other record.
    sidebar: Option<(bool, Panel)>,
    assistant: bool,
}

impl Panels {
    pub(crate) fn sidebar_open(&self) -> bool {
        self.sidebar.is_some_and(|(open, _)| open)
    }

    pub(crate) fn assistant_open(&self) -> bool {
        self.assistant
    }
}

/// Where a view is in its document, and what it carries when it moves or goes cold.
#[derive(Clone)]
pub struct ViewState {
    page: usize,
    zoom: Zoom,
    rotation: u16,
    continuous: bool,
    view_mode: ViewMode,
    right_to_left: Option<bool>,
    hide_margins: bool,
    anchor: Option<Anchor>,
    panels: Panels,
    query: (String, super::search_all::SearchScope),
    /// A split or transfer keeps the submitted search separate from unsubmitted field edits.
    search: Option<super::find::Repeat>,
    /// Only live views carry the open workspace across a move or split.
    scan: bool,
    scan_review: Option<ScanCheckpoint>,
    chats: Option<Vec<crate::assistant::chat::Kept>>,
}

impl ViewState {
    #[cfg(test)]
    pub(super) fn page(&self) -> usize {
        self.page
    }

    #[cfg(test)]
    pub(super) fn link_destination(&self) -> Anchor {
        self.anchor.expect("link tab destination")
    }

    pub(super) fn go_to(&mut self, anchor: Anchor) {
        self.page = anchor.page;
        self.anchor = Some(anchor);
    }
}

fn zoom_mode(zoom: Zoom) -> &'static str {
    match zoom {
        Zoom::FitWidth => "fit-width",
        Zoom::FitHeight => "fit-height",
        Zoom::Manual(_) => "custom",
    }
}

fn zoom_of(mode: Option<&str>, value: Option<f64>) -> Option<Zoom> {
    match mode? {
        "fit-width" => Some(Zoom::FitWidth),
        "fit-height" => Some(Zoom::FitHeight),
        _ => value
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| Zoom::Manual(crate::layout::clamp_manual_zoom(v))),
    }
}

fn view_mode_of(mode: Option<&str>) -> ViewMode {
    match mode {
        Some("facingFirstSingle") => ViewMode::FacingFirstSingle,
        Some(value) => ViewMode::from_json_str(value).unwrap_or_default(),
        None => ViewMode::Single,
    }
}

impl ViewState {
    pub fn from_checkpoint(tab: &TabState) -> Self {
        Self {
            page: tab.current_page.unwrap_or(1).max(1) as usize,
            zoom: zoom_of(tab.zoom_mode.as_deref(), tab.zoom).unwrap_or(Zoom::FitWidth),
            rotation: tab
                .view_rotation
                .filter(|r| r % 90 == 0 && *r < 360)
                .unwrap_or(0),
            continuous: tab.continuous_scroll.unwrap_or(true),
            view_mode: view_mode_of(tab.view_mode.as_deref()),
            right_to_left: tab.right_to_left,
            hide_margins: tab.hide_margins,
            anchor: tab.anchor,
            panels: tab.panels.unwrap_or_default(),
            query: Default::default(),
            search: None,
            scan_review: tab.scan_review.clone(),
            chats: tab.chats.clone(),
            scan: false,
        }
    }

    fn checkpoint(&self) -> TabState {
        TabState {
            current_page: Some(self.page as u64),
            zoom: Some(match self.zoom {
                Zoom::Manual(z) => z,
                _ => 1.0,
            }),
            zoom_mode: Some(zoom_mode(self.zoom).to_owned()),
            continuous_scroll: Some(self.continuous),
            view_mode: Some(self.view_mode.as_str().to_owned()),
            right_to_left: self.right_to_left,
            hide_margins: self.hide_margins,
            view_rotation: Some(self.rotation),
            anchor: self.anchor,
            panels: Some(self.panels),
            chats: self.chats.clone(),
            ..TabState::default()
        }
    }

    fn from_reading(view: ReadingView) -> Self {
        Self {
            page: view.current_page.max(1),
            zoom: zoom_of(Some(&view.zoom_mode), Some(view.zoom)).unwrap_or(Zoom::FitWidth),
            rotation: view.view_rotation % 360,
            continuous: view.continuous_scroll,
            view_mode: view_mode_of(Some(&view.view_mode.name)),
            right_to_left: view.view_mode.right_to_left,
            hide_margins: view.view_mode.hide_margins,
            anchor: view.anchor,
            panels: Panels::default(),
            query: Default::default(),
            search: None,
            scan: false,
            scan_review: None,
            chats: None,
        }
    }
}

/// What a checkpoint keeps of a file that is still opening. Without a `view` the next start opens it as
/// any file, where the reader left it.
pub(crate) fn opening_state(
    path: &std::path::Path,
    owner: Option<&SharedDocument>,
    view: Option<&ViewState>,
) -> TabState {
    let named = owner.map_or_else(|| path.to_path_buf(), SharedDocument::destination);
    TabState {
        source_ref: owner
            .map_or(Some(path), SharedDocument::published_path)
            .map(|path| path.to_string_lossy().into_owned()),
        file_name: named
            .file_name()
            .map(|name| shown(&name.to_string_lossy()).into_owned()),
        requires_save_as_on_first_save: owner.filter(|owner| owner.requires_save_as).map(|_| true),
        was_encrypted: owner.map(|owner| owner.protected),
        scan_review: view.and_then(|v| v.scan_review.clone()),
        ..view.map_or_else(TabState::default, ViewState::checkpoint)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceContext {
    pub switching: bool,
    pub tabs: usize,
    pub can_split: bool,
    pub is_split: bool,
    pub split_menu_open: bool,
    pub moving: bool,
    pub can_maximize_pane: bool,
    pub pane_maximized: bool,
}

pub enum TabEvent {
    CloseRequested,
    /// One affirmative answer. Keep every draft intact until the last answer.
    Discarded {
        scope: Scope,
        changes: Box<Changes>,
    },
    Cancelled(Scope),
    /// The view's document opened, or failed to.
    Ready {
        ok: bool,
    },
    FileOpenFailed {
        key: &'static str,
        path: PathBuf,
    },
    FileOpened(PathBuf),
    Workspace(Action),
    /// The sidebar of the window opened or closed.
    SidebarTurned,
    ZoomedAtPointer,
    /// Toggle the workspace split-view menu anchored to the shared toolbar button.
    ToggleSplitMenu,
    /// Open the workspace split-view menu (used when switching directly from another open menu).
    OpenSplitMenu,
    /// The row chosen from a list the window showed here (`Viewer::show_choices`).
    Chosen(usize),
    /// The protected PDF at this path needs the window for its password question (M18).
    Unlock(PathBuf),
    /// Files dropped on this view's page open in its pane, whichever window was in front.
    Dropped(Vec<PathBuf>),
    /// This view's password question waits for the reader, or a typed password is being tried.
    PasswordQuestion,
    /// An explicit command such as Combine opens its result in front.
    OpenDocument {
        document: Entity<SharedDocument>,
        losses: Vec<FileLoss>,
    },
    /// A committed Insert converted a DjVu whose text was not kept in full.
    InsertLost(Vec<FileLoss>),
    /// Another view of this tab's document opens beside it, at `view`'s place.
    OpenView {
        document: Option<Entity<SharedDocument>>,
        path: Option<PathBuf>,
        view: Box<ViewState>,
    },
    /// Back on About and Acknowledgements leads to the tab `to`, in whichever window it is now.
    /// `opened`: this tab was opened for that page alone.
    LeaveAbout {
        to: String,
        opened: bool,
    },
    /// The PDF that Extract to New PDF wrote here opens in a new tab beside this one.
    PagesExtracted(crate::output::pdf_copy::Written),
    /// A recent file opens in a new tab and this one stays.
    OpenInNewTab(PathBuf),
    /// What became of files dropped on the page list, when not all of them went in.
    DropNotice(String),
    CommandRefused(&'static str),
    /// A finished cleanup follows its source tab without interrupting another reader.
    ScanOutput {
        document: Entity<SharedDocument>,
        requested_here: bool,
    },
}

impl EventEmitter<TabEvent> for Viewer {}

/// The sidebar's tabs (`TDocumentSidebarTab`): pages, annotations, bookmarks,
/// and search in its own tab (C6, Handoff 12).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Panel {
    #[default]
    Pages,
    Annotations,
    /// The document's outline (M18).
    Bookmarks,
    /// The files attached to the document. Only a document that has some offers it.
    Attachments,
    /// Dedicated document search pane (C6, Handoff 12).
    Search,
}

pub(super) struct Sidebar {
    pub panel: Panel,
    /// The Annotations tab's filter and prepared list.
    pub notes_query: Option<Entity<crate::ui::SearchField>>,
    pub notes: Option<super::comments::NoteList>,
    /// The words under the text marks that list shows.
    pub marked_words: super::marked_words::MarkedWords,
    /// Scroll state for the outer Annotations panel container when short windows overflow.
    pub annotations_scroll: gpui::ScrollHandle,
    /// Persisted focus targets for the Annotations header `"…"` menu trigger and mode chips.
    pub annotations_more: gpui::FocusHandle,
    pub keep_tool_chip: gpui::FocusHandle,
    pub pen_tablet_chip: gpui::FocusHandle,
    pub query: Option<Entity<Field>>,
    pub text: String,
    /// The search the query last ran, and its results (M16).
    pub found: Option<super::find::Found>,
    /// Whether Search runs on this document or across all open documents.
    pub search_scope: super::search_all::SearchScope,
    /// Keeps this viewer notified while viewing the shared all-documents search.
    pub all_search_obs: Option<Subscription>,
    /// Current all-documents hit still has to be scrolled into view on this page.
    pub all_reveal: bool,
    pub focuses: super::find::Focuses,
    /// The Bookmarks tab's selection, collapsed entries and rename (M18).
    pub outline: super::bookmarks::Outline,
    /// The attached files of a revision, read when their tab is shown.
    pub attachments: super::export::attachments::Listed,
    pub attachments_scroll: gpui::UniformListScrollHandle,
    /// Collapsible "Number Pages" footer disclosure state in `Panel::Pages`.
    pub numbering_open: bool,
    /// Where the Number Pages fields are scrolled to in a low window.
    numbering_scroll: gpui::ScrollHandle,
    /// Inline Number Pages form state when expanded in `Panel::Pages`.
    pub numbering: Option<super::controls::numbering::SidebarNumbering>,
}

impl Sidebar {
    pub(super) fn new(text: String, cx: &mut gpui::App) -> Self {
        Self {
            panel: Panel::Pages,
            notes_query: None,
            notes: None,
            marked_words: Default::default(),
            annotations_scroll: gpui::ScrollHandle::new(),
            annotations_more: cx.focus_handle().tab_stop(true),
            keep_tool_chip: cx.focus_handle().tab_stop(true),
            pen_tablet_chip: cx.focus_handle().tab_stop(true),
            query: None,
            text,
            found: None,
            search_scope: super::search_all::SearchScope::Current,
            all_search_obs: None,
            all_reveal: false,
            focuses: super::find::Focuses::new(cx),
            outline: Default::default(),
            attachments: Default::default(),
            attachments_scroll: gpui::UniformListScrollHandle::new(),
            numbering_open: false,
            numbering_scroll: Default::default(),
            numbering: None,
        }
    }
}

/// State retained for a background tab released under the W22 tab memory policy.
struct ColdTab {
    path: PathBuf,
    /// The version of the file on release. `None` when a linked view has saved it since, or when the
    /// tab has not opened it yet.
    revision: Option<std::sync::Arc<str>>,
    view: ViewState,
    selection: crate::ui::Selection<usize>,
    title: String,
    is_djvu: bool,
    zoom_scale: f64,
    search_source: Option<crate::search::Source>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SashKey(pub(super) u64);

impl Default for SashKey {
    fn default() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Default)]
pub(super) struct Tab {
    pub(super) picture_open: Option<Rc<session::PictureGroup>>,
    pub id: String,
    pub(super) viewer_id: Option<gpui::EntityId>,
    pub(super) pending_all_jump: Option<super::search_all::PendingAllJump>,
    pub(super) sash_key: SashKey,
    shared: Option<Entity<SharedDocument>>,
    from_disk: bool,
    restore_group: Option<Rc<RestoreGroup>>,
    attached: bool,
    _observe: Option<Subscription>,
    _scan_progress: Option<Subscription>,
    _draft_receipt: Option<Subscription>,
    generation: u64,
    reopening: bool,
    /// An explicit open that Recent Files has not recorded yet: `commit_open` does.
    pub(super) record_recent: bool,
    /// Where a view beyond its normal scroll range returns to when the same pages reopen.
    pub(super) reopen_at: Option<crate::layout::Scroll>,
    /// Present when this tab's engine session and tiles were released to save memory (W22).
    cold: Option<ColdTab>,
    /// The version a cold tab was released at, until its reopen has compared it.
    slept_at: Option<std::sync::Arc<str>>,
    /// The generation of the pages an opening view reads, until it joins their document.
    joins_at: Option<u64>,
    pub history: History,
    pending_view: Option<ViewState>,
    pub(super) blank_insert: Option<(u64, u32)>,
    pending_notes: Vec<NoteDraft>,
    pending_fields: Vec<Entity<Field>>,
    /// The anchor the first layout of an opened document scrolls to.
    pub anchor: Option<Anchor>,
    /// What the checkpoint keeps of a tab whose document is still opening.
    restoring: Option<TabState>,
    pub context: WorkspaceContext,
    pub sidebar: Option<Sidebar>,
    settled: bool,
    opened_ok: bool,
    holders: u64,
    lost_work: Option<LostWork>,
    silent: Option<Silent>,
    /// The reading position the settle debounce last saw (document, page, scroll, zoom).
    settle_mark: Option<(u64, usize, i64, i64, u64)>,
    /// One-shot debounce timer for the latest reading position change.
    settle_task: Option<Task<()>>,
}

/// Resolves the opening zoom for a fresh A4 portrait whiteboard, matching
/// Stable's `resolveWholePageFit` (`useWorkspaceViewerDefaults.ts`): when the
/// user's default zoom is a fit preset, fit the whole portrait sheet in the
/// viewport (`FitHeight` on desktop/landscape viewports, `FitWidth` only when
/// the viewport is narrower than A4's aspect ratio). Explicit percentage
/// defaults stay unchanged.
fn whiteboard_initial_zoom(default_zoom: Zoom, viewport: (f64, f64)) -> Zoom {
    match default_zoom {
        Zoom::Manual(value) => Zoom::Manual(value),
        Zoom::FitWidth | Zoom::FitHeight => {
            let (width, height) = viewport;
            if width > 0.0 && height > 0.0 {
                let fit_width = width / f64::from(crate::whiteboard::A4_PORTRAIT_WIDTH);
                let fit_height = height / f64::from(crate::whiteboard::A4_PORTRAIT_HEIGHT);
                if fit_height <= fit_width {
                    Zoom::FitHeight
                } else {
                    Zoom::FitWidth
                }
            } else {
                Zoom::FitHeight
            }
        }
    }
}

impl Viewer {
    fn join_picture(&mut self, group: Rc<session::PictureGroup>, cx: &mut Context<Self>) {
        let tab = cx.weak_entity();
        self.tab.picture_open = Some(group.clone());
        group.tabs.borrow_mut().push(tab.clone());
        if group.result.borrow().is_some() {
            cx.defer(move |cx| {
                let _ = tab.update(cx, |v, cx| v.picture_ready(&group, cx));
            });
        }
    }

    pub(super) fn restore_picture(&mut self, cx: &mut Context<Self>) {
        if self.tab.picture_open.is_none() {
            self.join_picture(Default::default(), cx);
        }
        let group = self.tab.picture_open.as_ref().unwrap();
        group.work.borrow().get_or_init(|| {
            group.result.take();
            let weak = Rc::downgrade(group);
            let restore: session::ImageRestore = Box::new(move |made, cx| {
                let Some(group) = weak.upgrade() else {
                    if let Ok((edits, _)) = made {
                        session::discard_picture(edits, cx);
                    }
                    return;
                };
                let result = made
                    .map(|(edits, name)| document::recovered(name, edits, Default::default(), cx));
                if result.is_err() {
                    group.work.borrow_mut().take();
                }
                group.result.replace(Some(result));
                for tab in group.tabs.borrow().iter() {
                    let _ = tab.update(cx, |v, cx| v.picture_ready(&group, cx));
                }
            });
            session::convert_image(self.options.file.clone()?, None, false, Some(restore), cx)
        });
    }

    fn picture_ready(&mut self, group: &Rc<session::PictureGroup>, cx: &mut Context<Self>) {
        let pending = self.tab.picture_open.as_ref();
        if !pending.is_some_and(|g| Rc::ptr_eq(g, group)) {
            return;
        }
        let Some(result) = group.result.borrow().clone() else {
            return;
        };
        match result {
            Ok(owner) => {
                self.tab.picture_open = None;
                self.clear_error(cx);
                let path = owner.read(cx).view_path();
                self.tab.silent = None;
                self.bind_owner(owner, cx);
                if let Some(cold) = &mut self.tab.cold {
                    cold.path = path;
                } else {
                    self.start_open(path, cx);
                }
            }
            Err(error) => {
                if let Some(cold) = self.tab.cold.take() {
                    self.options.file = Some(cold.path);
                    self.tab.pending_view = Some(cold.view);
                }
                self.status = Status::Empty;
                if let Some(error) = error {
                    let path = self.options.file.clone();
                    self.open_error(
                        crate::application::open_error_key(&error.code, path.as_deref()),
                        path,
                        cx,
                    );
                }
                let view = self.tab.pending_view.take();
                self.open_failed(cx);
                self.tab.pending_view = view;
                cx.notify();
            }
        }
    }

    pub fn tab(
        options: super::Options,
        seed: TabSeed,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let TabSeed {
            picture_open,
            tab_id,
            initial,
            path,
            from_disk,
            restore_group,
            shared,
            generation,
            mut view,
            history,
            notes,
            note_fields,
            cold_checkpoint,
            stand_ins,
            preview_seed,
            export_outcome,
            holders,
            lost_work,
            silent,
            tool,
            sides,
        } = seed;
        let mut viewer = Self::new(options, tab_id.unwrap_or_default(), window, cx);
        viewer.sides = sides;
        viewer.tab.viewer_id = Some(cx.entity_id());
        let restored_owner = restore_group.as_ref().and_then(|group| {
            group.pending.borrow_mut().push(cx.weak_entity());
            group.owner.borrow().as_ref()?.upgrade()
        });
        viewer.tab.restore_group = restore_group;
        viewer.export.outcome = export_outcome;
        viewer.tab.holders = holders;
        viewer.tab.history = history;
        viewer.tab.lost_work = lost_work;
        if let Some(group) = picture_open {
            viewer.join_picture(group, cx);
        }
        let path = match &shared {
            Some(shared) => Some(shared.read(cx).view_path()),
            None => path,
        };
        if (cold_checkpoint.as_ref().is_some_and(|tab| tab.picture)
            || super::pool_tier(cx) == Tier::Constrained)
            && let (Some(checkpoint), Some(path), Some(view)) = (cold_checkpoint, &path, &view)
        {
            viewer.tab.cold = Some(ColdTab {
                path: path.clone(),
                revision: None,
                view: view.clone(),
                selection: Default::default(),
                title: checkpoint.file_name.clone().unwrap_or_else(|| {
                    let name = path.file_name().unwrap_or(path.as_os_str());
                    shown(&name.to_string_lossy()).into_owned()
                }),
                is_djvu: checkpoint.is_djvu,
                zoom_scale: checkpoint.zoom.unwrap_or(1.0),
                search_source: None,
            });
            if let Some(owner) = restored_owner {
                viewer.join_pending_view(&owner, cx);
            }
            viewer.tab.restoring = Some(checkpoint);
            viewer.tab.from_disk = from_disk;
            viewer.tab.settled = true;
            return viewer;
        }
        if let Some(shared) = shared.as_ref().map(|shared| shared.read(cx)) {
            // Pages read now are those of now, so the view goes to where its page is.
            if initial.is_none()
                && let (Some(view), Some(from)) = (&mut view, generation)
                && let Ok(Some(map)) = shared.moves_since(from)
            {
                Self::follow(view, &mut viewer.tab.history, &map);
            }
            viewer.tab.joins_at = generation
                .filter(|_| initial.is_some())
                .or(Some(shared.generation));
        }
        if let Some(path) = &path {
            let owner = shared.as_ref().map(|shared| shared.read(cx));
            viewer.tab.restoring = Some(opening_state(path, owner, view.as_ref()));
        }
        viewer.tab.pending_view = view;
        viewer.tab.pending_notes = notes;
        viewer.tab.pending_fields = note_fields;
        viewer.tab.shared = shared;
        viewer.tab.from_disk = from_disk;
        if silent.is_some() {
            viewer.options.file = path;
            viewer.tab.silent = silent;
            if let Some(owner) = viewer.tab.shared.take().or(restored_owner) {
                viewer.join_pending_view(&owner, cx);
            }
            viewer.tab.settled = true;
            viewer.await_arrival(cx);
            return viewer;
        }
        // Opening attaches this tab to its shared owner. Install the seed first
        // so a synchronous open cannot lose that owner to an empty seed.
        if let Some(Err(error)) = initial {
            // The window subscribes after constructing the tab.
            let tab = cx.weak_entity();
            viewer.next_document += 1;
            let id = viewer.next_document;
            cx.defer(move |cx| {
                let _ = tab.update(cx, |viewer, cx| viewer.opened(id, Err(error), cx));
            });
        } else if let Some(result) = initial {
            viewer.next_document += 1;
            viewer.opened(viewer.next_document, result, cx);
            if let Some(seed) = preview_seed
                && let Some(doc) = viewer.document.as_mut()
            {
                if seed.cache.is_some() {
                    doc.preview_cache = seed.cache;
                    doc._preview_init_task = None;
                }
                doc.preview_cached_pages = seed.pages;
                doc.preview_cached_jpegs = seed.jpegs;
                doc.preview_cached_jpeg_bytes = seed.jpeg_bytes;
            }
            if !stand_ins.is_empty()
                && let Some(doc) = viewer.document.as_mut()
                && doc
                    .tiles
                    .seed_stand_ins(stand_ins, doc.id, &mut viewer.ledger)
                    > 0
            {
                viewer.status = Status::Open;
                viewer.opening_delay.clear();
            }
        } else if let Some(path) = path {
            // A newly generated PDF already has a complete working revision. Its first
            // view owns that output even if the reader cannot open it. Restored and
            // transferred views carry a pending view and join only after a successful read.
            if viewer.tab.pending_view.is_none()
                && let Some(shared) = viewer.owner().cloned()
                && shared.read(cx).requires_save_as
                && shared.read(cx).dirty()
            {
                viewer.bind_owner(shared, cx);
            }
            viewer.start_open(path, cx);
        } else {
            viewer.open_tool_page(tool, window, cx);
            viewer.tab.settled = true;
        }
        viewer
    }

    /// What takes the keyboard when this tab is shown.
    pub fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.dialog_focus(cx)
            .or_else(|| self.editor.draft_focus(cx))
            .unwrap_or_else(|| self.focus.clone())
    }

    pub fn shared(&self) -> Option<&Entity<SharedDocument>> {
        self.tab.shared.as_ref().filter(|_| self.tab.attached)
    }

    pub(super) fn retained_output(&self) -> bool {
        self.document.is_none() && self.tab.cold.is_none() && self.shared().is_some()
    }

    /// Whether this tab is currently released under the W22 tab memory policy.
    pub fn is_cold(&self) -> bool {
        self.tab.cold.is_some()
    }

    /// Whether this tab holds a live document or a cold resumable document (W22).
    pub fn has_document_or_cold(&self) -> bool {
        self.document.is_some() || self.tab.cold.is_some()
    }

    /// Whether this tab has active work or unsaved state that blocks reloading its file
    /// (checked by `SharedDocument::reopen`, `retry_file`, and `release_cold`).
    pub(crate) fn is_busy_for_reload(&self, cx: &gpui::App) -> bool {
        self.unsaved(cx)
            || self.editor.composing()
            || matches!(self.status, Status::Opening)
            || self.tab.reopening
            || self.view_jobs(cx).any(|(_, slot)| slot.blocks_reload())
            || self.scan_open()
            || !self.accepts_input()
            || self.shared().is_some_and(|shared| {
                let doc = shared.read(cx);
                doc.runs_a_job() || doc.review.pending().is_some()
            })
            || crate::assistant::runtime::working(&self.tab.id, self, cx)
    }

    /// Whether this tab must stay warm and cannot be put to sleep under W22 (asked by
    /// `WorkspaceWindow` tab lifecycle before deciding to sleep a tab).
    pub fn is_eviction_protected(&self, cx: &gpui::App) -> bool {
        self.is_busy_for_reload(cx) || self.view_jobs(cx).next().is_some()
    }

    /// Releases this tab's engine session and tile cache while keeping its reading state
    /// (`page`, `zoom`, `anchor`, `rotation`, `continuous`, `view_mode`, history, sidebar,
    /// selection) to resume when shown or reloaded. Tab sleep checks `is_eviction_protected`
    /// before calling this; here only `is_busy_for_reload` blocks so explicit reload can
    /// replace a file with a finished Optimize copy. Returns `true` if released.
    pub fn release_cold(&mut self, cx: &mut Context<Self>) -> bool {
        if self.document.is_none() || self.tab.cold.is_some() || self.is_busy_for_reload(cx) {
            return false;
        }
        let view = self.capture_view();
        let zoom_scale = self.scale(self.viewport);
        let path = self.shared().map_or_else(
            || self.document.as_ref().expect("checked").grant.path.clone(),
            |shared| shared.read(cx).view_path(),
        );
        let is_djvu = self
            .document
            .as_ref()
            .is_some_and(|doc| matches!(doc.source, super::Source::Djvu(_)));
        let search_source = self.document.as_ref().map(Document::search_source);
        let title = self.title(cx);
        let selection = std::mem::take(&mut self.rail.selection);
        self.remember(cx);
        let page = view.page;
        self.tab.cold = Some(ColdTab {
            path,
            revision: self.document.as_ref().map(|doc| doc.revision.clone()),
            view,
            selection,
            title,
            is_djvu,
            zoom_scale,
            search_source,
        });
        if let Some(found) = self.found_mut() {
            found.visuals = Default::default();
        }
        self.close_session_cold(cx);
        if let Some(shared) = self.shared().cloned() {
            super::search_all::AllSearch::on_evicted(shared, cx);
        }
        self.record(json!({"event": "tab-released-cold", "page": page, "zoom": zoom_scale}));
        true
    }

    /// Treat a deferred restore like an already open view released to cold. From here the
    /// ordinary document observer follows page changes, transfers and working revisions.
    fn join_pending_view(&mut self, owner: &Entity<SharedDocument>, cx: &mut Context<Self>) {
        if self.owner().is_some() {
            return;
        }
        if let Some(cold) = &mut self.tab.cold {
            cold.path = owner.read(cx).view_path();
            cold.revision = owner.read(cx).opening_revision().map(Into::into);
        } else if self.tab.silent.is_some() {
            self.options.file = Some(owner.read(cx).view_path());
        } else {
            // An in-flight reader checks its grant against the group on attachment.
            return;
        }
        self.tab.restore_group = None;
        self.bind_owner(owner.clone(), cx);
    }

    /// Reopens a cold tab at its saved page, zoom, and anchor when activated (W22).
    pub fn resume_if_cold(&mut self, cx: &mut Context<Self>) -> bool {
        self.resume_with(None, cx)
    }

    pub(crate) fn resume_with(
        &mut self,
        opened: Option<(Opened, Option<&session::Digests>)>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(cold) = self.tab.cold.take() else {
            return false;
        };
        let page = cold.view.page;
        let zoom = cold.zoom_scale;
        self.tab.pending_view = Some(cold.view);
        if self.tab.restoring.is_some() {
            self.tab.settled = false;
        }
        self.tab.slept_at = cold.revision;
        self.rail.selection = cold.selection;
        self.ledger.set_hidden(false);
        self.record(json!({"event": "tab-resumed-cold", "page": page, "zoom": zoom}));
        if let Some((opened, digests)) = opened {
            self.next_document += 1;
            // The explicit reopen already compared the admitted reader with all owners.
            self.finish_opened(self.next_document, Ok(opened), digests, cx);
        } else {
            self.start_open(cold.path, cx);
        }
        true
    }

    // Same bytes, new engine fence. Do not detach the editor or reset the view.
    pub(crate) fn refresh_reader(&mut self, opened: &Opened, cx: &mut Context<Self>) {
        if let Some(cold) = &mut self.tab.cold {
            cold.revision = Some(opened.revision.as_str().into());
        }
        let Some(doc) = &self.document else { return };
        if !doc.grant.same_document(opened.grant()) {
            return;
        }
        let Ok((client, pump)) = self.pump(doc.id, &opened.reader, cx) else {
            self.editor.feedback_key("errors.file.changedWhileOpening");
            return;
        };
        let doc = self.document.as_mut().unwrap();
        doc.grant = opened.grant().clone();
        doc.revision = opened.revision.as_str().into();
        doc.reader = opened.reader.clone();
        doc.session = client;
        doc._pump = pump;
        doc.search = None;
        self.restart("file timestamp changed");
        cx.notify();
    }

    pub(super) fn cold_search_info(&self) -> Option<super::search_all::ColdSearchInfo> {
        if self.has_password_dialog() {
            return None;
        }
        let cold = self.tab.cold.as_ref()?;
        let source = cold.search_source.as_ref()?.clone();
        let revision = cold
            .revision
            .as_deref()
            .filter(|rev| !rev.is_empty())?
            .to_owned();
        Some(super::search_all::ColdSearchInfo {
            title: cold.title.clone(),
            source,
            revision,
        })
    }

    /// The document this tab shows or is opening: a checkpoint names it before the view has opened.
    pub fn owner(&self) -> Option<&Entity<SharedDocument>> {
        self.tab.shared.as_ref()
    }

    pub(crate) fn silent(&self) -> Option<Silent> {
        self.tab.silent
    }

    /// The directory of the unsaved work that waits with this tab.
    pub(crate) fn waiting_work(&self) -> Option<&str> {
        let lost = self.tab.lost_work.as_ref();
        lost.filter(|_| self.tab.silent.is_none_or(|silent| silent.unsaved))
            .map(|lost| lost.directory.as_str())
    }

    pub(crate) fn retry_file(&self, cx: &gpui::App) -> Option<&std::path::Path> {
        self.silent_file().or_else(|| {
            let lost = self.tab.lost_work.as_ref()?;
            let path = std::path::Path::new(lost.source_ref.as_deref()?);
            (self.options.file.as_deref() == Some(path) && !self.is_busy_for_reload(cx))
                .then_some(path)
        })
    }

    pub(crate) fn silent_file(&self) -> Option<&std::path::Path> {
        self.options
            .file
            .as_deref()
            .filter(|_| self.tab.silent.is_some())
    }

    pub(crate) fn was_encrypted(&self) -> bool {
        let tab = self.tab.restoring.as_ref();
        tab.is_some_and(|tab| tab.was_encrypted == Some(true))
    }

    pub(crate) fn set_asking_drive(&mut self, asking: bool, cx: &mut Context<Self>) {
        let file = self.options.file.as_deref();
        if let Some(silent) = &mut self.tab.silent {
            silent.asking = asking;
            if !asking {
                silent.arrives = file.is_some_and(|path| {
                    crate::store::reach::is_arriving(path) || crate::store::lease::may_restore(path)
                });
                self.await_arrival(cx);
            }
            cx.notify();
        }
    }

    /// Opens the tab once the work that waits for its file has ended.
    fn await_arrival(&self, cx: &mut Context<Self>) {
        if !self.tab.silent.is_some_and(|silent| silent.arrives) {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(ARRIVAL).await;
                let Some(viewer) = this.upgrade() else { return };
                let is_done = cx.update(|cx| {
                    let shown = viewer.read(cx);
                    let Some(silent) = shown.tab.silent.filter(|silent| !silent.asking) else {
                        return true;
                    };
                    let file = shown.silent_file();
                    if !silent.arrives
                        || file.is_some_and(|path| {
                            crate::store::lease::restoring(path)
                                || crate::store::reach::is_waited_for(path)
                        })
                    {
                        return !silent.arrives;
                    }
                    session::ask_drive_again(&viewer, cx);
                    true
                });
                if is_done {
                    return;
                }
            }
        })
        .detach();
    }

    /// The drive of this tab's file answers: opens the tab as the start does, on `shared` when its unsaved
    /// work came back.
    pub(crate) fn drive_answered(
        &mut self,
        shared: Option<Entity<SharedDocument>>,
        cx: &mut Context<Self>,
    ) {
        if let Some(mut silent) = self.tab.silent.take() {
            if self.shared().is_some() {
                // Keep the waiting view and its page observer until the new reader is proved.
                silent.asking = true;
                self.tab.silent = Some(silent);
            }
        } else if shared.is_some() {
            self.close(cx);
        } else {
            return;
        }
        let shared = shared.or_else(|| self.owner().cloned());
        let path = match &shared {
            Some(shared) => {
                let shared = shared.read(cx);
                self.tab.pending_notes = shared.notes_for(&self.tab.id);
                self.tab.joins_at = Some(shared.generation);
                self.tab.from_disk = false;
                self.tab.lost_work = None;
                Some(shared.view_path())
            }
            None => self.options.file.clone(),
        };
        self.tab.shared = shared;
        if let Some(path) = path {
            self.start_open(path, cx);
        }
    }

    /// Check a linked retry before installing a reader, its geometry or its editor.
    pub(super) fn accept_drive_retry(
        &mut self,
        result: &Result<Opened, Error>,
        digests: Option<&session::Digests>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mut silent) = self.tab.silent else {
            return true;
        };
        let Some(owner) = self.shared() else {
            return true;
        };
        let doc = owner.read(cx);
        let valid = result.as_ref().is_ok_and(|opened| {
            self.tab.joins_at == Some(doc.generation)
                && match doc.lease() {
                    Some(lease) => opened
                        .lease
                        .as_ref()
                        .is_some_and(|held| std::sync::Arc::ptr_eq(held, &lease)),
                    None => doc.matches_opening(opened.grant(), digests),
                }
        });
        if valid {
            self.tab.silent = None;
            return true;
        }
        silent.asking = false;
        silent.arrives = false;
        self.tab.silent = Some(silent);
        self.tab.joins_at = None;
        self.status = Status::Empty;
        self.sync_loading_delays(cx);
        if let Err(error) = result
            && error.code != "revision"
        {
            let key = crate::application::open_error_key(&error.code, self.options.file.as_deref());
            self.open_error(key, self.options.file.clone(), cx);
        } else {
            self.disk_notice("errors.save.originalChanged", cx);
        }
        false
    }

    /// The document the next open joins: the working copy an open prepared (M18).
    pub(super) fn set_owner(&mut self, shared: Entity<SharedDocument>) {
        if self.tab.shared.as_ref().map(|owner| owner.entity_id()) != Some(shared.entity_id()) {
            self.tab.blank_insert = None;
            self.controls.undo_notice = None;
        }
        self.tab.shared = Some(shared);
    }

    pub fn shows(&self, grant: &crate::application::grant::Grant, cx: &gpui::App) -> bool {
        if let Some(shared) = self.owner() {
            return shared.read(cx).shows(grant);
        }
        // What this tab will read or bring back is not known yet.
        if grant.written().is_some() {
            return false;
        }
        if let Some(cold) = &self.tab.cold {
            return grant.names(&cold.path, None);
        }
        !self.tab.settled
            && self
                .tab
                .restoring
                .as_ref()
                .and_then(|tab| tab.source_ref.as_deref())
                .is_some_and(|path| grant.names(std::path::Path::new(path), None))
    }

    pub fn settled(&self) -> bool {
        self.tab.settled
    }

    pub(super) fn reopening(&self) -> bool {
        self.tab.reopening
    }

    pub fn opened_ok(&self) -> bool {
        self.tab.opened_ok
    }

    pub fn set_context(&mut self, context: WorkspaceContext) -> bool {
        if self.tab.context == context {
            return false;
        }
        self.tab.context = context;
        true
    }

    /// The name the window shows. An open over Start has not happened for the
    /// window until it commits, so the tab keeps the Start page's empty name.
    pub fn shown_title(&self, cx: &gpui::App) -> String {
        if self.keeping_start_while_opening(cx) {
            String::new()
        } else {
            self.title(cx)
        }
    }

    pub fn title(&self, cx: &gpui::App) -> String {
        if self.is_settings_page() {
            return cx
                .global::<crate::shell::settings::Settings>()
                .active
                .strings
                .text("toolbar.settings")
                .to_owned();
        }
        if self.is_combine_page() {
            return cx
                .global::<crate::shell::settings::Settings>()
                .active
                .strings
                .text("dialogs.combineFiles")
                .to_owned();
        }
        if self.is_task_manager_page() {
            return cx
                .global::<crate::shell::settings::Settings>()
                .active
                .strings
                .text("menu.taskManager")
                .to_owned();
        }
        match (self.shared(), &self.document, &self.tab.cold) {
            (Some(shared), _, _) => shared.read(cx).name(),
            (None, Some(document), _) => document.name.clone(),
            (None, None, Some(cold)) => cold.title.clone(),
            (None, None, None) => self
                .tab
                .restoring
                .as_ref()
                .and_then(|tab| tab.file_name.clone())
                .unwrap_or_default(),
        }
    }

    /// Include input this pane can still commit. Only pending annotations can be undone.
    pub(super) fn with_local_edits(
        &self,
        cx: &gpui::App,
        check: fn(&SharedDocument) -> bool,
    ) -> (bool, bool) {
        let annotation = self.editor.image.is_some() || self.has_unsaved_note(cx);
        let dirty = annotation
            || self.has_typed_value(cx)
            || self.shared().is_some_and(|s| check(s.read(cx)));
        (dirty, annotation)
    }

    pub fn unsaved(&self, cx: &gpui::App) -> bool {
        self.with_local_edits(cx, SharedDocument::dirty).0
    }

    pub fn shows_unsaved(&self, cx: &gpui::App) -> bool {
        self.with_local_edits(cx, SharedDocument::shows_unsaved).0
    }

    pub(super) fn has_open_edits(&self, cx: &gpui::App) -> bool {
        self.with_local_edits(cx, SharedDocument::unsaved).0
    }

    #[cfg(test)]
    pub(crate) fn restore_note_for_test(&mut self, note: NoteDraft, cx: &mut Context<Self>) {
        self.editor.restore_note(note, None, cx);
        self.sync_note(cx);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn edit_draft_for_test(
        &mut self,
        note: NoteDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_draft(note, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn begin_stroke_for_test(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(bounds) = self
            .document
            .as_ref()
            .and_then(|doc| doc.text.placement(1))
            .map(|placed| placed.bounds)
        else {
            return false;
        };
        let at = bounds.origin + gpui::point(px(40.), px(50.));
        self.arm(super::editor::Tool::Draw, cx);
        self.stroke_from(at) && self.stroke_to(at + gpui::point(px(25.), px(30.)))
    }

    #[cfg(test)]
    pub(crate) fn has_active_stroke_for_test(&self) -> bool {
        self.editor.stroke.is_some()
    }

    #[cfg(test)]
    pub(crate) fn end_stroke_for_test(&mut self, cx: &mut Context<Self>) -> bool {
        self.stroke_end(cx)
    }

    #[cfg(test)]
    pub(crate) fn open_search_field_for_test(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<crate::field::Field> {
        self.focus_search(window, cx);
        self.tab
            .sidebar
            .as_ref()
            .and_then(|s| s.query.clone())
            .expect("search query field")
    }

    #[cfg(test)]
    pub(crate) fn rail_dropping_slot_for_test(&self) -> Option<u32> {
        self.rail.dropping_slot()
    }

    #[cfg(test)]
    pub(crate) fn set_rail_thumb_drag_for_test(&mut self, grab: Option<ui::scrollbar::Grip>) {
        self.rail.grip = grab;
    }

    #[cfg(test)]
    pub(crate) fn rail_thumb_drag_for_test(&self) -> Option<ui::scrollbar::Grip> {
        self.rail.grip
    }

    #[cfg(test)]
    pub(crate) fn open_note_texts(&self, cx: &gpui::App) -> Vec<String> {
        self.editor.snapshots(cx).map(|n| n.text).collect()
    }

    pub fn note_draft(&self, cx: &gpui::App) -> Option<NoteDraft> {
        self.editor.note_draft(cx)
    }

    pub(super) fn live_anchor(&self) -> Anchor {
        let anchor = self
            .geometry
            .as_ref()
            .map(|geometry| geometry.top_anchor(self.scroll));
        match anchor {
            // A paged layout holds one row: name the page by its number in the document.
            Some(anchor) => {
                let page = self.page_of(anchor.page - 1);
                self.turn_anchor(Anchor { page, ..anchor }, true)
            }
            None => Anchor::page_start(self.page),
        }
    }

    fn blank_insert_anchor(
        intent: Option<(u64, u32)>,
        generation: u64,
        moved: &Result<Option<PageMap>, document::Forgotten>,
    ) -> Option<Anchor> {
        let (from, after) = intent?;
        let Ok(Some(map)) = moved else {
            return None;
        };
        (from.checked_add(1) == Some(generation)
            && map.slots().len() == map.previous_count() as usize + 1
            && matches!(
                map.slots().get(after as usize),
                Some(crate::history::pages::Slot::Inserted)
            ))
        .then(|| Anchor::page_start(after as usize + 1))
    }

    /// The view and its history follow their sheets, or the next surviving sheet after a removal.
    fn follow(view: &mut ViewState, history: &mut History, map: &PageMap) {
        history.follow(map);
        let place = |page: usize| map.locate(page.saturating_sub(1) as u32) as usize + 1;
        view.page = place(view.page);
        if let Some(anchor) = &mut view.anchor {
            anchor.page = place(anchor.page);
        }
    }

    pub(super) fn capture_view(&self) -> ViewState {
        ViewState {
            page: self.page,
            zoom: self.zoom,
            rotation: self.rotation,
            continuous: self.continuous,
            view_mode: self.view_mode,
            right_to_left: self.right_to_left,
            hide_margins: self.margins.on,
            anchor: self.document.as_ref().map(|_| self.live_anchor()),
            panels: Panels {
                sidebar: Some((self.sides.sidebar_open(), self.sidebar_panel())),
                assistant: self.sides.assistant_open(),
            },
            query: self
                .tab
                .sidebar
                .as_ref()
                .map(|s| (s.text.clone(), s.search_scope))
                .unwrap_or_default(),
            search: None,
            scan: self.scan_open(),
            scan_review: None,
            chats: None,
        }
    }

    fn movable(&self, cx: &gpui::App) -> bool {
        self.accepts_input()
            && self.view_jobs(cx).all(|(_, slot)| !slot.blocks_move())
            && !matches!(self.status, Status::Opening)
            && !self.tab.reopening
            && !self.tab.silent.is_some_and(|silent| silent.asking)
    }

    /// What a move to another window carries, or `None` while the view is busy.
    pub fn snapshot(&self, cx: &gpui::App) -> Option<TabSeed> {
        if !self.movable(cx) || self.composing_card(cx).is_some() {
            return None;
        }
        if self.document.is_some() {
            let mut seed = self.linked_seed(cx)?;
            (seed.notes, seed.note_fields) = self.editor.transfer_notes(cx);
            seed.history = self.tab.history.clone();
            seed.tab_id = Some(self.tab.id.clone());
            seed.export_outcome = self.export.outcome.clone();
            seed.holders = self.tab.holders;
            seed.sides = self.sides.clone();
            return Some(seed);
        }
        let shared = self.shared().cloned();
        let (path, view) = if let Some(cold) = &self.tab.cold {
            (
                shared.is_none().then(|| cold.path.clone()),
                Some(cold.view.clone()),
            )
        } else if self.tab.silent.is_some() {
            (self.options.file.clone(), self.tab.pending_view.clone())
        } else {
            (None, None)
        };
        Some(TabSeed {
            picture_open: self.tab.picture_open.clone(),
            tab_id: Some(self.tab.id.clone()),
            path,
            from_disk: self.tab.from_disk,
            restore_group: self.tab.restore_group.clone(),
            shared,
            generation: Some(self.tab.generation),
            history: self.tab.history.clone(),
            view,
            export_outcome: self.export.outcome.clone(),
            holders: self.tab.holders,
            lost_work: self.tab.lost_work.clone(),
            silent: self.tab.silent,
            tool: self.tool_page(),
            sides: self.sides.clone(),
            ..TabSeed::default()
        })
    }

    /// Captures the file path and view state needed to reopen this tab after closing it,
    /// or `None` for blank Start tabs and unsaved untitled documents.
    pub fn closed_tab_record(
        &self,
        cx: &gpui::App,
    ) -> Option<crate::workspace::session::ClosedTab> {
        // A tab closed while Start was still up never showed the file.
        if self.keeping_start_while_opening(cx) {
            return None;
        }
        let shared = self.shared().map(|shared| shared.read(cx));
        if shared.is_some_and(|s| s.requires_save_as) {
            return None;
        }
        let (path, mut view) = if let Some(document) = &self.document {
            let path =
                shared.map_or_else(|| document.grant.path.clone(), SharedDocument::destination);
            (path, self.capture_view())
        } else if let Some(cold) = &self.tab.cold {
            let path = shared.map_or_else(|| cold.path.clone(), SharedDocument::destination);
            (path, cold.view.clone())
        } else if let Some(restoring) = &self.tab.restoring {
            if restoring.requires_save_as_on_first_save == Some(true) {
                return None;
            }
            let path = PathBuf::from(restoring.source_ref.as_deref()?);
            (path, ViewState::from_checkpoint(restoring))
        } else {
            return None;
        };
        if !path.is_absolute() {
            return None;
        }
        let title = {
            let shown = self.title(cx);
            if shown.is_empty() {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.to_string_lossy().into_owned())
            } else {
                shown
            }
        };
        if let Some(owner) = shared {
            view.scan_review = owner.scan_checkpoint();
        }
        view.chats = None;
        Some(crate::workspace::session::ClosedTab { path, title, view })
    }

    /// Opens `path` in this view while restoring a captured `ViewState` (page, zoom, anchor).
    pub(crate) fn open_path_with_view(
        &mut self,
        path: PathBuf,
        view: ViewState,
        cx: &mut Context<Self>,
    ) {
        self.tab.pending_view = Some(view);
        self.open_path(path, cx);
    }

    #[cfg(test)]
    pub(crate) fn set_view_for_test(&mut self, page: usize, zoom: Zoom) {
        self.page = page;
        self.zoom = zoom;
    }

    /// A second view of this document for a split (`linkDocumentView`).
    pub fn linked_seed(&self, _cx: &gpui::App) -> Option<TabSeed> {
        Some(TabSeed {
            initial: self.opened_clone().map(Ok),
            shared: Some(self.shared()?.clone()),
            generation: Some(self.tab.generation),
            view: Some(ViewState {
                search: self.search_to_repeat(),
                ..self.capture_view()
            }),
            stand_ins: self.clone_visible_stand_ins(),
            preview_seed: self.clone_preview_seed(),
            lost_work: self.tab.lost_work.clone(),
            ..TabSeed::default()
        })
    }

    fn clone_preview_seed(&self) -> Option<PreviewSeed> {
        let doc = self.document.as_ref()?;
        if doc.preview_cache.is_none() && doc.preview_cached_jpegs.is_empty() {
            return None;
        }
        Some(PreviewSeed {
            cache: doc.preview_cache.clone(),
            pages: doc.preview_cached_pages.clone(),
            jpegs: doc.preview_cached_jpegs.clone(),
            jpeg_bytes: doc.preview_cached_jpeg_bytes,
        })
    }

    /// The view as the window's checkpoint records it.
    pub fn checkpoint_tab(&self, tab: &str, pane: &str, cx: &gpui::App) -> TabState {
        let mut state = self.shown_state(tab, pane, cx);
        if let Some(owner) = self.shared() {
            state.scan_review = owner.read(cx).scan_checkpoint();
        } else if let Some(tab) = &self.tab.restoring {
            state.scan_review.clone_from(&tab.scan_review);
            state.linked_to_tab_id.clone_from(&tab.linked_to_tab_id);
        }
        if let Some(path) = self.shared().and_then(|doc| doc.read(cx).clean_picture()) {
            state.picture = true;
            state.source_ref = Some(path.to_string_lossy().into_owned());
            state.file_name = Some(self.title(cx));
            state.requires_save_as_on_first_save = None;
        }
        if self.tab.picture_open.is_some()
            || self.tab.cold.is_some() && self.tab.restoring.as_ref().is_some_and(|tab| tab.picture)
        {
            state.picture = true;
        }
        let shared = self.shared().map(|shared| shared.read(cx));
        state.navigation = self.tab.history.stored(
            shared
                .filter(|shared| !self.shows_older_pages(shared))
                .and_then(SharedDocument::pages_version),
        );
        state.holders = self.tab.holders;
        state.lost_directory = self
            .tab
            .lost_work
            .as_ref()
            .filter(|lost| lost.source_ref == state.source_ref)
            .map(|lost| lost.directory.clone());
        state
    }

    fn shown_state(&self, tab: &str, pane: &str, cx: &gpui::App) -> TabState {
        let Some(document) = &self.document else {
            if let Some(cold) = &self.tab.cold {
                let shared = self.shared().map(|shared| shared.read(cx));
                return TabState {
                    tab_id: tab.to_owned(),
                    pane_id: Some(pane.to_owned()),
                    file_name: Some(self.title(cx)),
                    source_ref: shared
                        .map_or(Some(cold.path.as_path()), SharedDocument::published_path)
                        .map(|path| path.to_string_lossy().into_owned()),
                    requires_save_as_on_first_save: shared
                        .filter(|s| s.requires_save_as)
                        .map(|_| true),
                    is_djvu: cold.is_djvu,
                    was_encrypted: shared.map(|shared| shared.protected),
                    zoom: Some(cold.zoom_scale),
                    ..cold.view.checkpoint()
                };
            }
            // A file chosen in a Start tab, or read again, is named by its open alone.
            let opening = self.options.file.as_ref().filter(|path| {
                self.tab.silent.is_some() && self.shared().is_some()
                    || matches!(self.status, Status::Opening)
                        && path.to_str().is_some()
                        && (self.tab.settled || self.tab.restoring.is_none())
            });
            let state = match opening {
                Some(path) => {
                    let owner = self.shared().map(|shared| shared.read(cx));
                    opening_state(path, owner, self.tab.pending_view.as_ref())
                }
                None => self.tab.restoring.clone().unwrap_or_default(),
            };
            return TabState {
                tab_id: tab.to_owned(),
                pane_id: Some(pane.to_owned()),
                ..state
            };
        };
        let shared = self.shared().map(|shared| shared.read(cx));
        let v = self.capture_view();
        TabState {
            tab_id: tab.to_owned(),
            pane_id: Some(pane.to_owned()),
            file_name: Some(self.title(cx)),
            source_ref: shared
                .map_or(
                    Some(document.grant.path.as_path()),
                    SharedDocument::published_path,
                )
                .map(|path| path.to_string_lossy().into_owned()),
            requires_save_as_on_first_save: shared.filter(|s| s.requires_save_as).map(|_| true),
            is_djvu: matches!(document.source, super::Source::Djvu(_)),
            was_encrypted: shared.map(|shared| shared.protected),
            zoom: Some(self.scale(self.viewport)),
            anchor: v.anchor.filter(|_| self.geometry.is_some()),
            ..v.checkpoint()
        }
    }

    /// Joins the shared document with the pages this view has read. When the document moved on since,
    /// the view follows as every other view does.
    fn bind_owner(&mut self, shared: Entity<SharedDocument>, cx: &mut Context<Self>) {
        shared.update(cx, |shared, _| shared.attach_tab(&self.tab.id));
        let doc = shared.read(cx);
        self.tab.history.adopt(doc.key, doc.pages_version());
        let current = doc.generation;
        self.tab.generation = self.tab.joins_at.take().unwrap_or(current);
        if self.tab.generation != current {
            let tab = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = tab.update(cx, |viewer, cx| viewer.shared_changed(cx));
            });
        }
        self.tab._observe = Some(cx.observe(&shared, |viewer, _, cx| viewer.shared_changed(cx)));
        self.tab._scan_progress = Some(cx.subscribe(
            &shared,
            |viewer, _, _: &document::ScanProgressChanged, cx| viewer.scan_progress_changed(cx),
        ));
        self.tab._draft_receipt = Some(cx.subscribe(
            &shared,
            |viewer, _, event: &document::DraftReceiptChanged, cx| {
                viewer.draft_receipt_changed(event, cx);
            },
        ));
        self.tab.shared = Some(shared);
        self.tab.attached = true;
        crate::assistant::runtime::schedule_retire_documents(cx);
    }

    pub(super) fn implicit_open(&self) -> bool {
        self.tab.silent.is_some() || self.tab.slept_at.is_some() || self.owner().is_none()
    }

    pub(super) fn joins_admitted_owner(
        &self,
        grant: &crate::application::grant::Grant,
        cx: &gpui::App,
    ) -> bool {
        self.owner().is_none() && document::find(grant, self.tab.from_disk, cx).is_some()
    }

    /// Joins the opened document to its shared owner and applies the view it starts at: the seed's (a
    /// restored session or a moved tab), else the recent position, else the defaults.
    pub(super) fn attach(&mut self, digests: Option<&session::Digests>, cx: &mut Context<Self>) {
        let slept_at = self.tab.slept_at.take();
        let Some(document) = &self.document else {
            return;
        };
        // Another program changed the file while this tab was cold. The annotations and the undo
        // history of the old version do not fit the new pages, so the file opens as a new document.
        let replaced = slept_at.is_some_and(|rev| {
            let Some(owner) = self.shared() else {
                return rev != document.revision;
            };
            let doc = owner.read(cx);
            (rev != document.revision || doc.changed_on_disk(&document.grant))
                && !(doc.shows(&document.grant) && doc.matches_content(digests))
        });
        let mut replaced_all_key = None;
        if replaced {
            let old_key = self.doc_key(cx);
            let old_shared = self.owner().cloned();
            let history = std::mem::take(&mut self.tab.history);
            self.detach(false, cx);
            if let Some(old_key) = old_key {
                let last_view = old_shared
                    .as_ref()
                    .is_none_or(|shared| shared.read(cx).views() == 0);
                if last_view {
                    replaced_all_key = Some(old_key);
                } else {
                    super::search_all::AllSearch::on_viewer_closed(
                        old_key,
                        cx.entity_id(),
                        false,
                        cx,
                    );
                }
            }
            self.tab.history = history;
            self.reset_editor(cx);
            self.rail.selection = Default::default();
        }
        let Some(document) = &self.document else {
            return;
        };
        if !self.tab.attached || !self.tab.opened_ok {
            let grant = document.grant.clone();
            let from_disk = std::mem::take(&mut self.tab.from_disk);
            let group = self.tab.restore_group.take();
            let shared = self
                .tab
                .shared
                .clone()
                .or_else(|| {
                    let owner = group.as_ref()?.owner.borrow().as_ref()?.upgrade()?;
                    owner
                        .read(cx)
                        .matches_opening(&grant, digests)
                        .then_some(owner)
                })
                .or_else(|| match digests {
                    Some(_) => document::find_checked(&grant, from_disk, digests, cx),
                    None => document::find(&grant, from_disk, cx),
                })
                .unwrap_or_else(|| {
                    let edits = document.edits.clone();
                    let revision = document.revision.to_string();
                    let path = grant.path.clone();
                    let shared = cx.new(|cx| SharedDocument::new(path, revision, edits, cx));
                    session::register(&shared, cx);
                    shared
                });
            let pages: std::sync::Arc<[crate::layout::PageBox]> = document.pages.clone().into();
            let joins_at = self.tab.joins_at;
            shared.update(cx, |shared, cx| {
                shared.adopt_grant(&grant);
                if shared.views() == 0 {
                    let pending = self.tab.pending_view.as_ref().filter(|_| !replaced);
                    shared.start_scan_review(
                        pending.and_then(|v| v.scan_review.clone()),
                        &document.revision,
                    );
                }
                if joins_at.is_none_or(|generation| generation == shared.generation) {
                    shared.set_pages(pages);
                    shared.import(cx);
                }
            });
            if let Some(group) = group {
                *group.owner.borrow_mut() = Some(shared.downgrade());
                for peer in group.pending.take() {
                    if peer.entity_id() != cx.entity_id() {
                        let _ = peer.update(cx, |view, cx| view.join_pending_view(&shared, cx));
                    }
                }
            }
            let explicit = !self.tab.attached && self.tab.pending_view.is_none();
            if !self.tab.attached {
                // Another pane can take or commit a recovered draft while this tab opens.
                // Read it at attachment. A moved tab already carries its own editor.
                if self.tab.pending_notes.is_empty() {
                    self.tab.pending_notes = shared.read(cx).notes_for(&self.tab.id);
                }
                self.bind_owner(shared, cx);
            }
            // A recovered, transferred or linked view continues an existing tab.
            // Only an explicit open should repopulate a cleared Recent list.
            if explicit
                && let Some(shared) = self.shared().map(|shared| shared.read(cx))
                && let Some(path) = shared.saved_path()
            {
                // The view of a protected PDF reads its decrypted copy, not the file.
                let now = shared.version().map_or_else(|| grant.fact(), str::to_owned);
                if let Some(view) = session::reading_view(path, &now, cx)
                    && view.fits(self.pages().len())
                {
                    self.tab.pending_view = Some(ViewState::from_reading(view));
                }
                self.tab.record_recent = true;
            }
        }
        let (edits, lease) = self.tab.shared.as_ref().map_or((None, None), |shared| {
            let shared = shared.read(cx);
            let lease = self
                .document
                .as_ref()
                .and_then(|doc| shared.lease_for(&doc.grant.path));
            (shared.edits.clone(), lease)
        });
        if let Some(document) = &mut self.document {
            if document.lease.is_none() {
                document.lease = lease;
            }
            document.project(edits);
        }
        self.hide_edited_label();
        // ED-34 (C9): a whiteboard opens with the draw tool armed.
        if self.is_whiteboard(cx) && self.editor.tool.is_none() {
            self.hand = false;
            self.editor.tool = Some(super::editor::Tool::Draw);
            self.record(json!({"event": "whiteboard-draw-armed"}));
            // Its tools are in the Annotations panel.
            if self.tab.sidebar.is_none() {
                self.sidebar_mut(cx).panel = Panel::Annotations;
            }
        }
        if let Some(view) = self.tab.pending_view.take() {
            let count = self.pages().len().max(1);
            self.page = view.page.clamp(1, count);
            self.zoom = view.zoom;
            self.rotation = view.rotation;
            self.continuous = view.continuous;
            self.view_mode = view.view_mode;
            self.right_to_left = view.right_to_left;
            self.margins.on = view.hide_margins;
            self.tab.anchor = view.anchor;
            if view.scan {
                self.scan_restore(cx);
            }
            if let Some(chats) = view.chats {
                let owner = crate::assistant::chat::DocumentTab::of(self.tab.id.clone(), self, cx);
                crate::assistant::runtime::restore_chats(&owner, chats, cx);
            }
            if let Some((_, panel)) = view.panels.sidebar {
                let (text, scope) = view.query;
                match &mut self.tab.sidebar {
                    // A reopen keeps the sidebar as it is now, with its focus handles, so the page
                    // list or the results list keeps the keyboard (M18). Results named the old
                    // bytes; the search runs again.
                    Some(sidebar) if self.tab.reopening => sidebar.found = None,
                    // A tab that wakes up asks for its own again.
                    Some(sidebar) => {
                        sidebar.text = text;
                        sidebar.panel = panel;
                        sidebar.search_scope = scope;
                        self.resume_search(cx);
                    }
                    None => {
                        let mut sidebar = Sidebar::new(text, cx);
                        sidebar.panel = panel;
                        sidebar.search_scope = scope;
                        self.tab.sidebar = Some(sidebar);
                        if let Some(search) = view.search {
                            self.repeat_search(search, cx);
                        }
                    }
                }
                if self.in_all_search() {
                    self.ensure_all_search_observed(cx);
                }
            }
        } else if self
            .shared()
            .is_some_and(|doc| doc.read(cx).scan.made.is_some())
        {
            self.zoom = Zoom::FitHeight;
        } else if self.is_whiteboard(cx) {
            // Match Stable's `resolveWholePageFit` (`useWorkspaceViewerDefaults.ts`):
            // a fresh portrait A4 whiteboard opens showing the whole page (`FitHeight`
            // on desktop viewports) instead of zooming in to Fit Width (~307%).
            self.zoom = whiteboard_initial_zoom(self.zoom, self.viewport);
        }
        let all_search_changed = self.notify_all_search_document_ready(replaced_all_key, cx);
        if all_search_changed {
            self.tab.pending_all_jump = None;
        } else if let Some(pending) = self.tab.pending_all_jump.take() {
            self.apply_pending_all_jump(pending, cx);
        }
        if !self.tab.pending_notes.is_empty() {
            let mut fields = std::mem::take(&mut self.tab.pending_fields).into_iter();
            for note in std::mem::take(&mut self.tab.pending_notes) {
                self.editor.restore_note(note, fields.next(), cx);
            }
            self.follow_note_draft(None, cx);
            self.hide_edited_label();
        }
        self.tab.restoring = None;
        let was_reopening = std::mem::replace(&mut self.tab.reopening, false);
        self.tab.opened_ok = true;
        crate::application::update::page_ready(cx);
        if !self.tab.settled {
            self.tab.settled = true;
            cx.emit(TabEvent::Ready { ok: true });
        }
        if was_reopening {
            cx.defer(|cx| session::update_restart_reopen_finished(true, cx));
        }
    }

    pub(super) fn report_open_failure(
        &mut self,
        key: &'static str,
        path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = path {
            self.record(json!({"event": "open-failed", "error": key}));
            cx.emit(TabEvent::FileOpenFailed { key, path });
        } else {
            self.open_error(key, None, cx);
        }
    }

    /// The view's open failed. A tab that was moving or restoring answers its window.
    pub(super) fn open_failed(&mut self, cx: &mut Context<Self>) {
        self.all_search_open_failed(cx);
        self.tab.pending_all_jump = None;
        self.tab.pending_view = None;
        let was_reopening = std::mem::replace(&mut self.tab.reopening, false);
        if !self.tab.settled {
            self.tab.settled = true;
            self.tab.opened_ok = false;
            cx.emit(TabEvent::Ready { ok: false });
        }
        if was_reopening {
            cx.defer(|cx| session::update_restart_reopen_finished(false, cx));
        }
    }

    fn shared_changed(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        self.shared_changed_count
            .set(self.shared_changed_count.get() + 1);
        self.sync_whiteboard_flow(cx);
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (edits, generation, (path, lease), moved) = {
            let shared = shared.read(cx);
            if shared.directory().is_some() {
                // The tab has work of its own now; the lost work is offered beside it.
                self.tab.lost_work = None;
            }
            self.editor.release_moved_note(&self.tab.id, shared);
            let moved = if shared.generation == self.tab.generation {
                Ok(None)
            } else {
                shared.moves_since(self.tab.generation)
            };
            // A page hit belongs to the bytes still on screen. Only attach the new
            // history once those bytes have reopened with the new page order.
            let edits = if matches!(moved, Ok(None)) {
                shared.edits.clone()
            } else {
                self.cancel_annotation();
                if let Some(before) = self.document.as_ref().and_then(|doc| doc.edits.as_ref()) {
                    self.editor.follow_page_targets(
                        before,
                        shared.edits.as_ref(),
                        moved.as_ref().ok().and_then(Option::as_ref),
                    );
                }
                None
            };
            (edits, shared.generation, shared.view_source(), moved)
        };
        self.end_dropped_commit(cx);
        self.invalidate_optimize(cx);
        self.refresh_pdf(false, cx);
        let was_editable = self.editable();
        if let Some(document) = &mut self.document {
            if generation != self.tab.generation
                && let Some(edits) = &edits
            {
                document.settle(edits, generation);
            }
            document.project(edits);
        }
        if let Some(super::controls::Choice::Bookmark(target, _)) =
            self.controls.menu_choice_matching(
                |choice| matches!(choice, super::controls::Choice::Bookmark(..)),
                cx,
            )
            && self.bookmark_target_path(&target, cx).is_none()
        {
            self.controls.mark_menu_stale();
        }
        if matches!(moved, Ok(None)) {
            self.follow_note_draft(None, cx);
        } else {
            self.sync_note_lock(cx);
        }
        self.hide_edited_label();
        self.rested = false;
        if !was_editable
            && self.editable()
            && let Some(edits) = self.document.as_ref().and_then(|doc| doc.edits.as_ref())
        {
            self.record(json!({"event": "annotations-read", "count": edits.saved_count()}));
        }
        if generation != self.tab.generation && !self.tab.reopening {
            if !matches!(moved, Ok(None)) {
                // C3: close any open menu when the document's page set changes.
                self.controls.mark_menu_stale();
            }
            if let Some(cold) = &mut self.tab.cold {
                // Keep a cold background tab asleep: update its target path,
                // generation, selection, and view so it resumes cleanly when activated.
                self.tab.generation = generation;
                cold.path = path;
                cold.revision = None;
                cold.search_source = None;
                let append =
                    Self::blank_insert_anchor(self.tab.blank_insert.take(), generation, &moved);
                match &moved {
                    Ok(Some(map)) => {
                        Self::follow(&mut cold.view, &mut self.tab.history, map);
                        super::pages::follow(&mut cold.selection, map);
                    }
                    Ok(None) => {}
                    Err(document::Forgotten) => {
                        cold.selection = Default::default();
                    }
                }
                if let Some(anchor) = append {
                    cold.view.go_to(anchor);
                }
                self.invalidate_all_search_entry(cx);
            } else if self.tab.silent.is_some() {
                self.tab.generation = generation;
                self.options.file = Some(path);
                if let (Some(view), Ok(Some(map))) = (&mut self.tab.pending_view, &moved) {
                    Self::follow(view, &mut self.tab.history, map);
                }
            } else if self.retained_output() {
                self.tab.generation = generation;
                self.tab.reopening = true;
                self.invalidate_all_search_entry(cx);
                self.start_open(path, cx);
            } else {
                self.invalidate_all_search_entry(cx);
                self.reopen(path, lease, generation, moved, cx);
            }
            self.refresh_review(cx);
        }
        self.sync_loading_delays(cx);
        self.scan_take_output(cx);
        self.resume_ocr_save(cx);
        cx.notify();
    }

    /// Repaints only when this view is visible and actually displaying scan progress (either in
    /// the Scan Cleanup workspace or in a close-confirmation prompt naming the running job).
    fn scan_progress_changed(&mut self, cx: &mut Context<Self>) {
        if self.pane_visible
            && (self.scan_open()
                || self.controls.closing.is_some()
                || self.controls.confirming_close())
        {
            #[cfg(test)]
            self.scan_progress_notify_count
                .set(self.scan_progress_notify_count.get() + 1);
            cx.notify();
        }
    }

    fn draft_receipt_changed(
        &mut self,
        event: &document::DraftReceiptChanged,
        cx: &mut Context<Self>,
    ) {
        let clear = self.tab.lost_work.is_some()
            && self
                .shared()
                .is_some_and(|shared| shared.read(cx).directory().is_some());
        if clear {
            self.tab.lost_work = None;
        }
        if clear || event.refresh || self.controls.confirming_close() || self.save_hangs(cx) {
            cx.notify();
        }
    }

    /// The generation of the document's bytes this view shows. It moves when the view has read new bytes,
    /// so page commands chosen before then name the pages where they were (T3).
    pub(crate) fn shown_generation(&self) -> u64 {
        self.tab.generation
    }

    #[cfg(test)]
    pub(super) fn begin_reopen_for_test(&mut self) {
        self.tab.reopening = true;
    }

    #[cfg(test)]
    pub(super) fn finish_reopen_for_test(&mut self, generation: u64) {
        self.tab.reopening = false;
        self.tab.generation = generation;
    }

    /// The document has newer bytes than this view shows, and nothing reads them: a reopen failed.
    pub(super) fn missed_reopen(&self, cx: &gpui::App) -> bool {
        !self.tab.reopening
            && self
                .shared()
                .is_some_and(|shared| shared.read(cx).generation != self.tab.generation)
    }

    pub(super) fn retry_reopen(&mut self, cx: &mut Context<Self>) {
        self.editor.feedback_key("");
        self.shared_changed(cx);
    }

    /// The document's bytes changed (a Save, or a working revision after a refused publication): this
    /// view reopens them, those of `generation`, where it is.
    fn reopen(
        &mut self,
        path: PathBuf,
        lease: Option<std::sync::Arc<crate::store::lease::ReadLease>>,
        generation: u64,
        moved: Result<Option<PageMap>, document::Forgotten>,
        cx: &mut Context<Self>,
    ) {
        self.tab.reopening = true;
        self.margins.moved = !matches!(moved, Ok(None));
        let mut view = self.capture_view();
        self.tab.reopen_at = Some(self.scroll)
            .filter(|scroll| scroll.slack != Default::default() && matches!(moved, Ok(None)));
        let append = Self::blank_insert_anchor(self.tab.blank_insert.take(), generation, &moved);
        if !matches!(moved, Ok(None)) && self.scan_open() {
            self.scan_drop_gestures();
        }
        use futures::FutureExt as _;
        let readers = cx.global::<session::Session>().readers.clone();
        let executor = cx.background_executor().clone();
        let linked = self
            .shared()
            .filter(|doc| lease.is_none() && matches!(moved, Ok(None)) && doc.read(cx).views() > 1);
        let start = move || {
            #[cfg(test)]
            let gate = readers.take_open_gate();
            async move {
                #[cfg(test)]
                if let Some(gate) = gate {
                    gate.await.unwrap_or(Ok(()))?;
                }
                files::run(path.clone(), &executor, move || {
                    Opened::open(path, None, readers, lease)
                })
                .await
            }
        };
        let open = if let Some(doc) = linked {
            let common = doc.update(cx, |doc, _| {
                if let Some(open) = doc.reopening.as_ref().and_then(|weak| weak.upgrade()) {
                    return open;
                }
                let open = start()
                    .map(|r| r.map(|o| Rc::new(RefCell::new(o))))
                    .boxed_local()
                    .shared();
                doc.reopening = open.downgrade();
                open
            });
            common
                .map(|r| r.map(|o| o.borrow_mut().for_view()))
                .left_future()
        } else {
            start().right_future()
        };
        cx.spawn(async move |this, cx| {
            let opened = open.await;
            let _ = this.update(cx, |viewer, cx| match opened {
                Ok(opened) => {
                    // The same document: its page list keeps the pages chosen, wherever the change put
                    // them (M18). A page the change removed leaves the selection. When where they went
                    // is no longer known, none stays chosen (T2).
                    let mut selection = std::mem::take(&mut viewer.rail.selection);
                    match &moved {
                        Ok(Some(map)) => {
                            super::pages::follow(&mut selection, map);
                            Self::follow(&mut view, &mut viewer.tab.history, map);
                            if let Some(anchor) = append {
                                view.go_to(anchor);
                            }
                        }
                        Ok(None) => {}
                        Err(document::Forgotten) => {
                            selection = Default::default();
                            viewer.editor.feedback_key("errors.pageOps.changed");
                        }
                    }
                    // V-R07 / ED-14 / D33: carry painted tiles across reopen only when
                    // page identity is proven (`Ok(Some(map))` via `PageMap::map` or `Ok(None)`).
                    let was_open = matches!(viewer.status, Status::Open);
                    let settling = viewer
                        .document
                        .as_mut()
                        .map(|doc| std::mem::take(&mut doc.settling));
                    let pictures = viewer.document.as_ref().map(|doc| doc.pictures.take());
                    let old_tiles = viewer.close_session_for_reopen();
                    viewer.next_document += 1;
                    viewer.tab.pending_view = Some(view);
                    // What the reader searched or cleared while the new bytes opened counts.
                    let repeat = viewer.search_to_repeat();
                    viewer.opened(viewer.next_document, Ok(opened), cx);
                    if let (Some(mut pictures), Some(doc)) = (pictures, viewer.document.as_mut()) {
                        pictures.reset_reads();
                        doc.pictures = pictures.into();
                    }
                    if let (Ok(None), Some(settling), Some(doc)) =
                        (&moved, settling, viewer.document.as_mut())
                    {
                        doc.keep_settling(settling);
                    }
                    if let (Some(mut old_tiles), Some(doc)) = (old_tiles, viewer.document.as_mut())
                    {
                        match &moved {
                            Ok(map) => {
                                let new_pages = doc.pages.len();
                                let draining = doc.tiles.adopt_stand_ins(
                                    old_tiles,
                                    doc.id,
                                    map.as_ref(),
                                    new_pages,
                                    &mut viewer.ledger,
                                );
                                if draining.draining() > 0 {
                                    viewer.closing.push(draining);
                                }
                                if doc.tiles.len() > 0 || (was_open && map.is_none()) {
                                    // Stand-ins cover the viewport immediately (or the same
                                    // document reopened after a Save): skip the initial
                                    // "Opening document..." overlay and keep status-bar metrics.
                                    viewer.status = Status::Open;
                                }
                            }
                            Err(document::Forgotten) => {
                                // Identity unproven beyond the 32 kept move maps: adopt nothing.
                                old_tiles.close(&mut viewer.ledger);
                                if old_tiles.draining() > 0 {
                                    viewer.closing.push(old_tiles);
                                }
                            }
                        }
                    }
                    viewer.rail.selection = selection;
                    viewer.tab.generation = generation;
                    if let Some(shared) = viewer.shared().cloned()
                        && let Some(document) = &viewer.document
                    {
                        let pages = document.pages.clone().into();
                        shared.update(cx, |doc, cx| doc.reopened_pages(generation, pages, cx));
                    }
                    let new_pages = viewer.pages().len() as u32;
                    viewer.follow_note_draft(Some(&moved), cx);
                    viewer.scan_follow_pages(&moved, new_pages, cx);
                    viewer.refresh_review(cx);
                    viewer.record(json!({"event": "reopened", "page": viewer.page,
                        "pageSelection": viewer.rail.selection.iter().collect::<Vec<_>>()}));
                    if let Some(repeat) = repeat {
                        viewer.repeat_search(repeat, cx);
                    }
                    viewer.resume_ocr_save(cx);
                    // A change made while this one was read: read it too.
                    if viewer
                        .shared()
                        .is_some_and(|shared| shared.read(cx).generation != generation)
                    {
                        viewer.shared_changed(cx);
                    }
                }
                Err(error) => {
                    let was_reopening = std::mem::replace(&mut viewer.tab.reopening, false);
                    if matches!(moved, Ok(None)) {
                        viewer.reopen_failed(error.to_string(), cx);
                    } else {
                        viewer.editor.disarm();
                        viewer.editor.feedback_key("errors.pageOps.changed");
                    }
                    if was_reopening {
                        cx.defer(|cx| session::update_restart_reopen_finished(false, cx));
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The tab closes for good: the view lets its document go, remembering where the reader left it.
    pub fn release(&mut self, cx: &mut Context<Self>) {
        self.remember(cx);
        self.close(cx);
        self.retire_tab_images(cx);
    }

    /// Release after confirming every discard in the close request. A
    /// transfer uses release() instead and retains this tab's draft.
    pub fn close_confirmed(&mut self, cx: &mut Context<Self>) {
        self.remember(cx);
        // A Save that is left behind: what is written beside it stays as it is, with the open note.
        let leaves_save = self.save_hangs(cx);
        // The last view also confirmed discarding the current review draft. PDF Save cannot write it.
        let has_review =
            (self.shared()).is_some_and(|shared| shared.read(cx).review.pending().is_some());
        let discard = (self.unsaved(cx) || has_review) && !leaves_save;
        if !leaves_save {
            self.discard_open_note(cx);
        }
        self.close_document(discard, cx);
        self.retire_tab_images(cx);
    }

    /// Drops an open note composition whose discard the user already confirmed.
    pub(crate) fn discard_open_note(&mut self, cx: &mut Context<Self>) {
        if self.editor.composing() {
            self.reset_editor(cx);
            self.sync_note(cx);
        }
    }

    /// Lets the view's share of its document go. A seed's document, not yet attached, stays for the open.
    pub(super) fn detach(&mut self, discarded: bool, cx: &mut Context<Self>) {
        self.close_optimize();
        self.tab.cold = None;
        self.tab.blank_insert = None;
        self.controls.undo_notice = None;
        self.controls.mark_menu_stale();
        if !std::mem::take(&mut self.tab.attached) {
            return;
        }
        self.tab._observe = None;
        self.tab._scan_progress = None;
        self.tab._draft_receipt = None;
        if let Some(shared) = self.tab.shared.take() {
            let view = cx.weak_entity();
            shared.update(cx, |shared, cx| {
                shared.release_cards(view.entity_id());
                shared.leave_scan(&view, cx);
                shared.detach_tab(&self.tab.id, discarded, cx);
            });
        }
        self.tab.history = History::default();
        self.tab.sidebar = None;
        self.tab.settle_mark = None;
        self.tab.settle_task = None;
        crate::assistant::runtime::schedule_retire_documents(cx);
    }

    /// The version is the document's own, and this view still shows its pages in an older order.
    fn shows_older_pages(&self, shared: &SharedDocument) -> bool {
        shared.generation != self.tab.generation
            && !matches!(shared.moves_since(self.tab.generation), Ok(None))
    }

    pub(super) fn remember(&self, cx: &gpui::App) {
        let Some(document) = &self.document else {
            return;
        };
        if self.geometry.is_none() || !session::persists(cx) {
            return;
        }
        let opened = || Some(document.grant.fact());
        let shared = self.shared().map(|shared| shared.read(cx));
        if shared.is_some_and(|shared| self.shows_older_pages(shared)) {
            return;
        }
        let (path, version) = match shared {
            Some(shared) => (
                shared.published_path(),
                shared.version().map(str::to_owned).or_else(opened),
            ),
            None => (Some(document.grant.path.as_path()), opened()),
        };
        let (Some(path), Some(version)) = (path, version) else {
            return;
        };
        let v = self.capture_view();
        session::remember_view(
            path,
            &version,
            ReadingView {
                current_page: v.page,
                page_count: self.pages().len().max(1),
                zoom: self.scale(self.viewport),
                zoom_mode: zoom_mode(v.zoom).into(),
                view_mode: ReadingMode {
                    name: v.view_mode.as_str().into(),
                    right_to_left: v.right_to_left,
                    hide_margins: v.hide_margins,
                },
                continuous_scroll: v.continuous,
                view_rotation: v.rotation,
                anchor: v.anchor,
            },
            cx,
        );
    }

    pub(super) fn history_key(&self, cx: &gpui::App) -> Option<u64> {
        self.shared().map(|shared| shared.read(cx).key)
    }

    pub(super) fn displayed_box(&self, number: usize) -> Option<crate::layout::PageBox> {
        let mut page = *self.pages().get(number.checked_sub(1)?)?;
        page.rotation = (page.rotation + self.rotation) % 360;
        Some(page)
    }

    pub(super) fn history_anchor(&self) -> navigation::Position {
        let page = self.page;
        let sheet = self.live_anchor().page;
        let point = self.reading_point(sheet, false);
        let inside = point.map_or([false; 2], |p| {
            let bounds = self.pages()[sheet - 1].view_box;
            [0, 1].map(|i| (bounds[i]..=bounds[i + 2]).contains(&p[i]))
        });
        navigation::Position {
            page,
            sheet,
            point,
            inside,
        }
    }

    /// After each frame: the first resting place of an open, and a settle one second after the reader
    /// stops moving (`VIEW_NAVIGATION_HISTORY_SETTLE_MS`).
    pub(super) fn navigation_tick(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.history_key(cx) else {
            return;
        };
        let total = self.pages().len();
        if self.geometry.is_none() || total == 0 {
            return;
        }
        if self.tab.history.needs_rest(key) {
            let live = self.history_anchor();
            self.tab.history.initial(key, live);
        }
        let mark = (
            key,
            self.page,
            self.scroll.left.round() as i64,
            self.scroll.top.round() as i64,
            self.scale(self.viewport).to_bits(),
        );
        if self.tab.settle_mark == Some(mark) {
            return;
        }
        self.tab.settle_mark = Some(mark);
        // Replacing the owned Task cancels any earlier debounce wait so an idle
        // view settles once and paints zero times afterward.
        self.tab.settle_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(navigation::SETTLE).await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.tab.settle_task = None;
                if let Some(key) = viewer.history_key(cx)
                    && viewer.geometry.is_some()
                {
                    let live = viewer.history_anchor();
                    let rows = viewer.navigation_rows();
                    viewer.tab.history.settle(key, live, rows, Distance::Far);
                    viewer.remember(cx);
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn can_navigate(&self, step: Step, cx: &gpui::App) -> bool {
        self.tab.history.can(
            self.history_key(cx),
            step,
            self.history_anchor(),
            self.navigation_rows(),
        )
    }

    /// The page Back leads to.
    pub(super) fn back_target(&self, cx: &gpui::App) -> Option<usize> {
        self.tab.history.target(
            self.history_key(cx),
            Step::Back,
            self.history_anchor(),
            self.navigation_rows(),
        )
    }

    pub(super) fn navigation_rows(&self) -> navigation::Rows {
        navigation::Rows {
            mode: self.view_mode,
            total: self.pages().len(),
        }
    }

    /// Back or Forward (A10, A11): the semantic anchor of the entry, in this tab only. Zoom stays.
    pub(super) fn navigate(&mut self, step: Step, cx: &mut Context<Self>) {
        let Some(key) = self.history_key(cx) else {
            return;
        };
        let live = self.history_anchor();
        let rows = self.navigation_rows();
        let Some(target) = self.tab.history.step(key, step, live, rows) else {
            return;
        };
        self.clear_quiet();
        self.wheel.fence(&mut self.scroll);
        let before = self.scroll;
        let mut anchor = Anchor::page_start(target.sheet);
        if let (Some(point), Some(page)) = (target.point, self.displayed_box(target.sheet)) {
            let clamped = [0, 1].map(|i| {
                if target.inside[i] {
                    point[i].clamp(page.view_box[i], page.view_box[i + 2])
                } else {
                    point[i]
                }
            });
            let [x, y] = crate::pilot_edit::geometry::marker_point(page, clamped);
            // A turn can put the saved gutter beyond the trailing edge. As with
            // a crop, show that edge at the far side of the viewport.
            anchor.page_x_fraction = x.min(1.);
            anchor.page_y_fraction = y.min(1.);
            anchor.viewport_x_fraction = if x >= 1. { 1. } else { 0. };
            anchor.viewport_y_fraction = if y >= 1. { 1. } else { 0. };
            anchor.affinity = crate::layout::Affinity::Center;
        }
        self.position_anchor(
            super::NavigationTarget {
                page: target.page,
                ..anchor.into()
            },
            None,
        );
        self.record(
            json!({"event": "navigate", "step": format!("{step:?}"), "page": target.page,
            "sheet": target.sheet, "fromPage": live.page, "fromSheet": live.sheet,
            "distancePx": (self.scroll.left - before.left).hypot(self.scroll.top - before.top),
            "pageY": anchor.page_y_fraction}),
        );
        cx.notify();
    }

    /// This tab's part of the sidebar, made when it is first needed.
    pub(super) fn sidebar_mut(&mut self, cx: &mut gpui::App) -> &mut Sidebar {
        self.tab
            .sidebar
            .get_or_insert_with(|| Sidebar::new(String::new(), cx))
    }

    /// The panel the sidebar shows, or would show, for this tab.
    pub(super) fn sidebar_panel(&self) -> Panel {
        self.tab
            .sidebar
            .as_ref()
            .map_or_else(Panel::default, |s| s.panel)
    }

    pub(super) fn panel_open(&self, panel: Panel) -> bool {
        self.sides.sidebar_open() && self.sidebar_panel() == panel
    }

    fn without_document(&self, cx: &gpui::App) -> bool {
        self.is_tool_page()
            || self.keeping_start_while_opening(cx)
            || (self.document.is_none()
                && !self.is_cold()
                && !matches!(self.status, Status::Opening | Status::Presenting))
    }

    /// Whether the page shown here has nothing for the sidebar to show.
    pub(super) fn without_sidebar(&self, cx: &gpui::App) -> bool {
        self.scan_open() || self.without_document(cx)
    }

    /// Whether the Assistant stands beside this view when it is in use, by the sidebar's rule.
    pub(crate) fn assistant_shown(&self, cx: &gpui::App) -> bool {
        self.sides.assistant_open()
            && crate::assistant::runtime::enabled(cx)
            && (self.tab.context.is_split || !self.without_document(cx))
    }

    /// Whether the sidebar stands beside this view when it is in use. Alone in its window, a page
    /// without a document takes the whole width.
    pub(crate) fn sidebar_shown(&self, cx: &gpui::App) -> bool {
        self.sides.sidebar_open() && (self.tab.context.is_split || !self.without_sidebar(cx))
    }

    /// Opens or closes the sidebar of the window.
    pub(super) fn turn_sidebar(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.sides.sidebar.replace(open) == open {
            return;
        }
        let query = self.tab.sidebar.as_ref().map(|s| s.text.as_str());
        let line = json!({"event": "sidebar", "open": open, "panel": format!("{:?}", self.sidebar_panel()),
            "query": query.unwrap_or_default(), "selected": self.page, "page": self.page});
        self.record(line);
        self.search_visibility_changed(cx);
        cx.emit(TabEvent::SidebarTurned);
        cx.notify();
    }

    /// Hides or shows the sidebar; its query, selection and the reading position stay.
    pub(crate) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_inline_editors(window, cx);
        let open = !self.sides.sidebar_open();
        if open {
            self.focus_panel(window, cx);
        } else {
            window.focus(&self.focus, cx);
        }
        self.turn_sidebar(open, cx);
    }

    /// Gives the keyboard to the panel the sidebar shows, as it opens.
    pub(super) fn focus_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = match self.sidebar_panel() {
            Panel::Pages => self.sidebar_mut(cx).focuses.rail.clone(),
            Panel::Annotations | Panel::Attachments => self.focus.clone(),
            Panel::Bookmarks => self.sidebar_mut(cx).focuses.outline.clone(),
            Panel::Search => self.query_field(cx).focus_handle(cx),
        };
        window.focus(&focus, cx);
    }

    /// The field of the Search panel, made when it is first needed.
    fn query_field(&mut self, cx: &mut Context<Self>) -> Entity<Field> {
        let sidebar = self.sidebar_mut(cx);
        if sidebar.query.is_none() {
            let text = sidebar.text.clone();
            let strings = &cx.global::<Settings>().active.strings;
            let label = strings.text("sidebar.search").to_owned();
            sidebar.query = Some(Self::new_query_field(&text, label, cx));
        }
        sidebar.query.clone().expect("made above")
    }

    pub(super) fn sidebar_jump(&mut self, page: usize, cx: &mut Context<Self>) {
        self.input("sidebar", json!({"page": page}));
        self.explicit_jump(page, cx);
        cx.notify();
    }

    pub(super) fn search_jump(&mut self, page: usize, cx: &mut Context<Self>) {
        self.clear_quiet();
        self.wheel.fence(&mut self.scroll);
        if let Some(key) = self.history_key(cx) {
            let live = self.history_anchor();
            self.tab
                .history
                .search_jump(key, live, self.navigation_rows());
        }
        // Text can still be placed on the held picture from the previous jump.
        let current_row = self.continuous || self.navigation_rows().same(self.page, page);
        let local = self.geometry_page(page).saturating_sub(1);
        let visible = current_row
            && self.geometry.as_ref().is_some_and(|g| {
                g.page_rects
                    .get(local)
                    .is_some_and(|r| g.visible_area(r, self.scroll, 0.) > 0.)
            });
        if !current_row
            && self
                .document
                .as_ref()
                .and_then(|d| d.text.placement(page))
                .is_some()
        {
            // A → B → A before paint: A still owns the last prepared scroll.
            self.hold_for_jump(page);
            self.land(page, |v| {
                v.geometry = Some(v.layout(v.viewport, v.scale_factor));
                v.scroll = v.last_scroll;
            });
        } else if !visible {
            self.position_page(page);
        }
        cx.notify();
    }

    /// A link's destination: an explicit jump that Back returns from (AT02).
    pub(super) fn follow_link(&mut self, page: usize, cx: &mut Context<Self>) {
        self.explicit_jump(page, cx);
        cx.notify();
    }

    /// A jump to the top of `page` that Back returns from.
    pub(super) fn explicit_jump(&mut self, page: usize, cx: &gpui::App) {
        let count = self.pages().len();
        if count > 0 {
            self.explicit_anchor(Anchor::page_start(page.clamp(1, count)), None, cx);
        }
    }

    /// Number of pages in the open document, or 0 when none is loaded.
    pub fn page_count(&self) -> usize {
        self.pages().len()
    }

    /// Printed page labels of the open document, or empty default when none are defined.
    pub fn page_labels(&self) -> crate::page_labels::PageLabels {
        self.document
            .as_ref()
            .map(|doc| doc.labels.clone())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn set_page_labels_for_test(&mut self, labels: crate::page_labels::PageLabels) {
        if let Some(doc) = self.document.as_mut() {
            doc.labels = labels;
        }
    }

    /// Follows a one-based page reference (such as a clickable reference in an
    /// assistant answer) when this tab still shows `expected_document` and
    /// `page` exists, recording the jump so Back returns to the prior spot.
    pub fn follow_page_reference(
        &mut self,
        expected_document: u64,
        page: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let current_document = self.owner().map(|shared| shared.read(cx).key);
        if current_document != Some(expected_document) {
            return false;
        }
        let count = self.pages().len();
        if self.document.is_none() || page == 0 || page > count {
            return false;
        }
        self.follow_link(page, cx);
        true
    }

    /// Opens the sidebar on `panel`.
    pub(super) fn open_panel(&mut self, panel: Panel, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sides.sidebar_open() {
            self.toggle_sidebar(window, cx);
        }
        if self.sidebar_panel() != panel {
            self.show_sidebar_panel(panel, window, cx);
        }
    }

    /// Opens the sidebar on the Search tab with its query focused and selected (Ctrl+F).
    pub(super) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_panel(Panel::Search, window, cx);
        self.focus_panel(window, cx);
        self.query_field(cx)
            .update(cx, |field, cx| field.select_everything(window, cx));
    }

    pub(super) fn cancel_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_visible() {
            return;
        }
        if self.cancel_search_run(cx) {
            return;
        }
        if self.in_all_search() {
            self.leave_all_search(cx);
        }
        self.run_search("", cx);
        self.turn_sidebar(false, cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(crate) fn pane(&self) -> gpui::Size<Pixels> {
        self.pane
    }

    /// The host hands over the pane's size before it renders the view, so the first frame after
    /// a split, a resize or a closed panel is laid out for the size it is drawn at.
    pub(crate) fn set_pane(&mut self, pane: gpui::Size<Pixels>) {
        self.pane = pane;
    }

    /// The pane's width, or the window's for a view without a host.
    pub(super) fn effective_pane_width(&self, window: &Window) -> f32 {
        let width = f32::from(self.pane.width);
        if width > 0.0 {
            width
        } else {
            f32::from(window.viewport_size().width)
        }
    }

    pub(crate) fn sidebar_sash_id(&self) -> gpui::ElementId {
        ("sidebar-resize-sash", self.sides.sash.0).into()
    }

    pub(super) fn sidebar_dragging(&self, cx: &gpui::App) -> bool {
        ui::Sash::is_dragging(self.sidebar_sash_id(), cx)
    }

    /// Where the sidebar stands in a window body of this size with `columns` of halves side by side.
    pub(crate) fn sidebar_place(
        &self,
        body: gpui::Size<Pixels>,
        columns: usize,
        window: &Window,
        cx: &gpui::App,
    ) -> SidebarPlace {
        let active = &cx.global::<Settings>().active;
        let width = f32::from(body.width);
        let overlay = sidebar_is_overlay(width, columns);
        let limit = if overlay {
            (width - 32.0).max(200.0)
        } else {
            (width - SIDEBAR_MIN_DOCUMENT_WIDTH - ui::Sash::GAP - more_columns(columns)).max(0.0)
        };
        let kept = (active.sidebar_width as f32)
            .clamp(SIDEBAR_WIDTH_MIN as f32, SIDEBAR_WIDTH_MAX as f32)
            * Look::of(cx).scale(window);
        let live = ui::Sash::live_size(self.sidebar_sash_id(), cx).filter(|_| !overlay);
        SidebarPlace {
            width: window.pixel_snap(px(live.unwrap_or_else(|| kept.min(limit)))),
            limit,
            height: body.height,
            overlay,
        }
    }

    /// What the sidebar will take from a document that opens behind the Start page: its first
    /// picture is made for the place it gets.
    pub(super) fn sidebar_to_come(&self, window: &Window, cx: &gpui::App) -> Pixels {
        if !self.sides.sidebar_open()
            || self.sidebar_shown(cx)
            || !self.keeping_start_while_opening(cx)
        {
            return px(0.0);
        }
        self.sidebar_place(self.pane, 1, window, cx).taken(window)
    }

    /// The sidebar no longer shows this view: nothing of it asks for pictures or takes a click.
    pub(super) fn leave_sidebar(&mut self) {
        self.rail.hide();
        self.clear_note_bounds();
    }

    pub(super) fn sidebar_summary(
        &self,
        panel: Panel,
        strings: &crate::shell::catalog::Strings,
    ) -> Option<String> {
        match panel {
            Panel::Pages => {
                let total = self.pages().len();
                if total == 0 {
                    return None;
                }
                Some(strings.count("export.pageCount", total))
            }
            Panel::Annotations => None,
            Panel::Bookmarks | Panel::Attachments => None,
            Panel::Search => None,
        }
    }

    fn number_pages_footer(
        &self,
        open: bool,
        column: crate::ui::panel::Column,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let doc = self.document.as_ref()?;
        if doc.pages.is_empty() {
            return None;
        }
        let editable = self.can_edit_after_paging(cx);
        let open = open && editable;
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = Look::of(cx).scale(window);
        let strings = active.strings.clone();
        let metadata = doc.edits.as_ref().map(PilotEdit::metadata);
        let opening_page = metadata
            .and_then(|m| m.opening.as_ref()?.0)
            .map(|zero_based| zero_based + 1);
        let can_number = metadata.is_some_and(|m| m.labels.is_some());
        let (inline_form, apply) = open
            .then(|| self.render_sidebar_numbering(can_number, window, cx))
            .flatten()
            .unzip();
        let opening_field = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|sidebar| sidebar.numbering.as_ref())
            .map(|numbering| numbering.opening_field().clone());
        let scroll = self
            .tab
            .sidebar
            .as_ref()
            .map(|sidebar| sidebar.numbering_scroll.clone())
            .unwrap_or_default();

        Some(
            column
                .element()
                .max_w_full()
                .id("sidebar-number-pages")
                .debug_selector(|| "sidebar-number-pages".into())
                .flex()
                .flex_col()
                .min_h_0()
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.chrome)
                .py_1p5()
                .gap_1p5()
                .child(
                    div()
                        .id("sidebar-number-pages-toggle")
                        .debug_selector(|| "sidebar-number-pages-toggle".into())
                        .keyboard_control_when(Role::Button, editable, theme)
                        .aria_label(strings.text("pageNumbering.numberPages").to_owned())
                        .aria_expanded(open)
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .px_1p5()
                        .py_1()
                        .rounded_md()
                        .when_else(
                            editable,
                            |d| {
                                d.control_states(theme.bar, false).on_click(cx.listener(
                                    |viewer, _: &ClickEvent, _, cx| {
                                        viewer.toggle_sidebar_numbering(cx);
                                    },
                                ))
                            },
                            |d| {
                                d.opacity(tokens::OPACITY_DISABLED).a11y_synthetic_children(
                                    |tree| tree.parent_node().set_disabled(),
                                )
                            },
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .min_w_0()
                                .child(
                                    gpui::svg()
                                        .path("ph:hash")
                                        .size(px(14.))
                                        .text_color(if open { theme.primary } else { theme.muted }),
                                )
                                .child(
                                    div()
                                        .text_size(ui::font_px(cx, tokens::FONT_SIZE_SM))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if open { theme.primary } else { theme.text })
                                        .truncate()
                                        .child(
                                            strings.text("pageNumbering.numberPages").to_owned(),
                                        ),
                                ),
                        )
                        .child(
                            gpui::svg()
                                .path(if open { "ph:caret-down" } else { "ph:caret-up" })
                                .size(px(12.))
                                .text_color(theme.muted),
                        ),
                )
                // Opening Page applies immediately on Enter/blur, so it sits above the
                // numbering section; only the numbering fields scroll on a short window,
                // keeping Opening Page and Apply numbering in sight, with Apply numbering
                // directly below its fields.
                .when(open, |d| {
                    let has_numbering = inline_form.is_some();
                    d.child(
                        div()
                            .debug_selector(|| "sidebar-opening-page-row".into())
                            .flex()
                            .flex_col()
                            .flex_none()
                            .gap_1()
                            .px_1()
                            .when(has_numbering, |d| {
                                d.pb_1p5().border_b_1().border_color(theme.border)
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                                            .text_color(theme.muted)
                                            .truncate()
                                            .child(
                                                strings
                                                    .text("pageNumbering.openingPage")
                                                    .to_owned(),
                                            ),
                                    )
                                    .when(opening_page.is_some(), |row| {
                                        row.child(
                                            div()
                                                .id("sidebar-opening-page-reset")
                                                .aria_label(
                                                    strings.text("textReview.reset").to_owned(),
                                                )
                                                .keyboard_control(Role::Button, theme)
                                                .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                                                .text_color(theme.primary)
                                                .child(strings.text("textReview.reset").to_owned())
                                                .on_click(cx.listener(
                                                    |viewer, _: &ClickEvent, window, cx| {
                                                        viewer.run_action(
                                                            Action::ResetOpeningPage,
                                                            Origin::Toolbar,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        )
                                    }),
                            )
                            .children(opening_field.map(|field| {
                                crate::ui::number_field(
                                    &field,
                                    "sidebar-opening-page",
                                    strings.text("pageNumbering.openingPage").to_owned(),
                                    strings.text("common.decrement").to_owned(),
                                    strings.text("common.increment").to_owned(),
                                    cx,
                                )
                                .compact()
                            })),
                    )
                })
                .when_some(inline_form, |d, form| {
                    d.child(
                        div().relative().flex().flex_col().min_h_0().child(
                            crate::ui::focus_ring_column("sidebar-number-pages-body", scale)
                                .debug_selector(|| "sidebar-number-pages-body".into())
                                .pt(crate::ui::focus_ring_bleed(scale))
                                .child(
                                    div()
                                        .debug_selector(|| "sidebar-number-pages-form".into())
                                        .child(form),
                                )
                                .map(|body| ui::scroll_area(body, &scroll)),
                        ),
                    )
                })
                .children(apply.map(|apply| div().flex().flex_none().px_1().child(apply)))
                .into_any_element(),
        )
    }

    /// The grip on a docked sidebar's edge, drawn over the half beside it.
    pub(super) fn sidebar_grip(
        &self,
        place: SidebarPlace,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let width = f32::from(place.width);
        let active = &cx.global::<Settings>().active;
        let scale = Look::of(cx).scale(window).max(0.5);
        let min_px = SIDEBAR_WIDTH_MIN as f32 * scale;
        let max_px = place.limit.clamp(min_px, SIDEBAR_WIDTH_MAX as f32 * scale);
        let default_px =
            (crate::shell::settings::SIDEBAR_WIDTH_DEFAULT as f32 * scale).clamp(min_px, max_px);
        let entity = cx.entity();
        ui::Sash::new(
            self.sidebar_sash_id(),
            active.strings.text("sidebar.panelLabel").to_owned(),
            Axis::Horizontal,
            width,
            ui::SashPanel::Before,
            // No panel has a control in these 8 px; the scrollbar of the page list ends before them.
            [ui::SashAdjacent::Panel, ui::SashAdjacent::Panel],
            width,
            min_px..=max_px,
            default_px,
            move |next_px, change, _, cx| {
                entity.update(cx, |viewer, cx| {
                    if change == ui::SashChange::Finished {
                        let rounded = f64::from(next_px / scale)
                            .round()
                            .clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX);
                        Settings::set_preference(PreferenceEdit::SidebarWidth(rounded), cx);
                        viewer.record(json!({"event": "sidebar-width", "width": rounded}));
                        viewer.rested = false;
                    }
                    cx.notify();
                });
            },
        )
        .into_any_element()
    }

    /// What the window's sidebar shows while this view is in use.
    pub(super) fn sidebar_element(
        &mut self,
        place: SidebarPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The inspector's groups add only this frame's controls.
        self.style_buttons.clear();
        if self.document.is_none() || self.without_sidebar(cx) {
            return self.grey_sidebar(f32::from(place.width), window, cx);
        }
        // Keep `self.page` current before the lists read it, in fullscreen too, where no toolbar runs.
        self.fit_before_toolbar(window, cx);
        let has_attachments = self.has_attachments(cx);
        let sidebar = self.sidebar_mut(cx);
        if !has_attachments && sidebar.panel == Panel::Attachments {
            sidebar.panel = Panel::Pages;
        }
        let panel = sidebar.panel;
        let numbering_open = sidebar.numbering_open;
        if let Some(query) = &sidebar.query {
            sidebar.text = query.read(cx).text().to_owned();
        }
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let strings = active.strings.clone();
        let scale = Look::of(cx).scale(window);
        let effective_width = f32::from(place.width);
        let column = ui::panel::Column::new(effective_width, scale);
        let compact_tabs = effective_width < 460.0;
        let query = self.query_field(cx);
        let tabs = self.sidebar_tabs(Some(panel), compact_tabs, cx);
        let summary = self.sidebar_summary(panel, &strings);
        let header = self.sidebar_header(panel, summary, theme, &strings, window, cx);
        let pages = (panel == Panel::Pages).then(|| {
            self.sync_sidebar_numbering(window, cx);
            (
                self.rail_element(column, window, cx),
                self.number_pages_footer(numbering_open, column, window, cx),
            )
        });
        let search = (panel == Panel::Search).then(|| {
            self.rail.hide();
            let ring = self
                .tab
                .sidebar
                .as_ref()
                .is_some_and(|sidebar| sidebar.focuses.list.is_focused(window));
            (
                query,
                self.search_step_buttons(cx),
                self.results_element(ring, column, window, cx),
            )
        });
        let notes = (panel == Panel::Annotations).then(|| {
            self.rail.hide();
            self.annotations_panel(effective_width, window, cx)
        });
        let outline = (panel == Panel::Bookmarks).then(|| {
            self.rail.hide();
            self.bookmarks_element(column, window, cx)
        });
        let attachments = (panel == Panel::Attachments).then(|| {
            self.rail.hide();
            self.attachments_element(window, cx)
        });
        if panel != Panel::Annotations {
            self.clear_note_bounds();
        }

        // Below its least height the panel scrolls as a whole, or its lower part would be out of reach.
        // Then the open Number Pages form is shown whole, so that only one area scrolls.
        let whole_form = panel == Panel::Pages
            && numbering_open
            && f32::from(place.height) < NUMBERING_PANE_MIN_HEIGHT * scale;
        let min_height = if whole_form {
            NUMBERING_PANEL_HEIGHT
        } else {
            SIDEBAR_PANEL_MIN_HEIGHT
        };
        let panel_body = div()
            .debug_selector(|| "sidebar-panel".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(min_height * scale))
            .child(header)
            .when_some(pages, |d, (rail, footer)| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .child(
                            div()
                                .debug_selector(|| "pages-rail-slot".into())
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .overflow_hidden()
                                .pb_2()
                                .children(rail),
                        )
                        .children(footer),
                )
            })
            .when_some(search, |d, (query, steps, body)| {
                let entity = cx.entity();
                let clear_query = query.clone();
                let mut search_input = crate::ui::text_field(
                    &query,
                    "sidebar-search-input",
                    strings.text("search.placeholder").to_owned(),
                    cx,
                )
                .icon(Some("ph:magnifying-glass"))
                .icon_size(tokens::TOOLBAR_ICON_SIZE)
                .clear_button(
                    strings.text("search.clearSearchLabel").to_owned(),
                    move |window, cx| {
                        clear_query.update(cx, |field, cx| field.clear_text(cx));
                        let focus = clear_query.focus_handle(cx);
                        window.focus(&focus, cx);
                        entity.update(cx, |viewer, cx| {
                            if let Some(sidebar) = viewer.tab.sidebar.as_mut() {
                                sidebar.text.clear();
                            }
                            viewer.run_search("", cx);
                        });
                    },
                );
                if let Some(steps) = steps {
                    search_input = search_input.trailing(steps);
                }
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        // The list runs the sidebar's width (`DocumentSearchPanel.vue`).
                        .child(
                            column
                                .element()
                                .debug_selector(|| "search-query-column".into())
                                .flex_none()
                                .py(px(tokens::SPACE_3XL * scale))
                                .child(search_input),
                        )
                        .children(body),
                )
            })
            .when_some(notes, |d, notes| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .pb_2()
                        .child(notes),
                )
            })
            .when_some(outline.or(attachments), |d, outline| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .pb_2()
                        .child(outline),
                )
            });

        let shell =
            self.sidebar_shell(effective_width, cx)
                .on_action(cx.listener(|viewer, _: &field::CommitSearch, _, cx| {
                    viewer.submit_search(true, cx)
                }))
                .on_action(cx.listener(|viewer, _: &field::PreviousSearch, _, cx| {
                    viewer.submit_search(false, cx)
                }))
                .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                    viewer.cancel_search(window, cx)
                }))
                .on_key_down(cx.listener(|viewer, event: &KeyDownEvent, window, cx| {
                    if !event.keystroke.modifiers.modified()
                        && event.keystroke.key.as_str() == "escape"
                        && viewer.search_visible()
                    {
                        viewer.cancel_search(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(tabs)
                .child(
                    div()
                        // Each panel opens at its top.
                        .id(("sidebar-scroll", panel as usize))
                        .debug_selector(|| "sidebar-scroll".into())
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .child(panel_body)
                        .map(ui::scroll_y),
                );
        // The list's own keys come first, then the reader's.
        Self::reader_input(div().id("sidebar-host").size_full(), cx)
            .child(shell)
            .into_any_element()
    }

    fn sidebar_shell(&self, width: f32, cx: &gpui::App) -> gpui::Stateful<gpui::Div> {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        div()
            .id("sidebar")
            .role(Role::Complementary)
            .aria_label(active.strings.text("sidebar.panelLabel").to_owned())
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(width))
            .h_full()
            .bg(theme.chrome)
            .text_color(theme.text)
    }

    /// The sidebar beside a half without a document: in its place, with nothing to press.
    fn grey_sidebar(&mut self, width: f32, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let scale = Look::of(cx).scale(window);
        let muted = Theme::new(active.dark).muted;
        let text = if self.scan_open() {
            "scanCleanup.button"
        } else {
            "status.noFileOpen"
        };
        // A document on its way in has no text of its own to show yet.
        let text = self
            .without_sidebar(cx)
            .then(|| active.strings.text(text).to_owned());
        let tabs = self.sidebar_tabs(None, width < 460.0, cx);
        self.sidebar_shell(width, cx)
            .child(tabs)
            .children(text.map(|text| {
                div()
                    .p(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
                    .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                    .text_color(muted)
                    .child(text)
            }))
            .into_any_element()
    }
}

impl Document {
    /// Shows the document's shared edits: this view's copy follows the owner.
    pub(super) fn project(&mut self, edits: Option<PilotEdit>) {
        match edits {
            Some(edits) => self.set_edits(edits),
            None => {
                self.edits = None;
                self.settling = Default::default();
                self.refresh_slices(None);
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        application::grant::Grant,
        layout::PageBox,
        page_labels::PageLabels,
        tiles::Tiles,
        viewport::{Layer, Options, Source, reader::Reader},
        workspace::recent::Recent,
    };
    use gpui::{Render, TestAppContext};
    use serde_json::Value;
    use std::{
        fs,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    pub(in crate::viewport) fn test_options() -> Options {
        Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: Duration::ZERO,
            edits: None,
            memory: None,
        }
    }

    struct PaintCounter {
        viewer: Entity<Viewer>,
        paints: Arc<AtomicUsize>,
        _observe: Subscription,
    }

    impl Render for PaintCounter {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.paints.fetch_add(1, Ordering::Relaxed);
            div().size_full().child(self.viewer.clone())
        }
    }

    pub(in crate::viewport) const PAGE: PageBox = PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };

    pub(crate) fn install(
        cx: &mut TestAppContext,
        profile: Option<PathBuf>,
        store: Option<crate::store::Store>,
    ) {
        cx.update(|cx| install_app(profile, store, cx));
    }

    pub(in crate::viewport) fn install_app(
        profile: Option<PathBuf>,
        store: Option<crate::store::Store>,
        cx: &mut gpui::App,
    ) {
        cx.set_global(Settings::load(None));
        crate::ui::install(cx);
        crate::application::install_test_workspace(cx);
        session::install(
            profile,
            store,
            Recent::load(None, false).unwrap(),
            test_options(),
            (900.0, 672.0),
            cx,
        );
    }

    pub(in crate::viewport) fn test_tab(
        id: &str,
        shared: Entity<SharedDocument>,
        grant: &Grant,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) -> Viewer {
        let pages = vec![PAGE; 4];
        let reader = Reader::inert(grant.clone(), pages.clone());
        let (client, _rx) = reader.subscribe();
        let mut viewer = Viewer::new(test_options(), id.into(), window, cx);
        viewer.tab._observe = Some(cx.observe(&shared, |viewer, _, cx| viewer.shared_changed(cx)));
        viewer.tab._scan_progress = Some(cx.subscribe(
            &shared,
            |viewer, _, _: &document::ScanProgressChanged, cx| viewer.scan_progress_changed(cx),
        ));
        viewer.tab._draft_receipt = Some(cx.subscribe(
            &shared,
            |viewer, _, event: &document::DraftReceiptChanged, cx| {
                viewer.draft_receipt_changed(event, cx);
            },
        ));
        let (edits, lease) = {
            let shared = shared.read(cx);
            (shared.edits.clone(), shared.lease_for(&grant.path))
        };
        shared.update(cx, |shared, _| {
            shared.attach_tab(&viewer.tab.id);
            shared.set_pages(pages.clone().into());
        });
        viewer.tab.shared = Some(shared);
        viewer.tab.attached = true;
        viewer.status = Status::Open;
        viewer.rested = true;
        viewer.document = Some(Document {
            grant: grant.clone(),
            lease,
            id: 1,
            name: "sample.pdf".into(),
            path: grant.path.clone(),
            search: None,
            revision: Arc::from("rev-1"),
            pages: pages.clone(),
            pages_generation: 0,
            reader: reader.clone(),
            session: client,
            text: Layer::default(),
            tiles: Tiles::default(),
            rotated_stand_ins: std::collections::HashMap::new(),
            dropped_stand_ins: Vec::new(),
            source: Source::Pdf(json!({"intent": "display"})),
            appearance: 0,
            edits,
            changed_pages: Default::default(),
            font_redraws: Default::default(),
            previews: Vec::new(),
            hidden: Vec::new(),
            pictures: Default::default(),
            settling: Default::default(),
            _pump: Task::ready(()),
            preview_cache: None,
            preview_cached_pages: std::collections::HashSet::new(),
            preview_cached_jpegs: std::collections::HashMap::new(),
            preview_cached_jpeg_bytes: 0,
            preview_loading_pages: std::collections::HashSet::new(),
            preview_refused_bytes: std::collections::HashMap::new(),
            preview_writing_pages: std::collections::HashSet::new(),
            preview_warm_failed_pages: std::collections::HashSet::new(),
            idle_preview_in_flight: None,
            _preview_init_task: None,
            _preview_warm_task: None,
            base_retry_task: None,
            labels: PageLabels::default(),
        });
        viewer
    }

    /// A tab over an empty editable history, drawn once so its pages are laid out.
    pub(in crate::viewport) fn editable_tab<'a>(
        name: &str,
        cx: &'a mut TestAppContext,
    ) -> (PathBuf, Entity<Viewer>, &'a mut gpui::VisualTestContext) {
        tab_on_sample(name, true, cx)
    }

    /// A tab whose document has no edit state, so no engine job can start.
    pub(in crate::viewport) fn uneditable_tab<'a>(
        name: &str,
        cx: &'a mut TestAppContext,
    ) -> (PathBuf, Entity<Viewer>, &'a mut gpui::VisualTestContext) {
        tab_on_sample(name, false, cx)
    }

    fn tab_on_sample<'a>(
        name: &str,
        editable: bool,
        cx: &'a mut TestAppContext,
    ) -> (PathBuf, Entity<Viewer>, &'a mut gpui::VisualTestContext) {
        let dir = crate::store::testing::scratch(name);
        let path = dir.join("sample.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let grant = Grant::acquire(path.clone()).unwrap();
        let edits = editable.then(|| {
            let mut edits = PilotEdit::new(path.clone(), None);
            edits.import(vec![], "rev-1").unwrap();
            edits
        });
        install(cx, None, None);
        cx.update(crate::field::install);
        let (host, cx) = cx.add_window_view(|window, cx| {
            let shared = cx.new(|cx| SharedDocument::new(path, "rev-1".into(), edits, cx));
            let viewer = cx.new(|cx| test_tab("editing", shared, &grant, window, cx));
            crate::viewport::chrome::ChromeViewerHost::new(viewer, window, cx)
        });
        let view = cx.update(|_, cx| host.read(cx).viewer());
        cx.refresh().unwrap();
        cx.run_until_parked();
        (dir, view, cx)
    }

    /// The reading position kept for the file that is at `path` now.
    fn kept_view(path: &std::path::Path, cx: &gpui::App) -> Option<ReadingView> {
        let now = Grant::acquire(path.to_owned()).unwrap().fact();
        session::reading_view(path, &now, cx)
    }

    #[gpui::test]
    fn prepared_open_uses_the_original_file_in_recent(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("protected.pdf");
        let working = dir.path().join("r2.pdf");
        fs::write(&source, b"%PDF-1.4\n").unwrap();
        fs::write(&working, b"%PDF-1.4\n").unwrap();
        install(cx, Some(dir.path().to_owned()), None);
        cx.update(|cx| cx.global_mut::<Settings>().active.remember_view = true);
        let (view, cx) = cx.add_window_view(|window, cx| {
            Viewer::new(test_options(), "prepared".into(), window, cx)
        });
        let open = |viewer: &mut Viewer, cx: &mut Context<Viewer>| {
            let shared = document::prepared(
                source.clone(),
                None,
                PilotEdit::new(source.clone(), None),
                cx,
            );
            let opened = cx
                .global::<session::Session>()
                .readers
                .inert_pdf_pages(working.clone(), vec![PAGE; 4]);
            viewer.set_owner(shared);
            viewer.accept(opened, cx);
            viewer.commit_open_for_test(cx);
        };
        view.update_in(cx, |viewer, _, cx| open(viewer, cx));
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(
                session::recent_files(cx),
                vec![("protected.pdf".into(), source.clone())]
            );
        });
        view.update_in(cx, |viewer, _, cx| {
            session::remember_view(
                &source,
                &Grant::acquire(source.clone()).unwrap().fact(),
                ReadingView {
                    current_page: 3,
                    page_count: 4,
                    zoom: 1.25,
                    zoom_mode: "custom".into(),
                    view_mode: "continuous".into(),
                    continuous_scroll: true,
                    view_rotation: 0,
                    anchor: None,
                },
                cx,
            );
            viewer.close(cx);
        });
        cx.run_until_parked();
        view.update_in(cx, |viewer, _, cx| {
            open(viewer, cx);
            assert_eq!(viewer.page, 3);
        });
    }

    #[gpui::test]
    fn normal_open_starts_at_page_one_by_default_and_reopens_where_left_when_enabled(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.pdf");
        fs::write(&path, b"%PDF-1.4\n%%EOF\n").unwrap();
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            let store = crate::store::Store::open(&dir.path().join("store")).unwrap();
            let recent = Recent::load(Some(dir.path()), false).unwrap();
            session::install(
                Some(dir.path().to_owned()),
                Some(store),
                recent,
                test_options(),
                (1000.0, 760.0),
                cx,
            );
            assert!(session::persists(cx));
            assert!(!cx.global::<Settings>().active.remember_view);
            assert!(session::reading_views(cx).is_none());
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            Viewer::new(test_options(), "default-open".into(), window, cx)
        });
        let readers = cx.update(|_, cx| cx.global::<session::Session>().readers.clone());
        let _keep = readers.inert_pdf_pages(path.clone(), vec![PAGE; 6]);
        let open_plain = |viewer: &mut Viewer, cx: &mut Context<Viewer>| {
            let opened = Opened::open(path.clone(), None, readers.clone(), None).unwrap();
            viewer.accept(opened, cx);
        };

        // The page its row in Recent Files names.
        let row = |cx: &gpui::App| session::opening_page(&session::recent_entries(cx)[0], cx);

        // Opens the book, goes to page 4 at a custom zoom and closes it.
        let leave_on_page_four = |cx: &mut gpui::VisualTestContext| {
            view.update_in(cx, |viewer, _, cx| {
                open_plain(viewer, cx);
                viewer.commit_open_for_test(cx);
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            view.update_in(cx, |viewer, _, cx| {
                viewer.viewport = (1000.0, 760.0);
                viewer.jump(4);
                viewer.zoom = Zoom::Manual(1.5);
                viewer.release(cx);
            });
            cx.run_until_parked();
        };
        let stored = || {
            let list = Recent::load(Some(dir.path()), false).unwrap();
            assert_eq!(list.entries().len(), 1);
            Recent::view(list.entries(), &path).map(|view| view.current_page)
        };

        // While the setting is still missing (OFF), a close stores no place.
        leave_on_page_four(cx);
        assert_eq!(stored(), None);

        // Normal open with no stored setting starts at page 1 with the default zoom.
        view.update_in(cx, |viewer, _, cx| {
            viewer.page = 1;
            viewer.zoom = Zoom::FitWidth;
            open_plain(viewer, cx);
            assert_eq!(viewer.page, 1);
            assert_eq!(viewer.zoom, Zoom::FitWidth);
            assert!(session::reading_views(cx).is_none());
            assert_eq!(row(cx), None);
            viewer.close(cx);
        });
        cx.run_until_parked();

        // With the setting on, a close stores the place and the next open returns to it.
        cx.update(|_, cx| {
            Settings::set_preference(
                crate::shell::settings::PreferenceEdit::RememberDocumentView(true),
                cx,
            );
            assert!(session::reading_views(cx).is_some());
        });
        cx.run_until_parked();
        assert!(Settings::load(Some(dir.path())).active.remember_view);
        leave_on_page_four(cx);
        assert_eq!(stored(), Some(4));

        view.update_in(cx, |viewer, _, cx| {
            viewer.page = 1;
            viewer.zoom = Zoom::FitWidth;
            open_plain(viewer, cx);
            assert_eq!(viewer.page, 4);
            assert_eq!(row(cx), Some((4, 6)));
            assert_eq!(viewer.zoom, Zoom::Manual(1.5));
            viewer.close(cx);
        });
        cx.run_until_parked();

        // Switching it back off persists false and returns normal opens to page 1.
        cx.update(|_, cx| {
            Settings::set_preference(
                crate::shell::settings::PreferenceEdit::RememberDocumentView(false),
                cx,
            );
        });
        cx.run_until_parked();
        assert!(!Settings::load(Some(dir.path())).active.remember_view);

        view.update_in(cx, |viewer, _, cx| {
            viewer.page = 1;
            viewer.zoom = Zoom::FitWidth;
            open_plain(viewer, cx);
            assert_eq!(viewer.page, 1);
            assert_eq!(viewer.zoom, Zoom::FitWidth);
            assert_eq!(row(cx), None);
            viewer.close(cx);
        });
    }

    #[gpui::test]
    fn the_previews_of_a_protected_pdf_stay_in_memory(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("protected.pdf");
        let working = dir.path().join("r2.pdf");
        fs::write(&source, b"%PDF-1.4\n").unwrap();
        fs::write(&working, b"%PDF-1.4\n").unwrap();
        install(cx, Some(dir.path().to_owned()), None);
        let (view, cx) = cx.add_window_view(|window, cx| {
            Viewer::new(test_options(), "protected".into(), window, cx)
        });
        view.update_in(cx, |viewer, _, cx| {
            let shared = document::prepared(
                source.clone(),
                None,
                PilotEdit::new(source.clone(), None),
                cx,
            );
            shared.update(cx, |shared, _| shared.protected = true);
            let readers = &cx.global::<session::Session>().readers;
            let opened = readers.inert_pdf_pages(working.clone(), vec![PAGE; 4]);
            viewer.set_owner(shared);
            viewer.accept(opened, cx);
            let doc = viewer.document.as_mut().unwrap();
            assert!(
                doc._preview_init_task.is_none(),
                "no folder on the disk is opened for it"
            );
            assert!(doc.preview_cache.as_ref().unwrap().is_in_memory());

            // A preview made while idle is kept for the page list.
            doc.idle_preview_in_flight = Some((7, doc.idle_preview_key(1).unwrap()));
            let (id, (width, height)) = (doc.id, doc.idle_preview_key(1).unwrap().raster);
            let tile = crate::engine::Tile {
                generation: 7,
                width,
                height,
                reused: false,
                fonts: None,
                pixels: vec![200; (width * height * 4) as usize],
            };
            viewer.reply(
                id,
                crate::viewport::reader::RequestKind::Tile,
                None,
                Ok(crate::engine::Reply::Tile(tile)),
                None,
                cx,
            );
        });
        cx.run_until_parked();
        view.update_in(cx, |viewer, _, cx| {
            let doc = viewer.document.as_ref().unwrap();
            assert!(doc.preview_cached_jpegs.contains_key(&1));
            assert_eq!(doc.preview_cache.as_ref().unwrap().disk_bytes(), 0);

            // Freeing memory lets the page be made again: there is no copy on the disk.
            viewer.free_rebuildable_caches(cx);
            let doc = viewer.document.as_ref().unwrap();
            assert!(doc.preview_cached_jpegs.is_empty() && doc.preview_cached_pages.is_empty());
        });
    }

    pub(in crate::viewport) fn page_bounds(
        view: &Entity<Viewer>,
        cx: &mut gpui::VisualTestContext,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        cx.update(|_, cx| {
            let doc = view.read(cx).document.as_ref()?;
            Some(doc.text.placement(1)?.bounds)
        })
    }

    /// The paths of the one ink annotation in the history, in marker space.
    fn saved_ink(view: &Entity<Viewer>, cx: &mut gpui::VisualTestContext) -> Vec<Vec<[f64; 2]>> {
        cx.update(|_, cx| {
            let edits = view.read(cx).document.as_ref()?.edits.clone()?;
            let inks: Vec<_> = edits
                .live()
                .filter(|entity| entity.fields.get("tool") == Some(&json!("draw")))
                .map(|entity| {
                    let strokes = entity.fields["strokes"].as_array().unwrap();
                    strokes
                        .iter()
                        .map(|stroke| {
                            let stroke = stroke.as_array().unwrap();
                            stroke
                                .iter()
                                .map(|p| [p["x"].as_f64().unwrap(), p["y"].as_f64().unwrap()])
                                .collect()
                        })
                        .collect::<Vec<Vec<[f64; 2]>>>()
                })
                .collect();
            assert_eq!(inks.len(), 1, "one gesture, one ink annotation");
            inks.into_iter().next()
        })
        .expect("an ink annotation")
    }

    fn draw(
        view: &Entity<Viewer>,
        cx: &mut gpui::VisualTestContext,
        moves: &[gpui::Point<gpui::Pixels>],
    ) {
        view.update(cx, |viewer, _| {
            for &position in moves {
                assert!(viewer.stroke_to(position));
            }
        });
    }

    /// Every point of `path` is at one height, about `y` (the bounds are whole raster pixels),
    /// and none is off the page.
    fn level(path: &[[f64; 2]], y: f64) {
        let height = path[0][1];
        assert!((height - y).abs() < 1e-3, "{path:?} is not at height {y}");
        for &[px, py] in path {
            assert!((py - height).abs() < 1e-9, "{path:?} leaves its height");
            assert!((0. ..=1.).contains(&px), "{path:?} leaves the page");
        }
    }

    /// Arms the draw tool, which shows the tools, and the bounds of page 1 in the frame after.
    fn arm_draw(
        view: &Entity<Viewer>,
        cx: &mut gpui::VisualTestContext,
    ) -> gpui::Bounds<gpui::Pixels> {
        view.update(cx, |viewer, cx| {
            viewer.arm(super::super::editor::Tool::Draw, cx)
        });
        cx.run_until_parked();
        page_bounds(view, cx).expect("page 1 laid out")
    }

    /// How far down `page` the window height `y` is.
    fn down(page: gpui::Bounds<gpui::Pixels>, y: gpui::Pixels) -> f64 {
        f64::from((y - page.origin.y) / page.size.height)
    }

    #[gpui::test]
    fn ink_that_leaves_the_page_and_comes_back_splits_at_the_edge(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("ink-edge", cx);
        let page = arm_draw(&view, cx);
        let at = |x: f32, y: f32| {
            gpui::point(
                page.origin.x + page.size.width * x,
                page.origin.y + page.size.height * y,
            )
        };
        cx.update(|_, cx| view.update(cx, |viewer, _| assert!(viewer.stroke_from(at(0.2, 0.5)))));
        // Right off the page, down beside it, and back in at another height.
        draw(
            &view,
            cx,
            &[
                at(0.5, 0.5),
                at(0.8, 0.5),
                at(1.2, 0.5),
                at(1.3, 0.3),
                at(1.2, 0.25),
            ],
        );
        draw(&view, cx, &[at(0.8, 0.25), at(0.5, 0.25)]);
        cx.update(|_, cx| view.update(cx, |viewer, cx| assert!(viewer.stroke_end(cx))));
        let paths = saved_ink(&view, cx);
        assert_eq!(paths.len(), 2, "two paths, none along the edge: {paths:?}");
        level(&paths[0], down(page, at(0., 0.5).y));
        level(&paths[1], down(page, at(0., 0.25).y));
        let (exit, entry) = (*paths[0].last().unwrap(), paths[1][0]);
        assert_eq!((exit[0], entry[0]), (1., 1.), "ends exactly at the edge");
        assert_eq!((paths[0].len(), paths[1].len()), (4, 3));
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ink_does_not_join_the_samples_on_either_side_of_a_scroll_away(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("ink-scroll", cx);
        let page = arm_draw(&view, cx);
        let x = |x: f32| page.origin.x + page.size.width * x;
        let y = page.origin.y + page.size.height * 0.5;
        view.update(cx, |viewer, _| {
            assert!(viewer.stroke_from(gpui::point(x(0.2), y)))
        });
        draw(&view, cx, &[gpui::point(x(0.3), y), gpui::point(x(0.4), y)]);
        // The page scrolls out of view while the pen keeps moving, then back, higher up.
        let scroll = |by: f64, cx: &mut gpui::VisualTestContext| {
            view.update(cx, |viewer, cx| {
                viewer.scroll_by(0., by);
                cx.notify();
            });
            cx.run_until_parked();
        };
        let away = 3. * f64::from(f32::from(page.size.height));
        scroll(away, cx);
        assert_eq!(page_bounds(&view, cx), None, "page 1 is not laid out");
        draw(&view, cx, &[gpui::point(x(0.5), y), gpui::point(x(0.6), y)]);
        scroll(100. - away, cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(450));
        assert!(cx.update(|window, cx| window.simulate_next_frame(cx)) > 0);
        cx.run_until_parked();
        let back = page_bounds(&view, cx).expect("page 1 laid out again");
        assert!(back.origin.y < page.origin.y, "the page came back higher");
        draw(&view, cx, &[gpui::point(x(0.7), y), gpui::point(x(0.8), y)]);
        cx.update(|_, cx| view.update(cx, |viewer, cx| assert!(viewer.stroke_end(cx))));
        let paths = saved_ink(&view, cx);
        assert_eq!(paths.len(), 2, "no segment across the scroll: {paths:?}");
        level(&paths[0], down(page, y));
        level(&paths[1], down(back, y));
        assert_eq!((paths[0].len(), paths[1].len()), (3, 2));
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn escape_keeps_a_typed_note_and_reopening_shows_its_text(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("note-escape", cx);
        let page = page_bounds(&view, cx).expect("page 1 laid out");
        let typed = "Remember the milk";
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.arm(super::super::editor::Tool::Note, cx);
                let at = gpui::point(
                    page.origin.x + page.size.width * 0.3,
                    page.origin.y + page.size.height * 0.3,
                );
                assert!(viewer.note_pointer(at, false, window, cx));
                assert!(viewer.editor.composing());
            })
        });
        cx.run_until_parked();
        cx.simulate_input(typed);
        assert_eq!(
            cx.update(|_, cx| view.read(cx).note_draft(cx))
                .unwrap()
                .text,
            typed
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let id = cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert!(!viewer.editor.composing(), "Escape closes the editor");
            let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
            let notes: Vec<_> = edits
                .live()
                .filter(|entity| entity.kind == crate::history::annotations::Kind::Note)
                .collect();
            assert_eq!(notes.len(), 1, "the typed note is kept");
            assert_eq!(notes[0].fields["contents"], typed);
            notes[0].identity.id.clone()
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.focus_note(&id, window, cx);
                assert!(viewer.edit_selected(window, cx));
            })
        });
        assert_eq!(
            cx.update(|_, cx| view.read(cx).note_draft(cx))
                .unwrap()
                .text,
            typed
        );
        // Escape on the reopened note, unchanged, closes it and changes nothing.
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert!(!viewer.editor.composing());
            let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
            assert_eq!(edits.get(&id).unwrap().fields["contents"], typed);
            assert!(edits.can_undo());
        });
        let _ = fs::remove_dir_all(dir);
    }

    pub(in crate::viewport) fn with_reader(
        cx: &mut TestAppContext,
        check: impl FnOnce(&mut Viewer, &mut Window, &mut Context<Viewer>),
    ) {
        let (dir, view, cx) = editable_tab("reader", cx);
        cx.update(|window, cx| view.update(cx, |viewer, cx| check(viewer, window, cx)));
        let _ = fs::remove_dir_all(dir);
    }

    /// Nobody watches a tab off screen: it commits once read. A restored one
    /// still leaves Recent Files alone.
    #[gpui::test]
    fn a_tab_off_screen_opens_and_is_recorded_without_a_painted_page(cx: &mut TestAppContext) {
        let dir = crate::store::testing::scratch("open-hidden");
        install(cx, Some(dir.clone()), None);
        let [opened, restored] = ["opened.pdf", "restored.pdf"].map(|name| {
            let path = dir.join(name);
            fs::write(&path, b"%PDF-1.4\n").unwrap();
            path
        });
        let (view, cx) = cx
            .add_window_view(|window, cx| Viewer::new(test_options(), "hidden".into(), window, cx));
        let _readers = cx.update(|_, cx| {
            let readers = cx.global::<session::Session>().readers.clone();
            [&opened, &restored].map(|path| readers.inert_pdf_pages(path.clone(), vec![PAGE; 4]))
        });
        view.update(cx, |viewer, cx| {
            viewer.set_pane_visible(false);
            viewer.open_path(opened.clone(), cx);
        });
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            assert_eq!(viewer.shown_title(cx), "opened.pdf");
            let saved = viewer.capture_view();
            viewer.open_path_with_view(restored.clone(), saved, cx);
        });
        cx.run_until_parked();
        let recent = cx.update(|_, cx| session::recent_files(cx));
        assert_eq!(recent, [("opened.pdf".to_owned(), opened.clone())]);
    }

    #[gpui::test]
    fn failed_tab_restore_opens_the_next_file_on_its_own_first_page(cx: &mut TestAppContext) {
        let dir = crate::store::testing::scratch("failed-restore");
        install(cx, Some(dir.clone()), None);
        let (view, cx) = cx.add_window_view(|window, cx| {
            Viewer::new(test_options(), "failed-restore".into(), window, cx)
        });
        let next = dir.join("next.pdf");
        fs::write(&next, b"%PDF-1.4\n").unwrap();
        let _reader = cx.update(|_, cx| {
            cx.global::<session::Session>()
                .readers
                .inert_pdf_pages(next.clone(), vec![PAGE; 4])
        });
        view.update(cx, |viewer, cx| {
            let mut saved = viewer.capture_view();
            saved.page = 3;
            saved.zoom = Zoom::Manual(1.5);
            viewer.open_path_with_view(dir.join("missing.pdf"), saved, cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.open_path(next.clone(), cx)));
        cx.run_until_parked();
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.commit_open_for_test(cx)));
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(!view.read(cx).vacant());
            assert_eq!(view.read(cx).page, 1);
            assert_ne!(view.read(cx).zoom, Zoom::Manual(1.5));
            assert!(
                session::recent_files(cx)
                    .iter()
                    .any(|(_, path)| path == &next)
            );
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn linked_note_keeps_the_row_still_and_hands_off_the_newest_text(cx: &mut TestAppContext) {
        let dir = crate::store::testing::scratch("linked-note");
        let path = dir.join("sample.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let grant = Grant::acquire(path.clone()).unwrap();
        let store = crate::store::Store::open(&dir.join("store")).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
        note.text = "initial".into();
        edits.accept_sticky(note.clone()).unwrap();
        let mut note = NoteDraft::editing(edits.get(note.id()).unwrap()).unwrap();
        note.text.push_str(" newest");
        let permit = Arc::new(());
        edits
            .clone()
            .store_drafts(
                &revision,
                &[("right".into(), note.clone())].into(),
                &Arc::downgrade(&permit),
            )
            .unwrap();
        let id = edits.directory_id().unwrap();
        drop(edits);
        let directory = crate::store::directory::DocumentDirectory::open(&store, &id).unwrap();
        let (mut edits, notes) =
            PilotEdit::recover(path.clone(), &store, directory, "left", |_| Some(PAGE)).unwrap();
        edits.import(vec![], &revision).unwrap();
        install(cx, None, None);
        cx.update(crate::field::install);
        let shared = cx.update(|cx| document::recovered(path, edits, notes, cx));
        let (left, cx) =
            cx.add_window_view(|window, cx| test_tab("left", shared.clone(), &grant, window, cx));
        let right = cx.update(|window, cx| {
            let draft = shared.read(cx).note("right").unwrap().clone();
            let right = cx.new(|cx| test_tab("right", shared.clone(), &grant, window, cx));
            right.update(cx, |view, cx| {
                view.editor.restore_note(draft, None, cx);
            });
            right
        });
        cx.update(|window, cx| {
            left.update(cx, |view, cx| {
                view.focus_note(note.id(), window, cx);
                assert!(view.edit_selected(window, cx));
                assert_eq!(view.note_draft(cx).unwrap().text, note.text);
                assert!(view.editor.draft_focus(cx).unwrap().is_focused(window));
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert!(right.read(cx).note_draft(cx).is_none()));
        // Escape accepts a changed sticky. The second view must see exactly
        // that one edit, then the original committed text after one Undo.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let check = |text: &str, can_undo: bool, cx: &gpui::App| {
            for view in [&left, &right] {
                let viewer = view.read(cx);
                assert!(viewer.note_draft(cx).is_none());
                let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
                assert_eq!(edits.get(note.id()).unwrap().fields["contents"], text);
                assert_eq!(edits.can_undo(), can_undo);
            }
        };
        cx.read(|cx| check("initial newest", true, cx));
        cx.update(|_, cx| left.update(cx, |view, cx| view.history(false, cx)));
        cx.run_until_parked();
        cx.read(|cx| check("initial", false, cx));
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn assistant_redo_commits_removal_mark_with_the_revision_before_drafts(
        cx: &mut TestAppContext,
    ) {
        use crate::{
            history::pages::PageMap,
            pilot_edit::NoteDrafts,
            store::{Store, directory::DocumentDirectory},
        };
        let dir = crate::store::testing::scratch("agent-redo-atomic-mark");
        let input = dir.join("generated.pdf");
        fs::write(&input, crate::whiteboard::build_blank_pdf(2)).unwrap();
        let name = dir.join("Combined.pdf");
        let revision = crate::engine::file_revision(&input).unwrap();
        let store = Store::open(&dir.join("store")).unwrap();
        let mut edits = PilotEdit::generated_in(&store, name.clone(), &input).unwrap();
        edits.import(vec![], &revision).unwrap();
        let id = edits.directory_id().unwrap();
        let r1 = edits.working().unwrap().path.clone();
        let grant = Grant::acquire(r1.clone()).unwrap();
        // No store in session: persist_drafts is disabled, modeling a crash right
        // after the store commits the revision and before any async draft write runs.
        install(cx, Some(dir.clone()), None);
        let shared = cx.update(|cx| {
            cx.new(|cx| SharedDocument::new(name.clone(), revision.clone(), Some(edits), cx))
        });
        let (view, cx) =
            cx.add_window_view(|window, cx| test_tab("agent", shared.clone(), &grant, window, cx));
        let _r1 = cx.update(|_, cx| {
            cx.global::<session::Session>()
                .readers
                .inert_pdf_pages(r1.clone(), vec![PAGE; 2])
        });
        let candidate = dir.join("candidate.pdf");
        fs::write(&candidate, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let r2 = shared.update(cx, |doc, cx| {
            let mut edits = doc.edits.clone().unwrap();
            let basis = edits.ocr_basis().unwrap();
            edits
                .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
                .unwrap();
            edits.apply_pages_for_test(PageMap::delete(2, &[1]).unwrap(), Vec::new());
            let r2 = edits.working().unwrap().path.clone();
            doc.set_edits("agent", edits, cx);
            r2
        });
        let _r2 = cx.update(|_, cx| {
            cx.global::<session::Session>()
                .readers
                .inert_pdf_pages(r2, vec![PAGE; 1])
        });
        cx.run_until_parked();
        // User Undo brings page 2 back.
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
        cx.run_until_parked();
        assert_eq!(
            DocumentDirectory::open(&store, &id)
                .unwrap()
                .snapshot()
                .removed_by_assistant(),
            0
        );
        // Assistant Redo deletes page 2 again. Even without any async draft write,
        // the manifest commit itself must record the assistant's removal.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let _ = viewer
                    .agent_action("history.redo", &serde_json::Map::new(), false, window, cx)
                    .unwrap();
            })
        });
        cx.run_until_parked();
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        assert_eq!(
            directory.snapshot().removed_by_assistant(),
            1,
            "manifest must record the assistant removal in the same commit as the revision"
        );
        let (recovered_edits, notes) =
            PilotEdit::recover(name.clone(), &store, directory, "agent", |_| None)
                .ok()
                .unwrap();
        let recovered = cx.update(|_, cx| document::recovered(name, recovered_edits, notes, cx));
        cx.read(|cx| {
            assert_eq!(recovered.read(cx).agent_removals(), [(0, 1)]);
        });
        // Undoing the assistant's deletion clears the mark in the same manifest commit.
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
        cx.run_until_parked();
        assert_eq!(
            DocumentDirectory::open(&store, &id)
                .unwrap()
                .snapshot()
                .removed_by_assistant(),
            0,
            "undoing the assistant removal must clear the manifest mark atomically"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn waking_tab_with_stale_recovered_note_cannot_split_ownership_or_lose_text(
        cx: &mut TestAppContext,
    ) {
        use crate::store::{Store, directory::DocumentDirectory};
        let dir = crate::store::testing::scratch("stale-recovered-note-owner");
        let path = dir.join("sample.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let grant = Grant::acquire(path.clone()).unwrap();
        let store = Store::open(&dir.join("store")).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        let mut saved = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
        saved.text = "initial".into();
        let note_id = saved.id().to_owned();
        edits.accept_sticky(saved).unwrap();
        let mut recovered_draft = NoteDraft::editing(edits.get(&note_id).unwrap()).unwrap();
        recovered_draft.text = "recovered in alpha".into();
        let permit = Arc::new(());
        edits
            .clone()
            .store_drafts(
                &revision,
                &[("alpha".into(), recovered_draft)].into(),
                &Arc::downgrade(&permit),
            )
            .unwrap();
        let id = edits.directory_id().unwrap();
        drop(edits);
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let (mut edits, notes) =
            PilotEdit::recover(path.clone(), &store, directory, "alpha", |_| Some(PAGE)).unwrap();
        edits.import(vec![], &revision).unwrap();
        install(cx, Some(dir.clone()), Some(store.clone()));
        cx.update(crate::field::install);
        let shared = cx.update(|cx| document::recovered(path.clone(), edits, notes, cx));
        // Prepare the same restore twice, before the other pane can take the note.
        // One open finishes during the edit and one after it is committed.
        let [early, late] = cx.update(|cx| {
            use crate::workspace::{checkpoint, window};
            let stored = checkpoint::Stored {
                partial: false,
                directories: [("alpha".into(), id.clone())].into(),
                workspace: checkpoint::Workspace {
                    native_placement: None,
                    version: 1,
                    captured_at: 0,
                    active_pane_id: None,
                    active_tab_id: None,
                    layout: None,
                    sidebar_open: None,
                    assistant_open: None,
                    panes: vec![],
                    tabs: vec![TabState {
                        tab_id: "alpha".into(),
                        source_ref: Some(path.to_string_lossy().into_owned()),
                        ..Default::default()
                    }],
                    not_reopened: None,
                    restoring: true,
                },
            };
            let documents = [(id.clone(), shared.clone())].into();
            std::array::from_fn(|_| {
                window::seeds(&stored, &documents, &Default::default(), &dir, cx)
                    .pop()
                    .unwrap()
                    .tab
            })
        });
        let (zeta, cx) =
            cx.add_window_view(|window, cx| test_tab("zeta", shared.clone(), &grant, window, cx));
        // Tab "zeta" takes ownership of the annotation and types newer text.
        cx.update(|window, cx| {
            zeta.update(cx, |view, cx| {
                view.focus_note(&note_id, window, cx);
                assert!(view.edit_selected(window, cx));
                assert_eq!(
                    view.note_draft(cx).as_ref().map(|d| d.text.as_str()),
                    Some("recovered in alpha")
                );
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        cx.simulate_input(" -> edited in zeta");
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(
                zeta.read(cx)
                    .note_draft(cx)
                    .as_ref()
                    .map(|d| d.text.as_str()),
                Some("recovered in alpha -> edited in zeta")
            );
        });
        let open_late = |mut seed: TabSeed, window: &mut Window, cx: &mut gpui::App| {
            let opened = cx
                .global::<session::Session>()
                .readers
                .inert_pdf_pages(path.clone(), vec![PAGE; 4]);
            seed.initial = Some(Ok(opened));
            cx.new(|cx| Viewer::tab(test_options(), seed, window, cx))
        };
        let alpha = cx.update(|window, cx| open_late(early, window, cx));
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(
                zeta.read(cx)
                    .note_draft(cx)
                    .as_ref()
                    .map(|d| d.text.as_str()),
                Some("recovered in alpha -> edited in zeta"),
                "waking tab must not wipe the live editor in zeta"
            );
            assert!(
                alpha.read(cx).note_draft(cx).is_none(),
                "waking tab must drop its stale recovered draft"
            );
            assert!(shared.read(cx).note("alpha").is_none());
            assert_eq!(
                shared.read(cx).note("zeta").map(|d| d.text.as_str()),
                Some("recovered in alpha -> edited in zeta")
            );
        });
        // Even when the other pane deletes the annotation, recovery keeps zeta's text.
        alpha.update(cx, |view, cx| {
            let (_, mut edits) = view.edit_snapshot().unwrap();
            edits.remove(&note_id).unwrap();
            view.commit_edits(edits, cx);
        });
        cx.run_until_parked();
        let check_recovery = || {
            let directory = DocumentDirectory::open(&store, &id).unwrap();
            let (_, recovered_notes) =
                PilotEdit::recover(path.clone(), &store, directory, "zeta", |_| Some(PAGE))
                    .unwrap();
            assert_eq!(recovered_notes.values().count(), 1);
            assert_eq!(
                recovered_notes
                    .for_tab("zeta")
                    .find(|n| n.id() == note_id)
                    .unwrap()
                    .text,
                "recovered in alpha -> edited in zeta"
            );
        };
        check_recovery();
        // Undo the deletion and commit the newer text. A late opener must not revive
        // the earlier draft even when there is no longer a live editor.
        cx.update(|_, cx| alpha.update(cx, |view, cx| view.history(false, cx)));
        cx.run_until_parked();
        check_recovery();
        cx.update(|window, cx| zeta.update(cx, |view, cx| view.commit_note(window, cx)));
        cx.run_until_parked();
        drop(alpha);
        let late = cx.update(|window, cx| open_late(late, window, cx));
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(
                late.read(cx).note_draft(cx).is_none(),
                "stale recovered draft must not resurrect after another tab committed it"
            );
            assert!(shared.read(cx).note("alpha").is_none());
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn quit_cannot_acknowledge_a_changed_recovered_note_when_import_is_cancelled(
        cx: &mut TestAppContext,
    ) {
        use crate::store::{Store, directory::DocumentDirectory};
        let dir = crate::store::testing::scratch("recovered-note-quit");
        let path = dir.join("sample.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let store = Store::open(&dir.join("store")).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
        note.text = "stored".into();
        let edits = PilotEdit::new(path.clone(), Some(store.clone()));
        let permit = Arc::new(());
        edits
            .clone()
            .store_drafts(
                &revision,
                &[("tab".into(), note.clone())].into(),
                &Arc::downgrade(&permit),
            )
            .unwrap();
        let id = edits.directory_id().unwrap();
        drop(edits);
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let original = directory.drafts().unwrap().unwrap();
        let (edits, notes) =
            PilotEdit::recover(path.clone(), &store, directory, "tab", |_| Some(PAGE)).unwrap();
        install(cx, Some(dir.clone()), Some(store.clone()));
        let shared = cx.update(|cx| document::recovered(path, edits, notes, cx));
        shared.update(cx, |doc, cx| {
            doc.import(cx);
            assert_eq!(doc.flush_drafts(cx).try_recv().unwrap(), Some(true));
            note.text.push_str(" and changed");
            doc.set_note("tab", Some(note), cx);
            let mut pending = doc.flush_drafts(cx);
            assert_eq!(pending.try_recv().unwrap(), None);
            doc.cancel_import(cx);
            assert_eq!(pending.try_recv().unwrap(), Some(false));
            assert!(matches!(
                doc.begin_save(crate::workspace::document::SaveIntent::Save, &revision, Arc::from([PAGE]), cx),
                Some(Err(error)) if error.code == "busy"
            ));
            assert!(doc.importing_annotations(), "a Save starts the read it waits for");
            doc.cancel_import(cx);
        });
        cx.run_until_parked();
        drop(shared);
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        assert_eq!(directory.drafts().unwrap(), Some(original));
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn a_gone_recent_file_is_a_titled_warning_as_in_stable(cx: &mut TestAppContext) {
        let dir = crate::store::testing::scratch("gone-recent-toast");
        let path = dir.join("sample.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let grant = Grant::acquire(path.clone()).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        install(cx, Some(dir.clone()), None);
        let (view, cx) = cx.add_window_view(|window, cx| {
            let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, None, cx));
            test_tab("gone", shared, &grant, window, cx)
        });
        view.update(cx, |v, cx| {
            let gone = Some(dir.join("gone.pdf"));
            v.open_error("errors.recent.notFoundDescription", gone, cx);
            let toast = v.notice(cx).unwrap();
            assert_eq!(toast.tone, crate::ui::toast::ToastTone::Warning);
            assert_eq!(toast.title.as_ref(), "Recent file is no longer available");
            assert_eq!(
                toast.description.as_deref(),
                Some("\"\u{2068}gone.pdf\u{2069}\" could not be found and was removed from recent files")
            );
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn linked_note_warns_until_a_rejected_recovery_write_succeeds(cx: &mut TestAppContext) {
        let dir = crate::store::testing::scratch("linked-note-warning");
        let path = dir.join("sample.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let grant = Grant::acquire(path.clone()).unwrap();
        let root = dir.join("store");
        fs::write(&root, b"blocked").unwrap();
        let store = crate::store::Store::open(&root).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        install(cx, Some(dir.clone()), Some(store));
        let (view, cx) = cx.add_window_view(|window, cx| {
            let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
            test_tab("linked", shared, &grant, window, cx)
        });
        let mut note = NoteDraft::new(0, PAGE, [30., 50., 160., 90.], 12.).unwrap();
        for (text, warning) in [
            ("newest", true),
            ("newest final", false),
            ("another edit", false),
        ] {
            let before = cx.read(|cx| view.read(cx).shared_changed_count());
            if !warning && root.is_file() {
                fs::remove_file(&root).unwrap();
            }
            note.text = text.into();
            view.update(cx, |v, cx| {
                v.editor.restore_note(note.clone(), None, cx);
                v.sync_note(cx);
            });
            cx.run_until_parked();
            if text == "another edit" {
                assert_eq!(cx.read(|cx| view.read(cx).shared_changed_count()), before);
            }
            view.update(cx, |v, cx| {
                assert_eq!(v.note_draft(cx).as_ref(), Some(&note));
                assert_eq!(
                    v.notice(cx).is_some(),
                    warning,
                    "recovery protection after {text}"
                );
                assert_eq!(v.shared().unwrap().read(cx).directory().is_none(), warning);
            });
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn idle_opened_document_does_zero_paints_after_navigation_settle(cx: &mut TestAppContext) {
        let dir = crate::store::testing::scratch("idle-settle-paints");
        let path = dir.join("sample.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let grant = Grant::acquire(path.clone()).unwrap();
        install(cx, None, None);
        let paints = Arc::new(AtomicUsize::new(0));
        let paints_for_view = paints.clone();
        let (host, cx) = cx.add_window_view(|window, cx| {
            let shared = cx.new(|cx| SharedDocument::new(path.clone(), "rev-1".into(), None, cx));
            let viewer = cx.new(|cx| test_tab("tab-1", shared, &grant, window, cx));
            let observe = cx.observe(&viewer, |_, _, cx| cx.notify());
            PaintCounter {
                viewer,
                paints: paints_for_view,
                _observe: observe,
            }
        });

        // Initial paint arms the one-shot navigation settle debounce.
        cx.refresh().unwrap();
        cx.run_until_parked();
        let viewer = cx.update(|_, cx| host.read(cx).viewer.clone());
        assert!(
            cx.update(|_, cx| viewer.read(cx).tab.settle_task.is_some()),
            "initial paint should arm the navigation settle timer"
        );

        // Advance past navigation::SETTLE so the single settle notification fires.
        cx.executor().advance_clock(navigation::SETTLE);
        cx.run_until_parked();
        assert!(
            cx.update(|_, cx| viewer.read(cx).tab.settle_task.is_none()),
            "settle timer should disarm once settled"
        );

        // Once settled, an idle document must trigger zero paints across 10 seconds.
        let paints_at_rest = paints.load(Ordering::Relaxed);
        for _ in 0..500 {
            cx.executor().advance_clock(Duration::from_millis(20));
            cx.run_until_parked();
        }
        assert_eq!(
            paints.load(Ordering::Relaxed) - paints_at_rest,
            0,
            "idle opened document must do zero paints after navigation settle"
        );

        // Moving to another page re-arms debounce; moving again mid-window delays
        // settlement until SETTLE elapses after the final movement.
        viewer.update(cx, |viewer, cx| {
            viewer.jump(4);
            viewer.rested = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.update(|_, cx| viewer.read(cx).tab.settle_task.is_some()),
            "page movement should re-arm navigation settle debounce"
        );
        let paints_mid_debounce = paints.load(Ordering::Relaxed);
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        assert!(
            cx.update(|_, cx| viewer.read(cx).tab.settle_task.is_some()),
            "settle must not fire before navigation::SETTLE"
        );
        assert_eq!(paints.load(Ordering::Relaxed), paints_mid_debounce);

        viewer.update(cx, |viewer, cx| {
            viewer.scroll_by(0.0, 120.0);
            viewer.rested = true;
            cx.notify();
        });
        cx.run_until_parked();
        let paints_after_scroll = paints.load(Ordering::Relaxed);
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        assert!(
            cx.update(|_, cx| viewer.read(cx).tab.settle_task.is_some()),
            "mid-window movement must push the debounce deadline forward"
        );
        assert_eq!(paints.load(Ordering::Relaxed), paints_after_scroll);

        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        assert!(
            cx.update(|_, cx| viewer.read(cx).tab.settle_task.is_none()),
            "final movement should settle once navigation::SETTLE elapses"
        );
        assert!(
            cx.update(|_, cx| viewer.read(cx).can_navigate(Step::Back, cx)),
            "settled far movement should record navigation history"
        );
        assert_eq!(
            paints.load(Ordering::Relaxed) - paints_after_scroll,
            1,
            "settling should trigger exactly one notification paint"
        );

        // Idle again: zero paints for another 10 seconds.
        let paints_after_move = paints.load(Ordering::Relaxed);
        for _ in 0..500 {
            cx.executor().advance_clock(Duration::from_millis(20));
            cx.run_until_parked();
        }
        assert_eq!(
            paints.load(Ordering::Relaxed) - paints_after_move,
            0,
            "idle opened document must return to zero paints after moving and settling"
        );

        // Detaching clears debounce state and drops any pending task.
        viewer.update(cx, |viewer, cx| {
            viewer.detach(true, cx);
            assert!(viewer.tab.settle_mark.is_none());
            assert!(viewer.tab.settle_task.is_none());
        });

        let _ = fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn presenting_opening_indicator_dismisses_on_next_frame_without_waiting_for_settle(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let dir = crate::store::testing::scratch("presenting-dismiss");
        let path = dir.join("sample.pdf");
        let log_path = dir.join("viewer.jsonl");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let grant = Grant::acquire(path.clone()).unwrap();
        let pages = vec![
            PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                rotation: 0,
                user_unit: 1.0,
            };
            4
        ];

        let mut options = test_options();
        options.log = Some(log_path.clone());
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::application::install_test_workspace(cx);
            session::install(
                None,
                None,
                Recent::load(None, false).unwrap(),
                options.clone(),
                (900.0, 672.0),
                cx,
            );
        });

        let paints = Arc::new(AtomicUsize::new(0));
        let paints_for_view = paints.clone();
        let (host, cx) = cx.add_window_view(|window, cx| {
            let shared = cx.new(|cx| SharedDocument::new(path.clone(), "rev-1".into(), None, cx));
            let reader = Reader::inert(grant.clone(), pages.clone());
            let (client, _rx) = reader.subscribe();
            let viewer = cx.new(|cx| {
                let mut viewer = Viewer::new(options.clone(), "tab-1".into(), window, cx);
                viewer.tab.shared = Some(shared);
                viewer.tab.attached = true;
                viewer.status = Status::Presenting;
                viewer.rested = false;
                viewer.document = Some(Document {
                    grant: grant.clone(),
                    lease: None,
                    id: 1,
                    name: "sample.pdf".into(),
                    path: path.clone(),
                    search: None,
                    revision: Arc::from("rev-1"),
                    pages: pages.clone(),
                    pages_generation: 0,
                    reader: reader.clone(),
                    session: client,
                    text: Layer::default(),
                    tiles: Tiles::default(),
                    rotated_stand_ins: std::collections::HashMap::new(),
                    dropped_stand_ins: Vec::new(),
                    source: Source::Pdf(json!({"intent": "display"})),
                    appearance: 0,
                    edits: None,
                    changed_pages: Default::default(),
                    font_redraws: Default::default(),
                    previews: Vec::new(),
                    hidden: Vec::new(),
                    pictures: Default::default(),
                    settling: Default::default(),
                    _pump: Task::ready(()),
                    preview_cache: None,
                    preview_cached_pages: std::collections::HashSet::new(),
                    preview_cached_jpegs: std::collections::HashMap::new(),
                    preview_cached_jpeg_bytes: 0,
                    preview_loading_pages: std::collections::HashSet::new(),
                    preview_refused_bytes: std::collections::HashMap::new(),
                    preview_writing_pages: std::collections::HashSet::new(),
                    preview_warm_failed_pages: std::collections::HashSet::new(),
                    idle_preview_in_flight: None,
                    _preview_init_task: None,
                    _preview_warm_task: None,
                    base_retry_task: None,
                    labels: PageLabels::default(),
                });
                viewer
            });
            let observe = cx.observe(&viewer, |_, _, cx| cx.notify());
            PaintCounter {
                viewer,
                paints: paints_for_view,
                _observe: observe,
            }
        });

        // Initial draw (< 300 ms) plans the visible tiles without flashing the
        // opening indicator so fast opens never show it; drain the first-layout
        // chrome-sync frame that updates the toolbar zoom label from "–".
        cx.refresh().unwrap();
        let _ = cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let viewer = cx.update(|_, cx| host.read(cx).viewer.clone());
        assert!(
            cx.update(
                |window, cx| viewer.update(cx, |v, cx| v.opening_indicator(window, cx).is_none())
            ),
            "fast open (< 300 ms) must not flash the opening indicator"
        );

        // Once 300 ms elapse while tiles are still missing, the indicator reveals.
        viewer.update(cx, |v, cx| {
            v.opening_delay
                .force_elapsed_for_test(crate::viewport::LOADING_REVEAL_DELAY);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.update(
                |window, cx| viewer.update(cx, |v, cx| v.opening_indicator(window, cx).is_some())
            ),
            "slow open (>= 300 ms) must show the opening indicator while tiles are missing"
        );

        // Fulfill every planned tile and notify for the frame that draws the page.
        // The indicator must clear in that EXACT same frame so it is never drawn
        // on top of the painted page.
        let paints_before_ready = paints.load(Ordering::Relaxed);
        viewer.update(cx, |viewer, cx| {
            let mut generation = 1u64;
            while let Some(key) = viewer
                .document
                .as_mut()
                .and_then(|doc| doc.tiles.next_request(generation, &viewer.ledger))
            {
                let image = crate::viewport::page_picture(image::RgbaImage::new(1, 1)).unwrap();
                let doc = viewer.document.as_mut().unwrap();
                let delivered = doc.tiles.delivered(generation, true, &mut viewer.ledger);
                assert!(matches!(delivered, crate::tiles::Delivery::Ready(_)));
                doc.tiles.uploaded(&key, image, &mut viewer.ledger);
                generation += 1;
            }
            cx.notify();
        });
        cx.run_until_parked();

        assert!(
            paints.load(Ordering::Relaxed) > paints_before_ready,
            "the ready page frame must paint immediately"
        );
        assert!(
            cx.update(
                |window, cx| viewer.update(cx, |v, cx| v.opening_indicator(window, cx).is_none())
            ),
            "opening indicator must be dismissed on the exact frame the page paints"
        );
        assert!(
            cx.update(|_, cx| viewer.read(cx).rested),
            "rest should fire on the clean frame without an extra overlap frame"
        );
        let logged = fs::read_to_string(&log_path).unwrap_or_default();
        assert_eq!(
            logged
                .lines()
                .filter(|l| l.contains("\"event\":\"rest\""))
                .count(),
            1,
            "exactly one rest event should be logged once the clean frame paints"
        );
        assert_eq!(
            cx.update(|window, cx| window.simulate_next_frame(cx)),
            0,
            "no further animation frame should remain queued once settled"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// Two views of one document whose annotations were read, so page commands start, over an inert
    /// four-page reader that a reopen finds again. The viewer log is `log`.
    pub(in crate::viewport) struct Linked {
        pub dir: PathBuf,
        pub log: PathBuf,
        pub shared: Entity<SharedDocument>,
        pub a: Entity<Viewer>,
        pub b: Entity<Viewer>,
        _opened: Opened,
    }

    impl Render for Linked {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    pub(in crate::viewport) fn linked<'a>(
        cx: &'a mut TestAppContext,
        name: &str,
    ) -> (Entity<Linked>, &'a mut gpui::VisualTestContext) {
        let dir = crate::store::testing::scratch(name);
        let path = dir.join("pages.pdf");
        let log = dir.join("viewer.jsonl");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let mut options = test_options();
        options.log = Some(log.clone());
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::application::install_test_workspace(cx);
            session::install(
                None,
                None,
                Recent::load(None, false).unwrap(),
                options,
                (900.0, 672.0),
                cx,
            );
        });
        let opened = cx.update(|cx| {
            cx.global::<session::Session>()
                .readers
                .inert_pdf_pages(path.clone(), vec![PAGE; 4])
        });
        let revision = crate::engine::file_revision(&path).unwrap();
        let grant = opened.grant().clone();
        cx.add_window_view(|window, cx| {
            let mut edits = PilotEdit::new(path.clone(), None);
            edits.import(Vec::new(), &revision).unwrap();
            let shared =
                cx.new(|cx| SharedDocument::new(path.clone(), revision.clone(), Some(edits), cx));
            let a = cx.new(|cx| test_tab("tab-a", shared.clone(), &grant, window, cx));
            let b = cx.new(|cx| test_tab("tab-b", shared.clone(), &grant, window, cx));
            Linked {
                dir,
                log,
                shared,
                a,
                b,
                _opened: opened,
            }
        })
    }

    /// The viewer log's lines of `event` from tab `tab`.
    pub(in crate::viewport) fn logged(log: &std::path::Path, tab: &str, event: &str) -> Vec<Value> {
        fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["event"] == event && line["tab"] == tab)
            .collect()
    }

    /// The one-based pages of each page operation tab `tab` started.
    pub(in crate::viewport) fn operated(log: &std::path::Path, tab: &str) -> Vec<Value> {
        logged(log, tab, "page-operation")
            .into_iter()
            .map(|line| line["pages"].clone())
            .collect()
    }

    fn selected(viewer: &Entity<Viewer>, cx: &mut gpui::VisualTestContext) -> Vec<usize> {
        cx.update(|_, cx| viewer.read(cx).rail.selection.iter().copied().collect())
    }

    /// T2: pages 2 and 3 dragged to the end of four stay selected where they land, so Delete removes
    /// them and not the pages that moved up into their places; Undo and Redo carry the selection too.
    #[gpui::test]
    fn a_dragged_selection_follows_its_pages_through_the_move_undo_and_redo(
        cx: &mut TestAppContext,
    ) {
        let (linked, cx) = linked(cx, "drag-follows");
        let (shared, a, log) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            (linked.shared.clone(), linked.a.clone(), linked.log.clone())
        });
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.rail.selection.toggle(2);
                viewer.rail.selection.toggle(3);
                let targets = viewer.page_targets_at(2);
                viewer.drop_pages(targets, 4, window, cx);
            })
        });
        assert_eq!(
            operated(&log, "tab-a"),
            [json!([2, 3])],
            "the drag moves the selection"
        );
        // The worker has no store here: the move the drag asked for commits as another view's would.
        cx.run_until_parked();
        let moved = crate::history::pages::PageMap::move_pages(4, &[1, 2], 4).unwrap();
        cx.update(|_, cx| shared.update(cx, |shared, cx| shared.commit_moved(moved.clone(), cx)));
        cx.run_until_parked();
        assert_eq!(
            selected(&a, cx),
            [3, 4],
            "the moved pages stay selected where they landed"
        );
        a.update(cx, |viewer, cx| {
            let targets = viewer.page_targets();
            viewer.delete_pages(targets, None, cx);
        });
        assert_eq!(
            operated(&log, "tab-a").last(),
            Some(&json!([3, 4])),
            "Delete removes the dragged pages"
        );
        cx.run_until_parked();
        // Undo puts the pages back, and the selection with them; Redo moves both again.
        cx.update(|_, cx| shared.update(cx, |shared, cx| shared.commit_moved(moved.invert(), cx)));
        cx.run_until_parked();
        assert_eq!(selected(&a, cx), [2, 3], "Undo");
        cx.update(|_, cx| shared.update(cx, |shared, cx| shared.commit_moved(moved.clone(), cx)));
        cx.run_until_parked();
        assert_eq!(selected(&a, cx), [3, 4], "Redo");
        let dir = cx.update(|_, cx| linked.read(cx).dir.clone());
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    #[ignore = "requires matching evb-engine beside the test executable"]
    fn whiteboard_append_reopens_at_new_page_keeps_pen_and_undo_preserves_ink(
        cx: &mut TestAppContext,
    ) {
        use super::super::editor::Tool;
        use crate::{
            shell::{
                catalog::Command,
                commands::{Action, Origin},
            },
            store::Store,
        };
        use gpui::{Modifiers, MouseButton::Left};
        cx.executor().allow_parking();
        let dir = crate::store::testing::scratch("whiteboard-real-append");
        let store = Store::open(&dir.join("store")).unwrap();
        install(cx, Some(dir.clone()), Some(store));
        let path = crate::whiteboard::create_whiteboard_file(&dir).unwrap();
        let original = fs::read(&path).unwrap();
        let (view, cx) = cx.add_window_view(|window, cx| {
            Viewer::new(test_options(), "board-real".into(), window, cx)
        });
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.open_path(path.clone(), cx);
            });
        });
        let wait =
            |cx: &mut gpui::VisualTestContext, count: usize, page: usize, ink_count: usize| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
                loop {
                    cx.run_until_parked();
                    cx.update(|window, cx| {
                        window.draw(cx).clear(cx);
                    });
                    if cx.read(|cx| {
                        let viewer = view.read(cx);
                        viewer.pages().len() == count
                            && viewer.page == page
                            && !viewer.reopening()
                            && viewer.editable()
                            && viewer.shared().is_some_and(|owner| {
                                owner.read(cx).generation == viewer.shown_generation()
                                    && owner.read(cx).pages_blocked().is_none()
                            })
                            && viewer.document.as_ref().is_some_and(|doc| {
                                doc.text.placement(page).is_some() && doc.tiles.viewport_ready()
                            })
                            && viewer
                                .edit_snapshot()
                                .is_some_and(|(_, edits)| edits.live().count() == ink_count)
                    }) {
                        break;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "whiteboard did not reopen at page {page} of {count}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            };
        wait(cx, 1, 1, 0);
        cx.update(|window, cx| {
            let styles = &mut cx.global_mut::<Settings>().active.annotation_styles;
            styles.ink_color = Some("#1d4ed8".into());
            styles.ink_thickness = 3.25;
            view.update(cx, |viewer, cx| {
                assert!(viewer.is_whiteboard(cx));
                assert_eq!(viewer.editor.tool, Some(Tool::Draw));
                viewer.continuous = true;
                viewer.zoom_to(Zoom::Manual(1.05), viewer.centre());
                viewer.position_page(1);
                window.focus(&viewer.focus, cx);
                cx.notify();
            });
        });
        wait(cx, 1, 1, 0);
        let draw = |cx: &mut gpui::VisualTestContext, page: usize| {
            let (start, end) = cx.read(|cx| {
                let viewer = view.read(cx);
                let area = viewer.page_hitbox.as_ref().unwrap().bounds;
                let b = viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .text
                    .placement(page)
                    .unwrap()
                    .bounds;
                let left = b.left().max(area.left());
                let right = b.right().min(area.right());
                let top = b.top().max(area.top());
                let bottom = b.bottom().min(area.bottom());
                assert!(right > left && bottom > top, "page {page} is not in view");
                (
                    gpui::point(left + (right - left) * 0.3, top + (bottom - top) * 0.25),
                    gpui::point(left + (right - left) * 0.5, top + (bottom - top) * 0.45),
                )
            });
            cx.simulate_mouse_down(start, Left, Modifiers::none());
            cx.simulate_mouse_move(end, Some(Left), Modifiers::none());
            cx.simulate_mouse_up(end, Left, Modifiers::none());
            cx.run_until_parked();
        };
        draw(cx, 1);
        wait(cx, 1, 1, 1);
        let prior = cx.read(|cx| {
            let (_, edits) = view.read(cx).edit_snapshot().unwrap();
            let ink = edits.live().next().unwrap().clone();
            assert_eq!(ink.page_index, 0);
            assert_eq!(edits.live().count(), 1);
            ink.identity.id
        });
        // Exercise the actual page-flow strip, not just the command.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let geometry = viewer.geometry.as_ref().unwrap();
                viewer.scroll.top = (geometry.content_height - geometry.viewport_height).max(0.);
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        let strip = cx.read(|cx| {
            let viewer = view.read(cx);
            let area = viewer.page_hitbox.as_ref().unwrap().bounds;
            viewer.whiteboard_strip_bounds(area, cx).unwrap().center()
        });
        cx.simulate_click(strip, Modifiers::none());
        wait(cx, 2, 2, 1);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert_eq!(viewer.zoom, Zoom::Manual(1.05));
                assert_eq!(viewer.editor.tool, Some(Tool::Draw));
                assert!(viewer.focus.is_focused(window));
                assert_eq!(viewer.tool_style(Action::Draw, cx).0, "#1d4ed8");
                assert_eq!(
                    cx.global::<Settings>()
                        .active
                        .annotation_styles
                        .ink_thickness,
                    3.25
                );
                let (_, edits) = viewer.edit_snapshot().unwrap();
                assert!(edits.get(&prior).is_some());
                assert!(edits.dirty());
            })
        });
        draw(cx, 2);
        wait(cx, 2, 2, 2);
        cx.read(|cx| {
            let (_, edits) = view.read(cx).edit_snapshot().unwrap();
            assert_eq!(edits.live().count(), 2);
            assert!(edits.live().any(|ink| ink.page_index == 1));
        });
        let undo = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.run_action(Action::Reader(Command::Undo), Origin::Keyboard, window, cx)
                })
            })
        };
        undo(cx); // undo the newly made ink, not the append.
        wait(cx, 2, 2, 1);
        cx.read(|cx| {
            let (_, edits) = view.read(cx).edit_snapshot().unwrap();
            assert_eq!(edits.live().count(), 1);
            assert!(edits.get(&prior).is_some());
        });
        undo(cx); // one undo for the page addition.
        wait(cx, 1, 1, 1);
        cx.read(|cx| {
            let (_, edits) = view.read(cx).edit_snapshot().unwrap();
            assert_eq!(edits.live().count(), 1);
            assert_eq!(edits.get(&prior).unwrap().page_index, 0);
            assert!(edits.dirty());
        });
        assert_eq!(fs::read(&path).unwrap(), original);
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn whiteboard_append_navigation_uses_only_the_initiating_views_anchor(cx: &mut TestAppContext) {
        let (linked, cx) = linked(cx, "whiteboard-append-anchor");
        let (a, b, dir) = cx.read(|cx| {
            let linked = linked.read(cx);
            (linked.a.clone(), linked.b.clone(), linked.dir.clone())
        });
        cx.update(|_, cx| {
            a.update(cx, |viewer, _| {
                viewer.zoom = Zoom::Manual(1.45);
                viewer.editor.tool = Some(super::super::editor::Tool::Draw);
                let mut view = viewer.capture_view();
                let map = crate::history::pages::PageMap::insert(4, 4, 1).unwrap();
                let moved = Ok(Some(map));
                let anchor = Viewer::blank_insert_anchor(Some((7, 4)), 8, &moved).unwrap();
                Viewer::follow(
                    &mut view,
                    &mut viewer.tab.history,
                    moved.as_ref().unwrap().as_ref().unwrap(),
                );
                view.go_to(anchor);
                assert_eq!(view.page(), 5);
                assert_eq!(view.zoom, Zoom::Manual(1.45));
                assert_eq!(viewer.editor.tool, Some(super::super::editor::Tool::Draw));
                assert!(Viewer::blank_insert_anchor(Some((7, 4)), 9, &moved).is_none());
                assert!(Viewer::blank_insert_anchor(None, 8, &moved).is_none());
            });
            assert_ne!(b.read(cx).page, 5);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A view that starts from another one, by a split or a move to another window, ends on the pages
    /// as they are now with its open note, whenever they moved: before the other view's seed was taken
    /// (its own refresh had failed) or between the seed and the new view.
    #[gpui::test]
    fn a_view_seeded_before_the_pages_moved_follows_them(cx: &mut TestAppContext) {
        use crate::history::pages::PageMap;
        for (case, stale_source, deleted) in [
            ("late-move", false, false),
            ("late-delete", false, true),
            ("stale-move", true, false),
            ("stale-delete", true, true),
        ] {
            let (linked, cx) = linked(cx, case);
            let (a, shared, dir) = cx.read(|cx| {
                let linked = linked.read(cx);
                (linked.a.clone(), linked.shared.clone(), linked.dir.clone())
            });
            let map = if deleted {
                PageMap::delete(4, &[1]).unwrap()
            } else {
                PageMap::move_pages(4, &[1], 4).unwrap()
            };
            let commit = |cx: &mut gpui::App| {
                fs::write(dir.join("pages.pdf"), b"%PDF-1.4\n% moved\n").unwrap();
                let readers = &cx.global::<session::Session>().readers;
                let opened = readers
                    .inert_pdf_pages(dir.join("pages.pdf"), vec![PAGE; 4 - usize::from(deleted)]);
                shared.update(cx, |shared, cx| {
                    shared.commit_pages_for_test(map.clone(), vec![], cx)
                });
                opened
            };
            a.update(cx, |viewer, cx| {
                viewer.page = 2;
                let note = NoteDraft::sticky(1, PAGE, [30., 150.], "#ffd400").unwrap();
                viewer.editor.restore_note(note, None, cx);
            });
            // The registry finds a reader only while somebody holds it.
            let mut opened = None;
            if stale_source {
                // Neither view can read the new file.
                cx.update(|_, cx| {
                    let readers = cx.global::<session::Session>().readers.clone();
                    for _ in 0..2 {
                        let _ = readers
                            .push_open_gate()
                            .send(Err(Error::new("unreadable", "unreadable")));
                    }
                    opened = Some(commit(cx));
                });
                cx.run_until_parked();
            }
            let seeds = cx.read(|cx| {
                let a = a.read(cx);
                [a.snapshot(cx).unwrap(), a.linked_seed(cx).unwrap()]
            });
            if !stale_source {
                opened = Some(cx.update(|_, cx| commit(cx)));
            }
            let views = cx.update(|window, cx| {
                seeds.map(|seed| cx.new(|cx| Viewer::tab(test_options(), seed, window, cx)))
            });
            cx.read(|cx| {
                assert!(views[0].read(cx).note_waits_for_pages(cx), "{case}: locked");
            });
            cx.run_until_parked();
            cx.read(|cx| {
                for view in &views {
                    let view = view.read(cx);
                    assert_eq!(
                        view.shown_generation(),
                        shared.read(cx).generation,
                        "{case}"
                    );
                    assert_eq!(view.page, if deleted { 2 } else { 4 }, "{case}");
                    assert_eq!(view.pages().len(), 4 - usize::from(deleted), "{case}");
                    assert!(!view.note_waits_for_pages(cx), "{case}: free again");
                }
                let note = views[0].read(cx).note_draft(cx);
                let page = note.map(|note| note.annotation().page_index);
                assert_eq!(page, (!deleted).then_some(3), "{case}");
                assert!(
                    views[1].read(cx).note_draft(cx).is_none(),
                    "a split has no card"
                );
            });
            drop(opened);
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// T2 and T3: view A moves page 2 to the end. View B, which selected page 2, refuses a command
    /// until it has read the new bytes, then names the same page at its new place.
    #[gpui::test]
    fn a_linked_views_reorder_refuses_stale_pages_and_the_selection_follows(
        cx: &mut TestAppContext,
    ) {
        let (linked, cx) = linked(cx, "linked-follows");
        let (shared, b, log) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            (linked.shared.clone(), linked.b.clone(), linked.log.clone())
        });
        cx.update(|_, cx| b.update(cx, |viewer, _| viewer.rail.selection.toggle(2)));
        let moved = crate::history::pages::PageMap::move_pages(4, &[1], 4).unwrap();
        cx.update(|_, cx| shared.update(cx, |shared, cx| shared.commit_moved(moved, cx)));
        // B still shows the old bytes: its page 2 is now page 4, and page 3 sits at 2.
        b.update(cx, |viewer, cx| {
            let targets = viewer.page_targets();
            assert_eq!(targets.pages, [1]);
            viewer.delete_pages(targets, None, cx);
        });
        assert!(
            !cx.update(|_, cx| shared.read(cx).paging()),
            "a command on the old places does not start"
        );
        let refused = logged(&log, "tab-b", "page-operation-refused");
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0]["code"], "stale");
        cx.run_until_parked();
        assert_eq!(
            selected(&b, cx),
            [4],
            "B's selection follows page 2 to the end"
        );
        let (targets, generation) =
            cx.update(|_, cx| (b.read(cx).page_targets(), shared.read(cx).generation));
        assert_eq!(
            targets,
            super::super::pages::Targets {
                pages: vec![3],
                generation
            }
        );
        let dir = cx.update(|_, cx| linked.read(cx).dir.clone());
        let _ = fs::remove_dir_all(dir);
    }

    /// T1: a right-click on page 3 while page 4 is current opens the command list on page 3, and
    /// Delete Pages removes page 3 even after the current page moved on. A right-click on a selected
    /// page takes the selection. A change of the pages while the list is open refuses its commands.
    #[gpui::test]
    fn a_page_menu_acts_on_the_pages_it_opened_on(cx: &mut TestAppContext) {
        let (linked, cx) = linked(cx, "page-menu");
        let (shared, a, log) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            (linked.shared.clone(), linked.a.clone(), linked.log.clone())
        });
        let choose = |action: Action, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                a.update(cx, |viewer, cx| {
                    let choice = viewer
                        .controls
                        .menu_choice(action, cx)
                        .expect("the command is offered");
                    viewer.chosen(choice, window, cx);
                })
            })
        };
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.page = 4;
                viewer.page_menu(Some(3), gpui::point(px(10.), px(10.)), window, cx);
                // Momentum after the right-click scrolls on.
                viewer.page = 2;
            })
        });
        choose(Action::DeletePages, cx);
        assert_eq!(
            operated(&log, "tab-a"),
            [json!([3])],
            "the page right-clicked"
        );
        cx.run_until_parked();
        // A selected page takes the selection; another page only itself.
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.rail.selection.toggle(1);
                viewer.rail.selection.toggle(3);
                assert_eq!(viewer.page_targets_at(3).pages, [0, 2]);
                assert_eq!(viewer.page_targets_at(4).pages, [3]);
                viewer.page_menu(Some(4), gpui::point(px(10.), px(10.)), window, cx);
            })
        });
        choose(Action::RotatePagesClockwise, cx);
        assert_eq!(operated(&log, "tab-a").last(), Some(&json!([4])));
        cx.run_until_parked();
        // The pages change while the list is open: its commands name the old places and are refused.
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.page_menu(Some(3), gpui::point(px(10.), px(10.)), window, cx)
            })
        });
        let moved = crate::history::pages::PageMap::move_pages(4, &[2], 0).unwrap();
        cx.update(|_, cx| shared.update(cx, |shared, cx| shared.commit_moved(moved, cx)));
        choose(Action::DeletePages, cx);
        assert_eq!(operated(&log, "tab-a").len(), 3);
        assert!(!cx.update(|_, cx| shared.read(cx).paging()));
        assert_eq!(
            logged(&log, "tab-a", "page-operation-refused")
                .last()
                .map(|line| line["code"].clone()),
            Some(json!("stale"))
        );
        cx.run_until_parked();
        let dir = cx.update(|_, cx| linked.read(cx).dir.clone());
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_captured_delete_cannot_start_on_a_read_only_document(cx: &mut TestAppContext) {
        let (linked, cx) = linked(cx, "read-only-page-menu");
        let (shared, a, log, dir) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            (
                linked.shared.clone(),
                linked.a.clone(),
                linked.log.clone(),
                linked.dir.clone(),
            )
        });
        let delete = cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.page_menu(Some(3), gpui::point(px(10.), px(10.)), window, cx);
                viewer
                    .controls
                    .menu_choice(Action::DeletePages, cx)
                    .unwrap()
            })
        });
        shared.update(cx, |shared, cx| {
            shared.edits = None;
            shared.commit_moved(
                crate::history::pages::PageMap::move_pages(4, &[2], 0).unwrap(),
                cx,
            );
        });
        cx.update(|window, cx| a.update(cx, |viewer, cx| viewer.chosen(delete, window, cx)));
        assert!(operated(&log, "tab-a").is_empty());
        assert!(!cx.update(|_, cx| shared.read(cx).paging()));
        cx.run_until_parked();
        let _ = fs::remove_dir_all(dir);
    }

    /// C3: F10 opens the application menu anchored to its button, not a modal list, with the menu
    /// bar's commands; a page's menu offers Stable's page commands for the page it opened on.
    #[gpui::test]
    fn menus_are_anchored_not_modal(cx: &mut TestAppContext) {
        let (linked, cx) = linked(cx, "anchored-menus");
        let a = cx.update(|_, cx| linked.read(cx).a.clone());
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(
                    Action::Menu,
                    crate::shell::commands::Origin::Keyboard,
                    target,
                    window,
                    cx,
                );
                assert_eq!(viewer.controls.dialog_kind(), None, "no modal list");
                assert!(viewer.controls.menu_open(cx));
                let choices = viewer.controls.choices(cx);
                for id in ["open-file", "insert-pages-after", "zoom", "fullscreen"] {
                    assert!(choices.contains(&id), "{id} in {choices:?}");
                }
                assert!(
                    !choices.contains(&"delete-pages"),
                    "delete-pages stays disabled in global Pages menu when nothing is selected"
                );
                viewer.page_menu(Some(2), gpui::point(px(10.), px(10.)), window, cx);
                assert_eq!(viewer.controls.dialog_kind(), None);
                assert_eq!(
                    viewer.controls.choices(cx),
                    [
                        "delete-pages",
                        "extract-pages",
                        "export-images",
                        "rotate-pages-cw",
                        "rotate-pages-ccw",
                        "crop",
                        "split-pages",
                        "insert-pages-before",
                        "insert-pages-after",
                        "insert-blank-page",
                    ],
                    "page commands are available before the catalog enables Set Opening Page"
                );
            })
        });
        let dir = cx.update(|_, cx| linked.read(cx).dir.clone());
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn agent_undo_leaves_pending_bookmark_and_rotated_page_alone(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler as _;
        let (dir, view, cx) = editable_tab("agent-undo-rename", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                // Inert reader, post-rotation geometry and the corresponding native file entry.
                viewer.document.as_mut().unwrap().pages[0].rotation = 90;
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.record_rotation_for_test(
                    viewer.pages(),
                    crate::history::metadata::Metadata {
                        bookmarks: Some(vec![json!({"title":"Original","pageIndex":0,"items":[]})]),
                        ..Default::default()
                    },
                );
                assert!(viewer.commit_edits(edits, cx));
                assert_eq!(viewer.agent_tab(cx).undo.as_deref(), Some("rotate page 1"));
                let field = viewer.start_bookmark_rename_for_test(window, cx);
                field.update(cx, |f, cx| {
                    f.replace_text_in_range(None, "Pending", window, cx)
                });
                assert!(viewer.has_typed_value(cx));
                let advertised = viewer.agent_tab(cx).undo;
                let result =
                    viewer.agent_action("history.undo", &serde_json::Map::new(), false, window, cx);
                if let Ok(crate::viewport::agent::Run::Done(reply)) = &result {
                    panic!("Undo reported {reply} with an uncommitted title");
                }
                assert!(result.is_err());
                assert_eq!(advertised, None);
                assert_eq!(viewer.pages()[0].rotation, 90);
                assert_eq!(
                    viewer
                        .edit_snapshot()
                        .unwrap()
                        .1
                        .metadata()
                        .bookmarks
                        .as_ref()
                        .unwrap()[0]["title"],
                    "Original"
                );
                assert!(viewer.is_typing_bookmark_title());
                assert_eq!(field.read(cx).text(), "Pending");
                assert_eq!(
                    viewer
                        .edit_snapshot()
                        .unwrap()
                        .1
                        .step_label(false)
                        .as_deref(),
                    Some("rotate page 1")
                );
            });
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn agent_undo_preserves_pending_note(cx: &mut TestAppContext) {
        pending_text_undo(
            cx,
            NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap(),
            "agent-undo-note",
        );
    }

    #[gpui::test]
    fn agent_undo_preserves_pending_free_text(cx: &mut TestAppContext) {
        pending_text_undo(
            cx,
            NoteDraft::new(0, PAGE, [20., 80., 200., 120.], 22.).unwrap(),
            "agent-undo-label",
        );
    }

    fn pending_text_undo(cx: &mut TestAppContext, mut draft: NoteDraft, name: &str) {
        let (dir, view, cx) = editable_tab(name, cx);
        draft.text = "Pending".into();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits
                    .highlight(0, PAGE, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
                    .unwrap();
                assert!(viewer.commit_edits(edits, cx));
                let step = viewer.agent_tab(cx).undo.unwrap();
                viewer.edit_draft(draft.clone(), window, cx);
                assert!(viewer.agent_tab(cx).undo.is_none());
                for dry in [true, false] {
                    assert!(
                        viewer
                            .agent_action("history.undo", &serde_json::Map::new(), dry, window, cx)
                            .is_err()
                    );
                }
                assert_eq!(viewer.note_draft(cx).unwrap().text, draft.text);
                assert_eq!(
                    viewer.edit_snapshot().unwrap().1.step_label(false),
                    Some(step)
                );
            });
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn agent_undo_reports_the_step_from_the_snapshot(cx: &mut TestAppContext) {
        use crate::viewport::agent::Run;
        let (linked, cx) = linked(cx, "agent-undo-step");
        let (view, dir) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            (linked.a.clone(), linked.dir.clone())
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert!(viewer.agent_tab(cx).undo.is_none());
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
                note.text = "Review".into();
                edits.accept_sticky(note).unwrap();
                assert!(viewer.commit_edits(edits, cx));
                let step = viewer.agent_tab(cx).undo.unwrap();
                assert!(step.contains("page 1"));
                let id = "history.undo";
                let Run::Done(reply) = viewer
                    .agent_action(id, &serde_json::Map::new(), false, window, cx)
                    .unwrap()
                else {
                    panic!("annotation history should complete synchronously")
                };
                assert_eq!(reply["step"], step);
                assert!(viewer.agent_tab(cx).undo.is_none());
            });
        });
        cx.run_until_parked();
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn agent_rotation_previews_and_dispatches_the_same_named_pages(cx: &mut TestAppContext) {
        let (linked, cx) = linked(cx, "agent-named-rotation");
        let (view, log, dir) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            (linked.a.clone(), linked.log.clone(), linked.dir.clone())
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.page = 4;
                viewer.rail.selection.toggle(2);
                let id = "page_ops.rotate_ccw_selected";
                let input = json!({"range":"1,3"});
                let input = input.as_object().unwrap();
                let preview = viewer.agent_action(id, input, true, window, cx).unwrap();
                let crate::viewport::agent::Run::Done(reply) = preview else {
                    panic!("expected preview")
                };
                assert_eq!(reply["selectedPages"], json!([1, 3]));
                assert_eq!(reply["clockwiseDegrees"], 270);
                let legacy = viewer
                    .agent_action(id, &serde_json::Map::new(), true, window, cx)
                    .unwrap();
                let crate::viewport::agent::Run::Done(reply) = legacy else {
                    panic!("expected preview")
                };
                assert_eq!(reply["selectedPages"], json!([2]));
                assert!(
                    viewer
                        .agent_action(
                            id,
                            json!({"pages":[1,1]}).as_object().unwrap(),
                            false,
                            window,
                            cx
                        )
                        .is_err()
                );
                assert!(operated(&log, "tab-a").is_empty());
                let _ = viewer.agent_action(id, input, false, window, cx).unwrap();
                assert_eq!(viewer.page, 4);
            });
        });
        assert_eq!(operated(&log, "tab-a"), [json!([1, 3])]);
        assert_eq!(selected(&view, cx), [2]);
        cx.run_until_parked();
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn global_rotate_acts_on_the_current_page_and_delete_needs_a_selection(
        cx: &mut TestAppContext,
    ) {
        let (linked, cx) = linked(cx, "global-pages-selection");
        let (shared, a, log) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            (linked.shared.clone(), linked.a.clone(), linked.log.clone())
        });
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.page = 2;
                let target = viewer.document.as_ref().map(|doc| doc.id);
                // Nothing is ticked: Rotate and Extract are for the current page, Delete waits.
                viewer.dispatch(
                    Action::Menu,
                    crate::shell::commands::Origin::Keyboard,
                    target,
                    window,
                    cx,
                );
                let choices = viewer.controls.choices(cx);
                assert!(choices.contains(&"insert-pages-after"));
                for id in ["extract-pages", "rotate-pages-cw", "rotate-pages-ccw"] {
                    assert!(choices.contains(&id), "{id} acts on the current page");
                }
                assert!(!choices.contains(&"delete-pages"));
                viewer.close_menu(window, cx);
                use crate::shell::commands::Origin;
                // Delete never falls back to the current page, and the assistant's commands are for
                // selected pages only.
                for (action, origin) in [
                    (Action::DeletePages, Origin::Menu),
                    (Action::RotatePagesClockwise, Origin::Agent),
                    (Action::ExtractPages, Origin::Agent),
                ] {
                    viewer.dispatch(action, origin, target, window, cx);
                }
                assert!(!viewer.controls.picking());
            })
        });
        assert!(operated(&log, "tab-a").is_empty());
        assert!(!cx.update(|_, cx| shared.read(cx).paging()));

        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(
                    Action::RotatePagesClockwise,
                    crate::shell::commands::Origin::Menu,
                    target,
                    window,
                    cx,
                );
            })
        });
        assert_eq!(
            operated(&log, "tab-a"),
            [json!([2])],
            "Rotate turns the current page"
        );
        cx.run_until_parked();

        // Page context menu on clicked page 2 still acts on page 2 even with nothing selected.
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.page_menu(Some(2), gpui::point(px(10.), px(10.)), window, cx);
                let choice = viewer
                    .controls
                    .menu_choice(Action::DeletePages, cx)
                    .expect("page menu still offers Delete on clicked page");
                viewer.chosen(choice, window, cx);
            })
        });
        assert_eq!(operated(&log, "tab-a"), [json!([2]), json!([2])]);
        cx.run_until_parked();
        let dir = cx.update(|_, cx| linked.read(cx).dir.clone());
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn global_insert_pages_appends_at_end_while_page_menu_inserts_after_clicked_page(
        cx: &mut TestAppContext,
    ) {
        let (linked, cx) = linked(cx, "global-insert-append");
        let (a, log, dir) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            (linked.a.clone(), linked.log.clone(), linked.dir.clone())
        });
        let extra = dir.join("extra.pdf");
        fs::write(&extra, b"%PDF-1.4\n").unwrap();

        // Page 2 is current and selected on a 4-page PDF: global Insert Pages must append after page 4.
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.page = 2;
                viewer.rail.selection.toggle(2);
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(
                    Action::InsertPagesAfter,
                    crate::shell::commands::Origin::Platform,
                    target,
                    window,
                    cx,
                );
            })
        });
        assert!(cx.did_prompt_for_paths());
        let extra_global = extra.clone();
        cx.simulate_path_prompt_response(move |_| Some(vec![extra_global]));
        cx.run_until_parked();
        let ops = logged(&log, "tab-a", "page-operation");
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0]["operation"], "insert");
        assert_eq!(
            ops[0]["after"], 4,
            "global Insert Pages must append after the last page"
        );

        // Page context menu Insert After on page 2 must still insert after page 2.
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.rail.selection.clear();
                viewer.page_menu(Some(2), gpui::point(px(10.), px(10.)), window, cx);
                let choice = viewer
                    .controls
                    .menu_choice(Action::InsertPagesAfter, cx)
                    .expect("page menu offers Insert After");
                viewer.chosen(choice, window, cx);
            })
        });
        assert!(cx.did_prompt_for_paths());
        let extra_ctx = extra.clone();
        cx.simulate_path_prompt_response(move |_| Some(vec![extra_ctx]));
        cx.run_until_parked();
        let ops = logged(&log, "tab-a", "page-operation");
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[1]["operation"], "insert");
        assert_eq!(
            ops[1]["after"], 2,
            "page context menu Insert After must insert after the clicked page"
        );
        let _ = fs::remove_dir_all(dir);
    }

    /// The document keeps 32 page maps. Page 1 moved to place 2 and 31 rotations after it still lead
    /// there; one more rotation drops the move, and where page 1 went is then unknown, not place 1.
    #[gpui::test]
    fn moves_since_says_when_a_page_map_is_no_longer_kept(cx: &mut TestAppContext) {
        use crate::{history::pages::PageMap, workspace::document::Forgotten};
        let (linked, cx) = linked(cx, "moves-kept");
        let shared = cx.update(|_, cx| linked.read(cx).shared.clone());
        let commit = |map: PageMap, cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| shared.update(cx, |shared, cx| shared.commit_moved(map, cx)))
        };
        commit(PageMap::move_pages(4, &[0], 2).unwrap(), cx);
        for _ in 0..31 {
            commit(PageMap::touch(4, &[2]).unwrap(), cx);
        }
        let kept = cx.update(|_, cx| shared.read(cx).moves_since(0));
        assert_eq!(
            kept.unwrap().unwrap().map(0),
            Some(1),
            "32 maps: page 1 is at place 2"
        );
        commit(PageMap::touch(4, &[2]).unwrap(), cx);
        cx.update(|_, cx| {
            let shared = shared.read(cx);
            assert_eq!(
                shared.moves_since(0),
                Err(Forgotten),
                "33 maps: the move is gone"
            );
            let since = shared.moves_since(1).unwrap().unwrap();
            assert_eq!(
                since.map(1),
                Some(1),
                "after the move, rotations keep every place"
            );
        });
        cx.run_until_parked();
        let dir = cx.update(|_, cx| linked.read(cx).dir.clone());
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_import_accepts_ink_and_notes_and_undo_keeps_the_saved_page(
        cx: &mut TestAppContext,
    ) {
        use crate::{pilot_edit::NoteDraft, viewport::editor::Tool};
        let (dir, view, cx) = editable_tab("while-reading", cx);
        let shared = cx.update(|_, cx| view.read(cx).shared().unwrap().clone());
        shared.update(cx, |doc, cx| {
            doc.edits = Some(PilotEdit::new(dir.join("sample.pdf"), None));
            cx.notify();
        });
        cx.run_until_parked();
        let bounds = page_bounds(&view, cx).unwrap();
        let at = bounds.origin + gpui::point(px(40.), px(50.));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let focus = viewer.focus_state(window, cx);
                assert!(Action::Draw.state(focus).enabled);
                assert!(!Action::DeletePages.state(focus).enabled);
                viewer.arm(Tool::Draw, cx);
                assert!(viewer.stroke_from(at));
                viewer.stroke_to(at + gpui::point(px(30.), px(45.)));
                viewer.stroke_end(cx);
                viewer.arm(Tool::Note, cx);
                assert!(viewer.note_pointer(at, false, window, cx));
            })
        });
        cx.simulate_input("Made during import");
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.commit_note(window, cx)));
        shared.update(cx, |doc, cx| {
            let edits = doc.edits.as_mut().unwrap();
            assert_eq!(edits.live().count(), 2);
            assert!(!edits.needs_import_for_save(), "both are new");
            let mut saved = NoteDraft::sticky(3, PAGE, [62., 188.], "#00ffff")
                .unwrap()
                .annotation()
                .clone();
            saved.fields["contents"] = json!("From the PDF");
            saved.identity.pdf_ref = Some("17 0 R".into());
            edits.import(vec![saved], "rev-1").unwrap();
            assert!(!edits.needs_import_for_save());
            assert!(
                edits
                    .live()
                    .any(|note| note.fields.get("contents") == Some(&json!("Made during import")))
            );
            assert_eq!(edits.live().count(), 3);
            assert!(edits.undo() && edits.undo());
            assert_eq!(edits.live().count(), 1);
            assert_eq!(edits.live().next().unwrap().page_index, 3);
            assert!(!edits.dirty());
            assert!(edits.redo() && edits.redo());
            assert_eq!(edits.live().count(), 3);
            cx.notify();
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_failed_reopen_cannot_put_ink_or_a_note_on_the_replacement_page(cx: &mut TestAppContext) {
        use crate::{history::pages::PageMap, selection::layer::Placement, viewport::editor::Tool};
        use gpui::{Bounds, point, px, size};

        let (linked, cx) = linked(cx, "stale-annotation");
        let (shared, b, dir) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            (linked.shared.clone(), linked.b.clone(), linked.dir.clone())
        });
        let path = dir.join("pages.pdf");
        let away = dir.join("away.pdf");
        let place = Placement {
            number: 1,
            matrix: [1., 0., 0., -1., 0., 792.],
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(612.), px(792.))),
            view: PAGE.view_box,
        };
        let draw = |viewer: &mut Viewer, cx: &mut Context<Viewer>| {
            viewer
                .document
                .as_mut()
                .unwrap()
                .text
                .place(std::iter::once(place));
            viewer.arm(Tool::Draw, cx);
            viewer.stroke_from(point(px(60.), px(80.)));
            viewer.stroke_to(point(px(220.), px(150.)));
            viewer.stroke_end(cx);
        };
        fs::rename(&path, &away).unwrap();
        shared.update(cx, |shared, cx| {
            shared.commit_moved(PageMap::move_pages(4, &[0], 2).unwrap(), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            b.update(cx, draw);
            assert_eq!(shared.read(cx).edits.as_ref().unwrap().live().count(), 0);
            b.update(cx, |viewer, cx| {
                viewer.arm(Tool::Note, cx);
                viewer.note_pointer(point(px(60.), px(80.)), false, window, cx);
                assert!(!viewer.editor.composing());
                assert_eq!(
                    viewer.editor.notice_json(),
                    json!({"key": "errors.pageOps.changed"})
                );
            });
        });
        fs::rename(&away, &path).unwrap();
        cx.update(|_, cx| shared.update(cx, |_, cx| cx.notify()));
        cx.run_until_parked();
        cx.update(|_, cx| {
            b.update(cx, draw);
            assert_eq!(shared.read(cx).edits.as_ref().unwrap().live().count(), 1);
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn reopening_unchanged_pages_restores_running_and_finished_searches(cx: &mut TestAppContext) {
        let (linked, cx) = linked(cx, "save-with-search");
        let (view, dir) = cx.read(|cx| {
            let linked = linked.read(cx);
            (linked.a.clone(), linked.dir.clone())
        });
        let query = crate::search::Query {
            text: "R[oa]w".into(),
            match_case: true,
            whole_word: true,
            use_regex: true,
        };
        for (running, cancelled, error) in [
            (false, false, None),
            (true, false, None),
            (false, true, None),
            (false, false, Some("Search failed".to_owned())),
        ] {
            view.update_in(cx, |viewer, _, cx| {
                viewer.tab.sidebar = Some(Sidebar::new(query.text.clone(), cx));
                viewer.search_from(query.clone(), None, cx);
                let found = viewer.found_mut().unwrap();
                found.searching = running;
                found.cancelled = cancelled;
                found.error = error.clone();
                viewer.reopen(dir.join("pages.pdf"), None, 0, Ok(None), cx);
            });
            cx.run_until_parked();
            cx.read(|cx| {
                let viewer = view.read(cx);
                assert!(!viewer.reopening());
                let expected = (!cancelled && error.is_none()).then_some(&query);
                assert_eq!(viewer.found().map(|found| &found.query), expected);
            });
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// A reopen that fails leaves the view on the bytes it shows: its commands stay refused, and the
    /// next reopen that succeeds carries the selection. A view that missed more page maps than the
    /// document keeps drops its selection instead of guessing.
    #[gpui::test]
    fn a_failed_reopen_keeps_page_commands_refused_until_the_view_reads_the_change(
        cx: &mut TestAppContext,
    ) {
        use crate::history::pages::PageMap;
        let (linked, cx) = linked(cx, "failed-reopen");
        let (shared, b, log, dir) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            (
                linked.shared.clone(),
                linked.b.clone(),
                linked.log.clone(),
                linked.dir.clone(),
            )
        });
        let path = dir.join("pages.pdf");
        let away = dir.join("away.pdf");
        cx.update(|_, cx| b.update(cx, |viewer, _| viewer.rail.selection.toggle(1)));
        // The bytes cannot be read: B's reopen fails and it keeps showing page 1 first.
        fs::rename(&path, &away).unwrap();
        let moved = PageMap::move_pages(4, &[0], 2).unwrap();
        cx.update(|_, cx| shared.update(cx, |shared, cx| shared.commit_moved(moved, cx)));
        cx.run_until_parked();
        assert!(
            logged(&log, "tab-b", "reopened").is_empty(),
            "the reopen failed"
        );
        assert_eq!(selected(&b, cx), [1]);
        b.update(cx, |viewer, cx| {
            let targets = viewer.page_targets();
            assert_eq!(targets.pages, [0]);
            viewer.delete_pages(targets, None, cx);
        });
        assert!(
            !cx.update(|_, cx| shared.read(cx).paging()),
            "nothing starts"
        );
        let refused = logged(&log, "tab-b", "page-operation-refused");
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0]["code"], "stale");
        // The bytes are back: the next change of the document reads them, and page 1 is at place 2.
        fs::rename(&away, &path).unwrap();
        cx.update(|_, cx| shared.update(cx, |_, cx| cx.notify()));
        cx.run_until_parked();
        assert_eq!(logged(&log, "tab-b", "reopened").len(), 1);
        assert_eq!(selected(&b, cx), [2], "the selection follows page 1");
        let (targets, generation) =
            cx.update(|_, cx| (b.read(cx).page_targets(), shared.read(cx).generation));
        assert_eq!((targets.pages, targets.generation), (vec![1], generation));
        // B misses 33 page maps: where page 1 went is unknown, so nothing stays selected.
        fs::rename(&path, &away).unwrap();
        shared.update(cx, |shared, cx| {
            shared.commit_moved(PageMap::move_pages(4, &[1], 4).unwrap(), cx);
            for _ in 0..32 {
                shared.commit_moved(PageMap::touch(4, &[0]).unwrap(), cx);
            }
        });
        cx.run_until_parked();
        fs::rename(&away, &path).unwrap();
        cx.update(|_, cx| shared.update(cx, |_, cx| cx.notify()));
        cx.run_until_parked();
        assert_eq!(logged(&log, "tab-b", "reopened").len(), 2);
        assert!(
            selected(&b, cx).is_empty(),
            "no guess at where the page went"
        );
        let notice = cx.update(|_, cx| b.read(cx).editor.notice_json());
        assert_eq!(notice, json!({"key": "errors.pageOps.changed"}));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn tab_lifecycle_respects_policy_tier_protection_and_activation_order() {
        let tabs = vec![
            TabLifecycleInput {
                id: "t1",
                visible: true,
                has_document: true,
                protected: false,
            },
            TabLifecycleInput {
                id: "t2",
                visible: false,
                has_document: true,
                protected: false,
            },
            TabLifecycleInput {
                id: "t3",
                visible: false,
                has_document: true,
                protected: false,
            },
            TabLifecycleInput {
                id: "t4",
                visible: false,
                has_document: true,
                protected: true,
            },
        ];
        let order = vec![
            "t1".to_owned(),
            "t3".to_owned(),
            "t2".to_owned(),
            "t4".to_owned(),
        ];

        // Small tier + Conservative keeps 1 recent background tab (t3) + protected t4; t2 goes Cold.
        let small =
            resolve_tab_lifecycle(&tabs, &order, Tier::Small, TabMemoryPolicy::Conservative);
        assert_eq!(
            small,
            vec![
                ("t1".into(), TabTemperature::Hot),
                ("t2".into(), TabTemperature::Cold),
                ("t3".into(), TabTemperature::Warm),
                ("t4".into(), TabTemperature::Warm),
            ]
        );

        // Aggressive evicts every unprotected background tab immediately; protected t4 stays Warm.
        let aggressive =
            resolve_tab_lifecycle(&tabs, &order, Tier::Large, TabMemoryPolicy::Aggressive);
        assert_eq!(
            aggressive,
            vec![
                ("t1".into(), TabTemperature::Hot),
                ("t2".into(), TabTemperature::Cold),
                ("t3".into(), TabTemperature::Cold),
                ("t4".into(), TabTemperature::Warm),
            ]
        );

        // Constrained (<=2 GiB) keeps 0 warm tabs even under Conservative.
        let constrained = resolve_tab_lifecycle(
            &tabs,
            &order,
            Tier::Constrained,
            TabMemoryPolicy::Conservative,
        );
        assert_eq!(
            constrained,
            vec![
                ("t1".into(), TabTemperature::Hot),
                ("t2".into(), TabTemperature::Cold),
                ("t3".into(), TabTemperature::Cold),
                ("t4".into(), TabTemperature::Warm),
            ]
        );
    }

    #[gpui::test]
    fn a_file_replaced_while_its_tab_was_cold_opens_as_a_new_document(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = crate::store::testing::scratch("cold-replaced");
        let file = dir.join("report.pdf");
        fs::write(&file, b"%PDF-1.4\n%%EOF\n").unwrap();
        let options = test_options();
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::application::install_test_workspace(cx);
            session::install(
                None,
                None,
                Recent::load(None, false).unwrap(),
                options.clone(),
                (1000.0, 760.0),
                cx,
            );
        });
        let readers = cx.update(|cx| cx.global::<session::Session>().readers.clone());
        let opened = readers.inert_pdf_pages(file.clone(), vec![PAGE; 5]);
        let _old = opened.reader.clone();
        let (viewer, cx) = cx.add_window_view(|window, cx| {
            Viewer::tab(
                options,
                TabSeed {
                    tab_id: Some("replaced".into()),
                    initial: Some(Ok(opened)),
                    ..TabSeed::default()
                },
                window,
                cx,
            )
        });
        cx.run_until_parked();
        let box_on_page_5 = json!({
            "kind": "text-box", "identity": {"id": "last", "pdfRef": "15 0 R"}, "pageIndex": 4,
            "revision": 1, "persistedRevision": 1, "deleted": false,
            "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2},
            "text": "end", "color": "#ff0000", "fontSize": 12, "rotation": 0
        });
        // A visible cold tab wakes on its next draw, so the file changes in the same update.
        let (old_key, _new) = viewer.update(cx, |v, cx| {
            let shared = v.shared().unwrap().clone();
            shared.update(cx, |shared, cx| {
                shared.cancel_import(cx);
                let edits = shared.edits.as_mut().unwrap();
                edits
                    .import(vec![serde_json::from_value(box_on_page_5).unwrap()], "old")
                    .unwrap();
                cx.notify();
            });
            v.jump(5);
            v.editor.selected = vec!["last".into()];
            assert!(v.release_cold(cx));
            // Another program writes a shorter version in place.
            fs::write(&file, b"%PDF-1.4\n%shorter\n%%EOF\n").unwrap();
            let new = readers.inert_pdf_pages(file.clone(), vec![PAGE; 2]).reader;
            assert!(v.resume_if_cold(cx));
            (shared.read(cx).key, new)
        });
        cx.run_until_parked();

        cx.update(|window, cx| {
            viewer.update(cx, |v, cx| {
                assert_eq!(v.pages().len(), 2);
                v.annotation_key("right", false, window, cx);
                assert_eq!(v.page, 2);
                assert_ne!(v.shared().unwrap().read(cx).key, old_key);
                let edits = v.document.as_ref().unwrap().edits.as_ref().unwrap();
                assert!(edits.get("last").is_none());
                assert!(v.editor.selected.is_empty());
            });
        });
        let _ = fs::remove_dir_all(&dir);
    }

    /// Opening leaves the bookmarks out for speed; the import must still read them.
    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn an_opened_pdf_shows_its_bookmarks_before_any_edit(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = crate::store::testing::scratch("open-bookmarks");
        install(cx, Some(dir.clone()), None);
        let path = dir.join("outline.pdf");
        fs::copy("../tests/fixtures/release/packaged-core-smoke.pdf", &path).unwrap();
        let (view, cx) = cx.add_window_view(|window, cx| {
            Viewer::new(test_options(), "outline".into(), window, cx)
        });
        view.update(cx, |viewer, cx| {
            viewer.set_pane_visible(false);
            viewer.open_path(path, cx);
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let metadata = loop {
            cx.run_until_parked();
            let read = cx.read(|cx| {
                let document = view.read(cx).shared()?.read(cx);
                let edits = document.edits.as_ref().filter(|edits| edits.ready())?;
                Some(edits.metadata().clone())
            });
            if let Some(read) = read {
                break read;
            }
            assert!(std::time::Instant::now() < deadline, "the PDF was not read");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let bookmarks = metadata.bookmarks.expect("the bookmarks were not read");
        assert!(!bookmarks.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    async fn cold_tab_releases_session_and_resumes_at_page_and_zoom(cx: &mut gpui::TestAppContext) {
        let dir = crate::store::testing::scratch("cold-tab");
        let file = dir.join("cold-resume.pdf");
        fs::write(&file, b"%PDF-1.4\n%%EOF\n").unwrap();

        let options = test_options();
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::application::install_test_workspace(cx);
            session::install(
                None,
                None,
                Recent::load(None, false).unwrap(),
                options.clone(),
                (1000.0, 760.0),
                cx,
            );
        });

        let readers = cx.update(|cx| cx.global::<session::Session>().readers.clone());
        let pages = vec![
            PageBox {
                view_box: [0.0, 0.0, 600.0, 800.0],
                rotation: 0,
                user_unit: 1.0,
            };
            5
        ];
        // Hold `_keep` alive so the inert reader stays registered while the tab is cold.
        let _keep = readers.inert_pdf_pages(file.clone(), pages);
        let opened = Opened::open(file.clone(), None, readers.clone(), None).unwrap();

        let (viewer, cx) = cx.add_window_view(|window, cx| {
            Viewer::tab(
                options,
                TabSeed {
                    tab_id: Some("cold-1".into()),
                    initial: Some(Ok(opened)),
                    ..TabSeed::default()
                },
                window,
                cx,
            )
        });
        cx.run_until_parked();

        // Navigate to page 4, zoom 1.75x, rotate 90°, facing mode, then release cold
        // and immediately resume (simulating background release + re-activation).
        let resumed_page_and_zoom = viewer.update(cx, |v, cx| {
            v.viewport = (1000.0, 760.0);
            v.jump(4);
            v.zoom = Zoom::Manual(1.75);
            v.rotation = 90;
            v.view_mode = ViewMode::Facing;
            assert!(v.release_cold(cx));
            assert!(v.is_cold());
            assert!(v.document.is_none());
            assert_eq!(v.title(cx), "cold-resume.pdf");
            let cp = v.checkpoint_tab("cold-1", "pane-1", cx);
            assert_eq!(cp.current_page, Some(4));
            assert_eq!(cp.zoom, Some(1.75));
            assert_eq!(cp.view_mode.as_deref(), Some("facing"));
            assert_eq!(cp.view_rotation, Some(90));
            assert_eq!(ViewState::from_checkpoint(&cp).view_mode, ViewMode::Facing);
            assert!(v.resume_if_cold(cx));
            assert!(!v.is_cold());
            true
        });
        assert!(resumed_page_and_zoom);
        cx.run_until_parked();

        cx.update(|_, cx| {
            viewer.read_with(cx, |v, _| {
                assert!(v.document.is_some());
                assert_eq!(v.page, 4);
                assert_eq!(v.zoom, Zoom::Manual(1.75));
                assert_eq!(v.rotation, 90);
                assert_eq!(v.view_mode, ViewMode::Facing);
            });
        });

        // Verify that rendering a cold tab also auto-resumes it at its saved state.
        viewer.update(cx, |v, cx| {
            assert!(v.release_cold(cx));
            assert!(v.is_cold());
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            viewer.read_with(cx, |v, _| {
                assert!(!v.is_cold());
                assert!(v.document.is_some());
                assert_eq!(v.page, 4);
                assert_eq!(v.zoom, Zoom::Manual(1.75));
                assert_eq!(v.rotation, 90);
                assert_eq!(v.view_mode, ViewMode::Facing);
            });
        });

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sidebar_dock_threshold_matches_stable_548px() {
        assert!(sidebar_is_overlay(547.9, 1));
        assert!(!sidebar_is_overlay(548.0, 1));
        // Each more column of halves needs its own 320 px and a divider.
        assert!(sidebar_is_overlay(868.0, 2) && !sidebar_is_overlay(869.0, 2));
    }

    /// A drawn tab on a six-page file, in a session that remembers reading positions.
    fn open_remembering<'a>(
        name: &str,
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        PathBuf,
        PathBuf,
        Entity<Viewer>,
        &'a mut gpui::VisualTestContext,
    ) {
        open_with_catalog(name, None, cx)
    }

    fn open_with_catalog<'a>(
        name: &str,
        catalog: Option<crate::engine::PdfCatalog>,
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        PathBuf,
        PathBuf,
        Entity<Viewer>,
        &'a mut gpui::VisualTestContext,
    ) {
        let dir = crate::store::testing::scratch(name);
        let path = dir.join("book.pdf");
        let page = crate::layout::PageBox {
            view_box: [0.0, 0.0, 612.0, 792.0],
            rotation: 0,
            user_unit: 1.0,
        };
        fs::write(&path, b"%PDF-1.4\n%%EOF\n").unwrap();
        let options = test_options();
        cx.update(|cx| {
            let mut settings = Settings::load(None);
            settings.active.remember_view = true;
            cx.set_global(settings);
            crate::application::install_test_workspace(cx);
            let store = crate::store::Store::open(&dir.join("store")).unwrap();
            let recent = Recent::load(Some(&dir), false).unwrap();
            session::install(
                Some(dir.clone()),
                Some(store),
                recent,
                options.clone(),
                (1000.0, 760.0),
                cx,
            );
        });
        let readers = cx.update(|cx| cx.global::<session::Session>().readers.clone());
        let _keep = readers.inert(path.clone(), vec![page; 6], catalog, None);
        let opened = Opened::open(path.clone(), None, readers.clone(), None).unwrap();
        let (viewer, cx) = cx.add_window_view(|window, cx| {
            Viewer::tab(
                options.clone(),
                TabSeed {
                    tab_id: Some("vm-1".into()),
                    initial: Some(Ok(opened)),
                    ..TabSeed::default()
                },
                window,
                cx,
            )
        });
        cx.run_until_parked();
        cx.update(|_, cx| viewer.update(cx, |v, cx| v.commit_open_for_test(cx)));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|_, cx| viewer.update(cx, |v, _| v.viewport = (1000.0, 760.0)));
        (dir, path, viewer, cx)
    }

    #[gpui::test]
    fn bookmarks_and_assistant_follow_the_tab_on_restart_and_reopen(cx: &mut TestAppContext) {
        use crate::assistant::{panel, runtime};
        let (dir, _, viewer, cx) = open_remembering("tab-panels", cx);
        cx.update(|window, cx| {
            Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
            runtime::install_with(Some(dir.clone()), true, vec![], cx);
            viewer.update(cx, |v, cx| {
                v.toggle_sidebar(window, cx);
                v.show_sidebar_panel(Panel::Bookmarks, window, cx);
            });
            panel::toggle(Some("vm-1".into()), Some(viewer.clone()), window, cx);
            let v = viewer.read(cx);
            let saved = serde_json::to_vec(&v.checkpoint_tab("vm-1", "pane", cx)).unwrap();
            let restart = ViewState::from_checkpoint(&serde_json::from_slice(&saved).unwrap());
            let reopen = v.closed_tab_record(cx).unwrap().view;
            assert!(restart.panels.assistant_open() && reopen.panels.assistant_open());
            for (id, state) in [("restart", restart), ("reopen", reopen)] {
                let mut seed = viewer.read(cx).linked_seed(cx).unwrap();
                seed.tab_id = Some(id.into());
                seed.view = Some(state);
                let tab = cx.new(|cx| Viewer::tab(test_options(), seed, window, cx));
                let tab = tab.read(cx);
                assert!(tab.sidebar_panel() == Panel::Bookmarks, "{id}");
            }
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_scan_review_survives_reopening_the_closed_tab_but_not_a_new_open(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, path, viewer, cx) = open_remembering("scan-review", cx);
        let owner = cx.read(|cx| viewer.read(cx).shared().unwrap().clone());
        cx.update(|window, cx| viewer.update(cx, |v, cx| v.toggle_scan(window, cx)));
        cx.run_until_parked();
        let (checkpoint, linked) = cx.update(|window, cx| {
            owner.update(cx, |d, cx| {
                d.edit_scan(
                    6,
                    |o| {
                        o.edit_page(2, |p| {
                            p.excluded = true;
                            p.manual_split = Some(crate::scan::settings::Split {
                                x_normalized: 0.494,
                                rotation_degrees: 0,
                            });
                        })
                    },
                    cx,
                );
                d.flush_scan_preferences_sync(cx);
            });
            let seed = viewer.read(cx).linked_seed(cx).unwrap();
            let linked = cx.new(|cx| Viewer::tab(test_options(), seed, window, cx));
            let cp = viewer.read(cx).checkpoint_tab("review", "pane", cx);
            viewer.update(cx, |v, cx| v.detach(false, cx));
            (serde_json::to_vec(&cp).unwrap(), linked)
        });
        cx.run_until_parked();
        let (resume, upgraded, reopened) = cx.update(|window, cx| {
            let shared = linked.read(cx).shared().unwrap().read(cx);
            assert!(shared.scan.options.page(2).excluded);
            let mut legacy: serde_json::Value = serde_json::from_slice(&checkpoint).unwrap();
            assert!(legacy.get("surfaceMode").is_none());
            legacy["surfaceMode"] = json!("scan-cleanup");
            let resume =
                ViewState::from_checkpoint(&serde_json::from_value(legacy.clone()).unwrap());
            legacy.as_object_mut().unwrap().remove("scanReview");
            let upgraded = ViewState::from_checkpoint(&serde_json::from_value(legacy).unwrap());
            assert!(linked.read(cx).scan_open());
            linked.update(cx, |v, cx| v.toggle_scan(window, cx));
            let reopened = linked.read(cx).closed_tab_record(cx).unwrap().view;
            linked.update(cx, |v, cx| v.detach(false, cx));
            (resume, upgraded, reopened)
        });
        cx.run_until_parked();
        let hash = crate::preview_cache::hash_file(&path).unwrap();
        let settings = crate::scan::preferences::path(&dir);
        fs::write(&settings, json!({"schemaVersion":2,"settings":{},"documentOverrides":{
            hash: {"lastUsedAtMs":1, "overrides":{"2":{"rotationDegrees":0,"layoutOverride":"auto",
                "excluded":true, "manualSplit":{"xNormalized":0.494,"rotationDegrees":0}}}}
        }}).to_string()).unwrap();
        let readers = cx.read(|cx| cx.global::<session::Session>().readers.clone());
        for (view, expected) in [
            (Some(upgraded), false),
            (Some(resume), true),
            (Some(reopened), true),
            (None, false),
        ] {
            // A fresh reader opens its own file. A split-pane clone deliberately lacks that handle.
            let opened = Opened::open(path.clone(), None, readers.clone(), None).unwrap();
            let tab = cx.update(|window, cx| {
                let seed = TabSeed {
                    initial: Some(Ok(opened)),
                    path: Some(path.clone()),
                    view,
                    ..Default::default()
                };
                cx.new(|cx| Viewer::tab(test_options(), seed, window, cx))
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                let v = tab.read(cx);
                assert!(!v.scan_open());
                assert!(v.shared().unwrap().read(cx).scan.detecting.is_none());
                assert_eq!(
                    v.checkpoint_tab("review", "pane", cx).scan_review.is_some(),
                    expected
                );
                tab.update(cx, |v, cx| v.toggle_scan(window, cx));
            });
            cx.run_until_parked();
            cx.update(|_, cx| {
                let p = tab.read(cx).shared().unwrap().read(cx).scan.options.page(2);
                assert_eq!(p.excluded, expected);
                assert_eq!(
                    p.manual_split.map(|s| s.x_normalized),
                    expected.then_some(0.494)
                );
                tab.update(cx, |v, cx| v.detach(false, cx));
            });
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn checkpoint_keeps_spread_direction_including_explicit_left_to_right(cx: &mut TestAppContext) {
        for rtl in [true, false] {
            let catalog = serde_json::from_value(json!({"rightToLeft": rtl})).unwrap();
            let (dir, path, view, cx) = open_with_catalog("checkpoint-order", Some(catalog), cx);
            let states = view.update(cx, |v, cx| {
                v.set_view_mode(ViewMode::Facing);
                v.set_right_to_left(!rtl);
                let opening = opening_state(&path, None, Some(&v.capture_view()));
                let hot = v.checkpoint_tab("hot", "pane", cx);
                assert!(v.release_cold(cx));
                [hot, v.checkpoint_tab("cold", "pane", cx), opening]
            });
            let readers = cx.read(|cx| cx.global::<session::Session>().readers.clone());
            let _keep = readers.inert(
                path.clone(),
                vec![PAGE; 6],
                Some(serde_json::from_value(json!({"rightToLeft": rtl})).unwrap()),
                None,
            );
            let mut legacy = serde_json::to_value(&states[0]).unwrap();
            legacy.as_object_mut().unwrap().remove("rightToLeft");
            legacy.as_object_mut().unwrap().remove("panels");
            for (state, expected) in states
                .iter()
                .map(|s| (serde_json::to_value(s).unwrap(), !rtl))
                .chain([(legacy, rtl)])
            {
                let cp = serde_json::from_value(state).unwrap();
                let opened = Opened::open(path.clone(), None, readers.clone(), None).unwrap();
                let tab = cx.update(|window, cx| {
                    let seed = TabSeed {
                        initial: Some(Ok(opened)),
                        path: Some(path.clone()),
                        view: Some(ViewState::from_checkpoint(&cp)),
                        ..Default::default()
                    };
                    cx.new(|cx| Viewer::tab(test_options(), seed, window, cx))
                });
                cx.run_until_parked();
                tab.update(cx, |v, cx| {
                    v.commit_open_for_test(cx);
                    let g = v.layout((1400., 900.), 1.);
                    assert_eq!(g.page_rects[0].left > g.page_rects[1].left, expected);
                    v.detach(false, cx);
                });
            }
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[gpui::test]
    fn right_to_left_book_and_reader_choice(cx: &mut gpui::TestAppContext) {
        let catalog = serde_json::from_value(serde_json::json!({"rightToLeft": true})).unwrap();
        let (dir, path, viewer, cx) = open_with_catalog("page-order", Some(catalog), cx);
        cx.update(|window, cx| {
            viewer.update(cx, |v, cx| {
                v.set_view_mode(ViewMode::Facing);
                let order = |v: &mut Viewer, rtl| {
                    for continuous in [true, false] {
                        v.continuous = continuous;
                        let layout = v.layout(v.viewport, v.scale_factor);
                        let pages = &layout.page_rects;
                        assert_eq!(pages[0].left > pages[1].left, rtl);
                    }
                };
                order(v, true);
                let id = v.document.as_ref().map(|doc| doc.id);
                v.dispatch(Action::RightToLeftPages, Origin::Menu, id, window, cx);
                order(v, false);
                v.turn(true);
                assert_eq!(v.page, 3);
                v.remember(cx);
            })
        });
        cx.run_until_parked();
        let kept = cx.update(|_, cx| kept_view(&path, cx)).unwrap();
        let view = ViewState::from_reading(kept);
        assert_eq!(view.view_mode, ViewMode::Facing);
        assert_eq!(view.right_to_left, Some(false));
        let _ = fs::remove_dir_all(dir);
    }

    /// A01.03: another program put a different PDF at the path while the view still shows the old one.
    #[gpui::test]
    fn a_position_in_a_replaced_file_is_not_remembered_for_the_new_one(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, path, viewer, cx) = open_remembering("replaced-position", cx);
        let remember = |mode: ViewMode, cx: &mut gpui::VisualTestContext| {
            viewer.update(cx, |v, cx| {
                v.view_mode = mode;
                v.remember(cx);
            });
            cx.run_until_parked();
        };
        remember(ViewMode::FacingFirstSingle, cx);
        assert!(cx.update(|_, cx| kept_view(&path, cx)).is_some());
        let shown = fs::read(&path).unwrap();
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, b"%PDF-1.4\n% another document\n%%EOF\n").unwrap();
        remember(ViewMode::Single, cx);
        assert!(cx.update(|_, cx| kept_view(&path, cx)).is_none());
        // Nor did it displace the position in the file the reader did read.
        fs::write(&path, shown).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(time).unwrap();
        drop(file);
        let kept = cx.update(|_, cx| kept_view(&path, cx)).unwrap();
        assert_eq!(kept.view_mode.name, "facing-first-single");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The document's pages moved and this view has not read them again: its page number is not theirs.
    #[gpui::test]
    fn a_position_among_the_old_pages_is_not_remembered_for_the_new_ones(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, path, viewer, cx) = open_remembering("moved-position", cx);
        let remember = |mode: ViewMode, cx: &mut gpui::VisualTestContext| {
            viewer.update(cx, |v, cx| {
                v.view_mode = mode;
                v.remember(cx);
            });
            cx.run_until_parked();
            cx.update(|_, cx| kept_view(&path, cx))
                .unwrap()
                .view_mode
                .name
        };
        assert_eq!(
            remember(ViewMode::FacingFirstSingle, cx),
            "facing-first-single"
        );
        let shared = cx.update(|_, cx| viewer.read(cx).shared().cloned().unwrap());
        cx.update(|_, cx| {
            viewer.update(cx, |v, _| v.begin_reopen_for_test());
            let moved = crate::history::pages::PageMap::move_pages(6, &[0], 6).unwrap();
            shared.update(cx, |shared, cx| shared.commit_moved(moved, cx));
        });
        assert_eq!(remember(ViewMode::Single, cx), "facing-first-single");
        // Once it shows them, it is remembered again.
        cx.update(|_, cx| {
            let generation = shared.read(cx).generation;
            viewer.update(cx, |v, _| v.finish_reopen_for_test(generation));
        });
        assert_eq!(remember(ViewMode::Single, cx), "single");
        let _ = fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    async fn view_mode_persists_through_recent_reading_view_and_hot_cold_checkpoints(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, path, viewer, cx) = open_remembering("view-mode-persist", cx);
        let (hot_cp, cold_cp) = viewer.update(cx, |v, cx| {
            v.viewport = (1000.0, 760.0);
            v.view_mode = ViewMode::FacingFirstSingle;
            let hot = v.checkpoint_tab("vm-1", "pane-1", cx);
            v.remember(cx);
            assert!(v.release_cold(cx));
            let cold = v.checkpoint_tab("vm-1", "pane-1", cx);
            (hot, cold)
        });
        cx.run_until_parked();

        assert_eq!(hot_cp.view_mode.as_deref(), Some("facing-first-single"));
        assert_eq!(cold_cp.view_mode.as_deref(), Some("facing-first-single"));
        assert_eq!(
            ViewState::from_checkpoint(&hot_cp).view_mode,
            ViewMode::FacingFirstSingle
        );
        assert_eq!(
            ViewState::from_checkpoint(&cold_cp).view_mode,
            ViewMode::FacingFirstSingle
        );

        let remembered = cx.update(|_, cx| kept_view(&path, cx));
        let remembered = remembered.expect("recent reading view persisted");
        assert_eq!(remembered.view_mode.name, "facing-first-single");
        assert_eq!(
            ViewState::from_reading(remembered).view_mode,
            ViewMode::FacingFirstSingle
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn pending_view_survives_close_checkpoint_transfer_and_reopen(cx: &mut gpui::TestAppContext) {
        use crate::viewport::{HoldKind, tests::deliver_tiles};
        let (dir, path, viewer, cx) = open_remembering("held-view-persistence", cx);
        let page = crate::layout::PageBox {
            view_box: [0.0, 0.0, 612.0, 792.0],
            rotation: 0,
            user_unit: 1.0,
        };
        let readers = cx.update(|_, cx| cx.global::<session::Session>().readers.clone());
        // Keep the inert reader alive across close/reopen without launching the real engine.
        let _keep = readers.inert_pdf_pages(path.clone(), vec![page; 6]);
        let mut generation = 1000;
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        let settle = |cx: &mut gpui::VisualTestContext, generation: &mut u64| {
            draw(cx);
            cx.update(|_, cx| viewer.update(cx, |v, _| deliver_tiles(v, generation)));
            draw(cx);
        };

        // 1. Interactive zoom hold (FitWidth -> Manual(3.0) on page 2, heavy page tiles pending).
        viewer.update(cx, |v, cx| {
            v.continuous = true;
            v.view_mode = ViewMode::Single;
            v.rotation = 0;
            v.zoom = Zoom::FitWidth;
            v.jump(2);
            let rect = v.geometry.as_ref().unwrap().page_rects[1];
            v.scroll.top = rect.top + rect.height * 0.30;
            cx.notify();
        });
        settle(cx, &mut generation);
        // Request a heavy zoom; do not deliver its tiles.
        viewer.update(cx, |v, cx| {
            v.zoom_to(Zoom::Manual(3.0), (420.0, 260.0));
            cx.notify();
        });
        draw(cx);
        let (closed, cp, seed) = viewer.update(cx, |v, cx| {
            assert!(v.zoom_hold_before().is_some());
            assert_eq!(v.zoom, Zoom::Manual(3.0));
            let closed = v.closed_tab_record(cx).expect("closed tab record");
            let cp = v.checkpoint_tab("vm-1", "pane-1", cx);
            let seed = v.snapshot(cx).expect("tab transfer seed");
            v.remember(cx);
            (closed, cp, seed)
        });
        cx.run_until_parked();
        let kept = cx
            .update(|_, cx| kept_view(&path, cx))
            .expect("remembered view");

        let wanted = cx.read(|cx| viewer.read(cx).live_anchor());
        let transferred = seed.view.unwrap();
        assert_eq!(cp.zoom_mode.as_deref(), Some("custom"));
        assert_eq!(kept.zoom_mode, "custom");
        for view in [
            &closed.view,
            &transferred,
            &ViewState::from_checkpoint(&cp),
            &ViewState::from_reading(kept),
        ] {
            assert_eq!(view.page, 2);
            assert_eq!(view.zoom, Zoom::Manual(3.));
            assert!((view.anchor.unwrap().page_y_fraction - wanted.page_y_fraction).abs() < 1e-2);
        }
        let bounds =
            gpui::Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(1000.), px(760.)));
        for recent in [false, true] {
            let reopened = cx.update(|window, cx| {
                cx.new(|cx| {
                    let mut v =
                        Viewer::new(test_options(), format!("reopened-{recent}"), window, cx);
                    v.viewport = (1000.0, 760.0);
                    if recent {
                        v.open_path(path.clone(), cx);
                    } else {
                        v.open_path_with_view(closed.path.clone(), closed.view.clone(), cx);
                    }
                    v
                })
            });
            cx.run_until_parked();
            reopened.update(cx, |v, cx| {
                v.commit_open_for_test(cx);
                let _ = v.prepare(bounds, 2.0, false, cx);
            });
            cx.run_until_parked();
            cx.read(|cx| {
                let v = reopened.read(cx);
                assert_eq!((v.page, v.zoom), (2, Zoom::Manual(3.)));
                assert!((v.live_anchor().page_y_fraction - wanted.page_y_fraction).abs() < 0.05);
            });
        }

        // 2. Interactive same-page jump hold (HoldKind::Turn(true) at high zoom).
        settle(cx, &mut generation);
        viewer.update(cx, |v, cx| {
            v.zoom = Zoom::Manual(3.0);
            v.jump(2);
            let rect = v.geometry.as_ref().unwrap().page_rects[1];
            v.scroll.top = rect.top + rect.height * 0.10;
            cx.notify();
        });
        settle(cx, &mut generation);
        let jump_displayed = cx.read(|cx| viewer.read(cx).live_anchor());
        assert!(jump_displayed.page_y_fraction < 0.25);

        viewer.update(cx, |v, cx| {
            let target = v.destination_anchor(2, 0.2, 0.85);
            v.explicit_anchor(target, None, cx);
            cx.notify();
        });
        draw(cx);
        // Page 2 is selected, but placing its 20% mark 85% down the window
        // leaves the top edge on the preceding sheet.
        let wanted = cx.read(|cx| viewer.read(cx).live_anchor());
        assert_eq!(wanted.page, 1);
        assert!(wanted.page_y_fraction > 0.65);
        let (jump_closed, jump_cp, jump_seed) = viewer.update(cx, |v, cx| {
            assert!(matches!(
                v.page_turn_hold.as_ref().map(|h| &h.kind),
                Some(HoldKind::Turn(true))
            ));
            let closed = v.closed_tab_record(cx).expect("closed tab record");
            let cp = v.checkpoint_tab("vm-1", "pane-1", cx);
            let seed = v.snapshot(cx).expect("tab transfer seed");
            v.remember(cx);
            (closed, cp, seed)
        });
        cx.run_until_parked();
        let jump_kept = cx
            .update(|_, cx| kept_view(&path, cx))
            .expect("remembered view");
        for view in [
            jump_closed.view,
            ViewState::from_checkpoint(&jump_cp),
            ViewState::from_reading(jump_kept),
            jump_seed.view.unwrap(),
        ] {
            assert_eq!(view.page, 2);
            assert_eq!(view.anchor, Some(wanted));
        }

        // 3. Non-interactive holds (page turn, rotation, layout switch) must store the accepted target.
        settle(cx, &mut generation);
        viewer.update(cx, |v, cx| {
            v.jump(5);
            cx.notify();
        });
        draw(cx);
        let (turn_closed, turn_cp, turn_seed) = viewer.update(cx, |v, cx| {
            assert!(matches!(
                v.page_turn_hold.as_ref().map(|h| &h.kind),
                Some(HoldKind::Turn(false))
            ));
            let closed = v.closed_tab_record(cx).unwrap();
            let cp = v.checkpoint_tab("vm-1", "pane-1", cx);
            let seed = v.snapshot(cx).unwrap();
            v.remember(cx);
            (closed, cp, seed)
        });
        cx.run_until_parked();
        let turn_kept = cx.update(|_, cx| kept_view(&path, cx)).unwrap();
        assert_eq!(turn_closed.view.page, 5);
        assert_eq!(turn_cp.current_page, Some(5));
        assert_eq!(turn_kept.current_page, 5);
        assert_eq!(turn_seed.view.unwrap().page, 5);

        settle(cx, &mut generation);
        viewer.update(cx, |v, cx| {
            v.rotate(1);
            cx.notify();
        });
        draw(cx);
        let (rot_closed, rot_cp, rot_seed) = viewer.update(cx, |v, cx| {
            assert!(matches!(
                v.page_turn_hold.as_ref().map(|h| &h.kind),
                Some(HoldKind::Turn(false))
            ));
            let closed = v.closed_tab_record(cx).unwrap();
            let cp = v.checkpoint_tab("vm-1", "pane-1", cx);
            let seed = v.snapshot(cx).unwrap();
            v.remember(cx);
            (closed, cp, seed)
        });
        cx.run_until_parked();
        let rot_kept = cx.update(|_, cx| kept_view(&path, cx)).unwrap();
        assert_eq!(rot_closed.view.rotation, 90);
        assert_eq!(rot_cp.view_rotation, Some(90));
        assert_eq!(rot_kept.view_rotation, 90);
        assert_eq!(rot_seed.view.unwrap().rotation, 90);

        viewer.update(cx, |v, cx| {
            v.zoom = Zoom::FitWidth;
            cx.notify();
        });
        settle(cx, &mut generation);
        viewer.update(cx, |v, cx| {
            v.set_view_mode(ViewMode::Facing);
            cx.notify();
        });
        draw(cx);
        let (layout_closed, layout_cp, layout_seed) = viewer.update(cx, |v, cx| {
            assert!(matches!(
                v.page_turn_hold.as_ref().map(|h| &h.kind),
                Some(HoldKind::Turn(false))
            ));
            let closed = v.closed_tab_record(cx).unwrap();
            let cp = v.checkpoint_tab("vm-1", "pane-1", cx);
            let seed = v.snapshot(cx).unwrap();
            v.remember(cx);
            (closed, cp, seed)
        });
        cx.run_until_parked();
        let layout_kept = cx.update(|_, cx| kept_view(&path, cx)).unwrap();
        assert_eq!(layout_closed.view.view_mode, ViewMode::Facing);
        assert_eq!(layout_cp.view_mode.as_deref(), Some("facing"));
        assert_eq!(layout_kept.view_mode.name, "facing");
        assert_eq!(layout_seed.view.unwrap().view_mode, ViewMode::Facing);

        let _ = fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn reopen_during_interactive_zoom_or_jump_hold_keeps_wanted_view(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::{HoldKind, tests::deliver_tiles};
        let (dir, path, viewer, cx) = open_remembering("reopen-during-hold", cx);
        let page = crate::layout::PageBox {
            view_box: [0.0, 0.0, 612.0, 792.0],
            rotation: 0,
            user_unit: 1.0,
        };
        let readers = cx.update(|_, cx| cx.global::<session::Session>().readers.clone());
        let _keep = readers.inert_pdf_pages(path.clone(), vec![page; 6]);
        let shared = cx.read(|cx| viewer.read(cx).shared().cloned().unwrap());
        let mut generation = 2000;
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        let settle = |cx: &mut gpui::VisualTestContext, generation: &mut u64| {
            draw(cx);
            cx.update(|_, cx| viewer.update(cx, |v, _| deliver_tiles(v, generation)));
            draw(cx);
        };

        // 1. Pending zoom (FitWidth -> Manual(3.0)) followed by a Save reopen (Ok(None)):
        //    both the reopened document and a split keep the requested place.
        viewer.update(cx, |v, cx| {
            v.continuous = true;
            v.view_mode = ViewMode::Single;
            v.rotation = 0;
            v.zoom = Zoom::FitWidth;
            v.jump(2);
            let rect = v.geometry.as_ref().unwrap().page_rects[1];
            v.scroll.top = rect.top + rect.height * 0.25;
            cx.notify();
        });
        settle(cx, &mut generation);

        viewer.update(cx, |v, cx| {
            v.zoom_to(Zoom::Manual(3.0), (420.0, 260.0));
            cx.notify();
        });
        draw(cx);
        let (wanted_zoom_scroll, wanted_zoom_anchor, split_during_zoom) = cx.read(|cx| {
            let v = viewer.read(cx);
            assert!(v.zoom_hold_before().is_some());
            assert_eq!(v.zoom, Zoom::Manual(3.0));
            (
                v.scroll,
                v.live_anchor(),
                v.linked_seed(cx).expect("split seed"),
            )
        });
        assert_eq!(split_during_zoom.view.as_ref().unwrap().page, 2);
        assert_eq!(
            split_during_zoom.view.unwrap().anchor,
            Some(wanted_zoom_anchor)
        );

        let cur_gen = cx.read(|cx| viewer.read(cx).shown_generation());
        viewer.update(cx, |v, cx| {
            v.reopen(path.clone(), None, cur_gen, Ok(None), cx);
        });
        cx.run_until_parked();
        draw(cx);
        cx.read(|cx| {
            let v = viewer.read(cx);
            assert!(!v.reopening());
            assert_eq!(v.page, 2);
            assert_eq!(
                v.zoom,
                Zoom::Manual(3.0),
                "reopen after Save must preserve the wanted 3.0x zoom"
            );
            assert!(
                (v.scroll.top - wanted_zoom_scroll.top).abs() < 2.0
                    && (v.scroll.left - wanted_zoom_scroll.left).abs() < 2.0,
                "reopen scroll {:?} must match wanted {:?}",
                v.scroll,
                wanted_zoom_scroll
            );
            assert!(
                (v.live_anchor().page_y_fraction - wanted_zoom_anchor.page_y_fraction).abs() < 0.02,
                "reopen anchor {:?} must match wanted {:?}",
                v.live_anchor(),
                wanted_zoom_anchor
            );
        });

        // 2. Pending same-page jump (HoldKind::Turn(true)) followed by a Save reopen and then
        //    a page-move reopen through SharedDocument::commit_moved -> shared_changed -> reopen.
        settle(cx, &mut generation);
        viewer.update(cx, |v, cx| {
            v.zoom = Zoom::Manual(3.0);
            v.jump(2);
            let rect = v.geometry.as_ref().unwrap().page_rects[1];
            v.scroll.top = rect.top + rect.height * 0.10;
            cx.notify();
        });
        settle(cx, &mut generation);
        let jump_displayed = cx.read(|cx| viewer.read(cx).live_anchor());
        assert!(jump_displayed.page_y_fraction < 0.25);

        viewer.update(cx, |v, cx| {
            let target = v.destination_anchor(2, 0.2, 0.85);
            v.explicit_anchor(target, None, cx);
            cx.notify();
        });
        draw(cx);
        let (wanted_jump_scroll, wanted_jump_anchor, split_during_jump) = cx.read(|cx| {
            let v = viewer.read(cx);
            assert!(matches!(
                v.page_turn_hold.as_ref().map(|h| &h.kind),
                Some(HoldKind::Turn(true))
            ));
            assert!(v.live_anchor().page_y_fraction > 0.65);
            (
                v.scroll,
                v.live_anchor(),
                v.linked_seed(cx).expect("split seed"),
            )
        });
        assert_eq!(
            split_during_jump.view.unwrap().anchor,
            Some(wanted_jump_anchor)
        );

        let cur_gen = cx.read(|cx| viewer.read(cx).shown_generation());
        viewer.update(cx, |v, cx| {
            v.reopen(path.clone(), None, cur_gen, Ok(None), cx);
        });
        cx.run_until_parked();
        draw(cx);
        cx.read(|cx| {
            let v = viewer.read(cx);
            assert!(!v.reopening());
            assert_eq!(v.page, 2);
            assert_eq!(v.zoom, Zoom::Manual(3.0));
            assert!(
                (v.scroll.top - wanted_jump_scroll.top).abs() < 2.0
                    && (v.scroll.left - wanted_jump_scroll.left).abs() < 2.0,
                "save reopen during same-page jump must keep wanted scroll {:?}, got {:?}",
                wanted_jump_scroll,
                v.scroll
            );
            assert!(
                (v.live_anchor().page_y_fraction - wanted_jump_anchor.page_y_fraction).abs() < 0.02,
                "save reopen during same-page jump must keep wanted anchor {:?}, got {:?}",
                wanted_jump_anchor,
                v.live_anchor()
            );
        });

        // Also test a real SharedDocument page-op reopen while a same-page jump hold is active:
        // move page 1 to the end so old page 3 becomes page 2, keeping the wanted y~0.85 jump target.
        settle(cx, &mut generation);
        viewer.update(cx, |v, cx| {
            v.jump(3);
            let rect = v.geometry.as_ref().unwrap().page_rects[2];
            v.scroll.top = rect.top + rect.height * 0.10;
            cx.notify();
        });
        settle(cx, &mut generation);
        viewer.update(cx, |v, cx| {
            let target = v.destination_anchor(3, 0.2, 0.85);
            v.explicit_anchor(target, None, cx);
            cx.notify();
        });
        draw(cx);
        let wanted_moved_anchor = cx.read(|cx| {
            let v = viewer.read(cx);
            assert!(matches!(
                v.page_turn_hold.as_ref().map(|h| &h.kind),
                Some(HoldKind::Turn(true))
            ));
            v.live_anchor()
        });
        cx.update(|_, cx| {
            let moved = crate::history::pages::PageMap::move_pages(6, &[0], 6).unwrap();
            shared.update(cx, |s, cx| s.commit_moved(moved, cx));
        });
        cx.run_until_parked();
        draw(cx);
        cx.read(|cx| {
            let v = viewer.read(cx);
            assert!(!v.reopening());
            assert_eq!(v.shown_generation(), shared.read(cx).generation);
            assert_eq!(v.page, 2, "old page 3 must follow the move to page 2");
            assert_eq!(v.zoom, Zoom::Manual(3.0));
            assert!(
                (v.live_anchor().page_y_fraction - wanted_moved_anchor.page_y_fraction).abs()
                    < 0.05,
                "page-op reopen during same-page jump must land at wanted anchor {:?}, got {:?}",
                wanted_moved_anchor,
                v.live_anchor()
            );
        });

        let _ = fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn sidebar_resize_drag_persists_only_on_release_and_clamps_w34_bounds(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("sidebar-resize", cx);
        cx.simulate_resize(gpui::size(px(1600.0), px(700.0)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                assert_eq!(
                    cx.global::<Settings>().active.sidebar_width,
                    crate::shell::settings::SIDEBAR_WIDTH_DEFAULT
                );
            });
            window.draw(cx).clear(cx);
        });
        let sash_id = cx.read(|cx| view.read(cx).sidebar_sash_id());
        let center = cx
            .read(|cx| crate::ui::sash::painted_sash(sash_id.clone(), cx).unwrap())
            .line
            .center();
        let none = gpui::Modifiers::none();

        // Dragging updates live size without writing settings on every frame.
        cx.simulate_mouse_down(center, gpui::MouseButton::Left, none);
        let target = gpui::point(center.x + px(88.0), center.y);
        cx.simulate_mouse_move(target, Some(gpui::MouseButton::Left), none);
        cx.read(|cx| {
            assert_eq!(ui::Sash::live_size(sash_id.clone(), cx), Some(360.0));
            assert_eq!(
                cx.global::<Settings>().active.sidebar_width,
                crate::shell::settings::SIDEBAR_WIDTH_DEFAULT,
                "drag motion must not persist per frame"
            );
        });
        // Releasing persists the final clamped width.
        cx.simulate_mouse_up(target, gpui::MouseButton::Left, none);
        cx.read(|cx| {
            assert_eq!(cx.global::<Settings>().active.sidebar_width, 360.0);
            assert!(ui::Sash::live_size(sash_id.clone(), cx).is_none());
        });

        // Oversized drag clamps to SIDEBAR_WIDTH_MAX.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let center = cx
            .read(|cx| crate::ui::sash::painted_sash(sash_id, cx).unwrap())
            .line
            .center();
        cx.simulate_mouse_down(center, gpui::MouseButton::Left, none);
        cx.simulate_mouse_move(
            gpui::point(px(1500.0), center.y),
            Some(gpui::MouseButton::Left),
            none,
        );
        cx.simulate_mouse_up(
            gpui::point(px(1500.0), center.y),
            gpui::MouseButton::Left,
            none,
        );
        cx.read(|cx| {
            assert_eq!(
                cx.global::<Settings>().active.sidebar_width,
                SIDEBAR_WIDTH_MAX
            );
        });

        let _ = fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn docked_sidebar_leaves_at_least_320px_for_page_without_rewriting_saved_width(
        cx: &mut TestAppContext,
    ) {
        use gpui::size;

        let (dir, view, cx) = editable_tab("docked-sidebar-min-page", cx);
        let saved_wide = 520.0;
        cx.update(|window, cx| {
            Settings::set_preference(PreferenceEdit::SidebarWidth(saved_wide), cx);
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
            });
        });

        // Wide docked window: 900 px pane uses the saved 520 px sidebar width.
        cx.simulate_resize(size(px(900.0), px(700.0)));
        cx.run_until_parked();
        cx.read(|cx| {
            let page_w = view.read(cx).viewport.0;
            assert!(
                page_w >= 320.0
                    && (page_w - (900.0 - 520.0 - f64::from(ui::Sash::GAP))).abs() <= 2.0,
                "wide docked pane should keep full 520 px sidebar width, got page width {page_w}"
            );
            assert_eq!(cx.global::<Settings>().active.sidebar_width, saved_wide);
        });

        // Narrower docked windows (600 px and 548 px threshold) clamp the rendered
        // sidebar so the document area keeps at least 320 px, while preserving the
        // saved 520 px preference.
        for pane_w in [600.0_f32, SIDEBAR_DOCK_THRESHOLD] {
            cx.simulate_resize(size(px(pane_w), px(700.0)));
            cx.run_until_parked();
            cx.read(|cx| {
                let page_w = view.read(cx).viewport.0;
                assert!(
                    page_w >= 320.0,
                    "docked sidebar at {pane_w} px must leave at least 320 px for the page, got {page_w}"
                );
                assert_eq!(
                    cx.global::<Settings>().active.sidebar_width,
                    saved_wide,
                    "narrowing the window must not rewrite the saved sidebar width"
                );
            });
        }

        // Widening back to 900 px restores the full saved 520 px sidebar width.
        cx.simulate_resize(size(px(900.0), px(700.0)));
        cx.run_until_parked();
        cx.read(|cx| {
            let page_w = view.read(cx).viewport.0;
            assert!(
                (page_w - (900.0 - 520.0 - f64::from(ui::Sash::GAP))).abs() <= 2.0,
                "widening back to 900 px should restore saved 520 px sidebar, got page width {page_w}"
            );
            assert_eq!(cx.global::<Settings>().active.sidebar_width, saved_wide);
        });

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn whiteboard_initial_zoom_matches_stable_whole_page_fit() {
        // Desktop landscape viewports (1440x900, 1024x700) open a portrait A4
        // whiteboard at FitHeight (whole page visible), never zoomed-in 307% FitWidth.
        assert_eq!(
            whiteboard_initial_zoom(Zoom::FitWidth, (1440.0, 900.0)),
            Zoom::FitHeight
        );
        assert_eq!(
            whiteboard_initial_zoom(Zoom::FitWidth, (1024.0, 700.0)),
            Zoom::FitHeight
        );
        // Unmeasured viewport defaults to FitHeight ("An unknown opening fits the height").
        assert_eq!(
            whiteboard_initial_zoom(Zoom::FitWidth, (0.0, 0.0)),
            Zoom::FitHeight
        );
        // Tall portrait pane narrower than A4 aspect ratio (595/842 ≈ 0.707) uses FitWidth.
        assert_eq!(
            whiteboard_initial_zoom(Zoom::FitHeight, (400.0, 900.0)),
            Zoom::FitWidth
        );
        // Explicit user percentage defaults stay unchanged.
        assert_eq!(
            whiteboard_initial_zoom(Zoom::Manual(1.25), (1440.0, 900.0)),
            Zoom::Manual(1.25)
        );
    }
    #[derive(Clone, Copy)]
    enum RecoveredLabelEdit {
        Text,
        UndoDelete,
        Move,
        Style,
        RedoDelete,
    }

    fn recovery_label_blank_pdf() -> Vec<u8> {
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>",
        ]
        .iter()
        .enumerate()
        {
            offsets.push(pdf.len());
            pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
        }
        let xref = pdf.len();
        pdf.extend(b"xref\n0 4\n0000000000 65535 f \n");
        for offset in offsets {
            pdf.extend(format!("{offset:010} 00000 n \n").bytes());
        }
        pdf.extend(
            format!("trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").bytes(),
        );
        pdf
    }

    fn recovered_saved_label_repaints_and_saves(
        mode: RecoveredLabelEdit,
        linked: bool,
        cx: &mut TestAppContext,
    ) {
        use crate::{
            engine,
            store::{Store, directory::DocumentDirectory},
        };
        use base64::Engine as _;
        cx.executor().allow_parking();
        let dir = crate::store::testing::scratch("recovered-freetext-repaint");
        let path = dir.join("sample.pdf");
        let blank = dir.join("blank.pdf");
        fs::write(&path, recovery_label_blank_pdf()).unwrap();
        fs::write(&blank, recovery_label_blank_pdf()).unwrap();
        let store = Store::open(&dir.join("store")).unwrap();
        let old_rev = engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
        edits.import(vec![], &old_rev).unwrap();
        edits
            .free_text(0, PAGE, [40., 550., 300., 610.], 14.123456, "OLD")
            .unwrap();
        edits.save(None, &old_rev, &[PAGE]).unwrap();
        let revision = engine::file_revision(&path).unwrap();
        let parsed = PilotEdit::read_annotations(&path).unwrap();
        assert_ne!(
            parsed[0].fields["fontSize"].as_f64(),
            Some(14.123456),
            "PDF rounds the authored font"
        );
        let label = edits.live().next().unwrap().clone();
        let id = label.identity.id.clone();
        assert!(label.identity.pdf_ref.is_some());
        assert_eq!(label.fields["fontSize"].as_f64(), Some(14.123456));
        let original_rect = label.fields["rect"].clone();
        match mode {
            RecoveredLabelEdit::Text
            | RecoveredLabelEdit::UndoDelete
            | RecoveredLabelEdit::RedoDelete => {
                let mut note = NoteDraft::editing(&label).unwrap();
                note.text = "NEW".into();
                edits
                    .accept_note(edits.prepare_note(note, PAGE)().unwrap())
                    .unwrap();
                if !matches!(mode, RecoveredLabelEdit::Text) {
                    edits.remove(&id).unwrap();
                    assert!(edits.undo());
                    assert!(edits.redo());
                    if matches!(mode, RecoveredLabelEdit::UndoDelete) {
                        assert!(edits.undo());
                    }
                }
            }
            RecoveredLabelEdit::Move => {
                assert!(edits.move_by(&id, 0.05, 0.03).unwrap());
                assert!(edits.undo());
                assert!(edits.redo());
            }
            RecoveredLabelEdit::Style => {
                assert!(edits.recolor(&id, "#dc2626").unwrap());
                assert!(edits.undo());
                assert!(edits.redo());
            }
        }
        let deleted = matches!(mode, RecoveredLabelEdit::RedoDelete);
        let expected_text = if matches!(mode, RecoveredLabelEdit::Move | RecoveredLabelEdit::Style)
        {
            "OLD"
        } else {
            "NEW"
        };
        let expected_rect = edits.get(&id).map(|entity| entity.fields["rect"].clone());
        if matches!(mode, RecoveredLabelEdit::Move) {
            assert_ne!(expected_rect.as_ref(), Some(&original_rect));
        }
        if !deleted {
            assert_eq!(edits.get(&id).unwrap().fields["text"], expected_text);
        }
        let permit = Arc::new(());
        edits
            .clone()
            .store_drafts(&revision, &Default::default(), &Arc::downgrade(&permit))
            .unwrap();
        let key = edits.directory_id().unwrap();
        drop(edits);
        let directory = DocumentDirectory::open(&store, &key).unwrap();
        let (mut recovered, notes) =
            PilotEdit::recover(path.clone(), &store, directory, "left", |_| Some(PAGE)).unwrap();
        assert!(notes.is_empty());
        // This is the same initial shaping step as the production crash claim.
        recovered.regenerate_previews(|_| Some(PAGE));
        let grant = Grant::acquire(path.clone()).unwrap();
        install(cx, None, None);
        cx.update(crate::field::install);
        let shared = cx.update(|cx| {
            cx.new(|cx| SharedDocument::new(path.clone(), revision.clone(), Some(recovered), cx))
        });
        let (left, cx) =
            cx.add_window_view(|window, cx| test_tab("left", shared.clone(), &grant, window, cx));
        let right = linked.then(|| {
            cx.update(|window, cx| {
                cx.new(|cx| test_tab("right", shared.clone(), &grant, window, cx))
            })
        });
        shared.update(cx, |doc, cx| {
            doc.set_pages(Arc::from([PAGE]));
            doc.import(cx);
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline
            && !cx.read(|cx| {
                let doc = shared.read(cx);
                !doc.importing_annotations()
                    && doc
                        .edits
                        .as_ref()
                        .is_some_and(|e| e.ready() && (deleted || !e.appearances().is_empty()))
            })
        {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(2));
        }
        cx.run_until_parked();
        let mut saved = cx.read(|cx| {
            let edits = shared.read(cx).edits.as_ref().unwrap();
            assert!(edits.ready());
            if deleted {
                assert!(edits.get(&id).is_none());
                assert!(edits.appearances().is_empty());
            } else {
                assert_eq!(edits.get(&id).unwrap().fields["text"], expected_text);
                assert_eq!(
                    edits.appearances().len(),
                    1,
                    "pending committed label must have a post-import preview"
                );
                assert!(!edits.stale_previews());
                if matches!(mode, RecoveredLabelEdit::Move) {
                    assert_ne!(edits.get(&id).unwrap().fields["rect"], original_rect);
                }
                if matches!(mode, RecoveredLabelEdit::Style) {
                    assert_eq!(edits.get(&id).unwrap().fields["color"], "#dc2626");
                }
            }
            for view in std::iter::once(&left).chain(right.iter()) {
                let doc = view.read(cx).document.as_ref().unwrap();
                assert_eq!(doc.previews.len(), if deleted { 0 } else { 1 });
                assert_eq!(
                    doc.changed_pages[&1].0["edits"]["entries"][0]["action"],
                    if deleted { "delete" } else { "replace" }
                );
            }
            edits.clone()
        });
        let render = |p: &std::path::Path| {
            let r = std::process::Command::new("pdftoppm")
                .args(["-r", "72", "-f", "1", "-singlefile"])
                .arg(p)
                .output()
                .unwrap();
            assert!(r.status.success() && r.stdout.starts_with(b"P6"));
            r.stdout
        };
        let preview_path = dir.join("preview.pdf");
        let expected = if deleted {
            render(&blank)
        } else {
            fs::write(
                &preview_path,
                base64::engine::general_purpose::STANDARD
                    .decode(&saved.appearances()[0].document)
                    .unwrap(),
            )
            .unwrap();
            let pixels = render(&preview_path);
            assert_ne!(pixels, render(&blank), "preview must actually draw text");
            pixels
        };
        assert_ne!(render(&path), expected);
        saved.save(None, &revision, &[PAGE]).unwrap();
        let on_disk = PilotEdit::read_annotations(&path).unwrap();
        if deleted {
            assert!(on_disk.iter().all(|entity| entity.identity.id != id));
        } else {
            assert_eq!(
                on_disk.iter().find(|e| e.identity.id == id).unwrap().fields["text"],
                expected_text
            );
        }
        assert_eq!(
            render(&path),
            expected,
            "saved native appearance must equal the recovered preview"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    #[ignore = "requires the matching evb-engine beside the test executable and pdftoppm"]
    fn recovered_edited_saved_label_repaints_one_view_and_saves(cx: &mut TestAppContext) {
        recovered_saved_label_repaints_and_saves(RecoveredLabelEdit::Text, false, cx);
    }

    #[gpui::test]
    #[ignore = "requires the matching evb-engine beside the test executable and pdftoppm"]
    fn recovered_undone_saved_label_deletion_repaints_both_links_and_saves(
        cx: &mut TestAppContext,
    ) {
        recovered_saved_label_repaints_and_saves(RecoveredLabelEdit::UndoDelete, true, cx);
    }

    #[gpui::test]
    #[ignore = "requires the matching evb-engine beside the test executable and pdftoppm"]
    fn recovered_moved_saved_label_repaints_one_view_and_saves(cx: &mut TestAppContext) {
        recovered_saved_label_repaints_and_saves(RecoveredLabelEdit::Move, false, cx);
    }

    #[gpui::test]
    #[ignore = "requires the matching evb-engine beside the test executable and pdftoppm"]
    fn recovered_restyled_saved_label_repaints_both_links_and_saves(cx: &mut TestAppContext) {
        recovered_saved_label_repaints_and_saves(RecoveredLabelEdit::Style, true, cx);
    }

    #[gpui::test]
    #[ignore = "requires the matching evb-engine beside the test executable and pdftoppm"]
    fn recovered_redone_saved_label_deletion_keeps_both_links_deleted_and_saves(
        cx: &mut TestAppContext,
    ) {
        recovered_saved_label_repaints_and_saves(RecoveredLabelEdit::RedoDelete, true, cx);
    }
    #[gpui::test]
    #[ignore = "requires the matching evb-engine beside the test executable and pdftoppm"]
    fn pending_label_reshapes_after_a_save_settles_and_the_view_reopens(cx: &mut TestAppContext) {
        use crate::{engine, store::Store, workspace::document::SaveIntent};
        use base64::Engine as _;
        cx.executor().allow_parking();
        let dir = crate::store::testing::scratch("pending-label-after-save");
        let path = dir.join("sample.pdf");
        fs::write(&path, recovery_label_blank_pdf()).unwrap();
        let old = engine::file_revision(&path).unwrap();
        let store = Store::open(&dir.join("store")).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(store));
        edits.import(vec![], &old).unwrap();
        edits
            .free_text(0, PAGE, [40., 550., 300., 610.], 14., "OLD")
            .unwrap();
        edits.save(None, &old, &[PAGE]).unwrap();
        let revision = engine::file_revision(&path).unwrap();
        let label = edits.live().next().unwrap().clone();
        let id = label.identity.id.clone();
        let mut note = NoteDraft::editing(&label).unwrap();
        note.text = "A".into();
        edits
            .accept_note(edits.prepare_note(note, PAGE)().unwrap())
            .unwrap();

        let grant = Grant::acquire(path.clone()).unwrap();
        install(cx, None, None);
        cx.update(crate::field::install);
        let shared = cx.update(|cx| {
            cx.new(|cx| SharedDocument::new(path.clone(), revision.clone(), Some(edits), cx))
        });
        let (left, cx) = cx.add_window_view(|window, cx| {
            let mut viewer = test_tab("saved-label", shared.clone(), &grant, window, cx);
            viewer.tab.opened_ok = true;
            viewer.tab.settled = true;
            viewer
        });
        cx.update(|_, cx| shared.update(cx, |doc, _| doc.set_pages(Arc::from([PAGE]))));
        let ticket = shared.update(cx, |doc, cx| {
            doc.begin_save(SaveIntent::Save, &revision, Arc::from([PAGE]), cx)
                .unwrap()
                .unwrap()
        });
        let done = ticket.run();
        let gate = cx.update(|_, cx| cx.global::<session::Session>().readers.push_open_gate());
        // The later color edit schedules a preview against the old generation.
        // Settle the real Save before its callback can adopt that preview.
        let _reopened = cx.update(|_, cx| {
            let mut later = shared.read(cx).edits.as_ref().unwrap().clone();
            assert!(later.recolor(&id, "#dc2626").unwrap());
            assert!(later.stale_previews());
            left.update(cx, |viewer, cx| viewer.commit_edits(later, cx));
            shared.update(cx, |doc, cx| doc.finish_save(done, cx).unwrap());
            let current = shared.read(cx).view_path();
            cx.global::<session::Session>()
                .readers
                .inert_pdf_pages(current, vec![PAGE])
        });
        drop(gate);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline
            && !cx.read(|cx| {
                let doc = shared.read(cx);
                left.read(cx).shown_generation() == doc.generation
                    && doc.edits.as_ref().is_some_and(|e| {
                        e.ready() && !e.stale_previews() && e.appearances().len() == 1
                    })
            })
        {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(2));
        }
        cx.run_until_parked();
        let mut final_edits = cx.read(|cx| {
            let doc = shared.read(cx);
            let edits = doc.edits.as_ref().unwrap();
            assert_eq!(left.read(cx).shown_generation(), doc.generation);
            assert_eq!(edits.get(&id).unwrap().fields["text"], "A");
            assert_eq!(edits.get(&id).unwrap().fields["color"], "#dc2626");
            assert!(!edits.stale_previews());
            assert_eq!(
                edits.appearances().len(),
                1,
                "later edit must be shaped on the reopened bytes"
            );
            assert_eq!(
                left.read(cx).document.as_ref().unwrap().changed_pages[&1].0["edits"]["entries"][0]
                    ["action"],
                "replace"
            );
            edits.clone()
        });
        let preview = dir.join("later-preview.pdf");
        fs::write(
            &preview,
            base64::engine::general_purpose::STANDARD
                .decode(&final_edits.appearances()[0].document)
                .unwrap(),
        )
        .unwrap();
        let render = |path: &std::path::Path| {
            let result = std::process::Command::new("pdftoppm")
                .args(["-r", "72", "-f", "1", "-singlefile"])
                .arg(path)
                .output()
                .unwrap();
            assert!(result.status.success() && result.stdout.starts_with(b"P6"));
            result.stdout
        };
        let expected = render(&preview);
        assert_ne!(render(&path), expected);
        let new_revision = engine::file_revision(&path).unwrap();
        final_edits.save(None, &new_revision, &[PAGE]).unwrap();
        assert_eq!(render(&path), expected);
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn draft_receipts_leave_both_panes_current_without_reprojecting(cx: &mut TestAppContext) {
        let (host, cx) = linked(cx, "draft-receipts");
        let (shared, panes, dir) = cx.read(|cx| {
            let host = host.read(cx);
            (
                host.shared.clone(),
                [host.a.clone(), host.b.clone()],
                host.dir.clone(),
            )
        });
        let paints = panes.each_ref().map(|view| {
            let count = std::rc::Rc::new(std::cell::Cell::new(0));
            let seen = count.clone();
            let sub = cx.update(|_, cx| cx.observe(view, move |_, _| seen.set(seen.get() + 1)));
            (count, sub)
        });
        let counts = |cx: &gpui::App| panes.each_ref().map(|v| v.read(cx).shared_changed_count());
        let receipt = |cx: &mut gpui::VisualTestContext, proven, result, projection, refresh| {
            let before = cx.read(counts);
            for (count, _) in &paints {
                count.set(0);
            }
            shared.update(cx, |doc, cx| {
                doc.deliver_draft_receipt_for_test(proven, result, projection, cx);
            });
            assert_eq!(cx.read(counts), before);
            for (count, _) in &paints {
                assert_eq!(count.get() != 0, refresh);
            }
        };
        panes[0].update(cx, |view, _| {
            view.tab.lost_work = Some(LostWork {
                directory: "old".into(),
                source_ref: None,
            });
        });
        let stored = || Ok(Some("current".to_owned()));
        receipt(cx, false, stored(), None, true);
        assert!(cx.read(|cx| panes[0].read(cx).tab.lost_work.is_none()));

        for undo in [false, true] {
            shared.update(cx, |doc, cx| {
                let mut edits = doc.edits.clone().unwrap();
                if undo {
                    assert!(edits.undo());
                } else {
                    let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
                    note.text = "Review".into();
                    edits.accept_sticky(note).unwrap();
                }
                assert!(doc.set_edits("tab-a", edits, cx));
            });
            receipt(cx, false, stored(), None, false);
            for pane in &panes {
                let edits = cx.read(|cx| pane.read(cx).edit_snapshot().unwrap().1);
                assert_eq!(edits.live().count(), usize::from(!undo));
            }
        }
        receipt(cx, true, stored(), None, true);
        assert!(cx.read(|cx| shared.read(cx).unsaved_work_proven()));
        receipt(cx, false, Err(Error::new("io", "disk full")), None, true);
        for pane in &panes {
            assert!(cx.update(|_, cx| pane.update(cx, |v, cx| v.notice(cx).is_some())));
        }
        receipt(cx, false, stored(), None, true);
        for pane in &panes {
            assert!(cx.update(|_, cx| pane.update(cx, |v, cx| v.notice(cx).is_none())));
        }

        let before = cx.read(counts);
        shared.update(cx, |doc, cx| {
            let mut projection = doc.edits.as_ref().unwrap().projection();
            projection.destination = dir.join("moved.pdf");
            doc.deliver_draft_receipt_for_test(false, stored(), Some(projection), cx);
        });
        assert_eq!(cx.read(counts), before.map(|n| n + 1));
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn seal_during_handover_ends_drag_refuses_stroke_and_typing_with_notice_and_reopens(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::editor::Tool;
        use crate::application::update::{StateSummary, test_support};

        let (dir, view, cx) = editable_tab("seal-handover-ui", cx);
        cx.update(|_, cx| {
            test_support::install_mock(
                StateSummary::Ready {
                    version: "0.2.1".into(),
                },
                cx,
            );
        });
        let bounds = page_bounds(&view, cx).unwrap();
        let at = bounds.origin + gpui::point(px(40.), px(50.));

        // 1. An ink drag in progress holds restart admission (`is_changing` -> `Busy`).
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.arm(Tool::Draw, cx);
                assert!(viewer.stroke_from(at));
                viewer.stroke_to(at + gpui::point(px(25.), px(30.)));
                assert!(viewer.editor.stroke.is_some());
                assert!(viewer.is_changing());
                assert_eq!(
                    viewer.restart_state(cx),
                    crate::viewport::RestartState::Busy
                );
                viewer.cancel_annotation();
            });
            test_support::set_state(
                StateSummary::Rechecking {
                    version: "0.2.1".into(),
                },
                cx,
            );
        });

        // 2. A refused stroke during Rechecking does NOT stay visible and shows the restarting notice.
        view.update(cx, |viewer, cx| {
            assert!(viewer.stroke_from(at));
            viewer.stroke_to(at + gpui::point(px(30.), px(45.)));
            viewer.stroke_end(cx);
        });
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.editor.stroke.is_none());
            assert_eq!(
                viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .edits
                    .as_ref()
                    .unwrap()
                    .live()
                    .count(),
                0,
                "refused stroke must not stay visible in the view"
            );
            assert_eq!(
                viewer
                    .shared()
                    .unwrap()
                    .read(cx)
                    .edits
                    .as_ref()
                    .unwrap()
                    .live()
                    .count(),
                0,
                "refused stroke must not be admitted to SharedDocument"
            );
        });

        // 3. Reopening on cancel/failure allows opening a note;
        // sealing again locks typing so refused letters do not appear; reopening unlocks typing & ink.
        cx.update(|window, cx| {
            test_support::set_state(
                StateSummary::Ready {
                    version: "0.2.1".into(),
                },
                cx,
            );
            view.update(cx, |viewer, cx| {
                viewer.dismiss_update_restart_prompt(window, cx);
                assert!(viewer.editor.feedback_state().is_none());
                viewer.arm(Tool::Note, cx);
                assert!(viewer.note_pointer(at, false, window, cx));
            });
        });
        cx.run_until_parked();
        cx.simulate_input("before");
        cx.update(|_, cx| {
            test_support::set_state(
                StateSummary::Rechecking {
                    version: "0.2.1".into(),
                },
                cx,
            );
        });
        cx.run_until_parked();
        cx.simulate_input(" blocked");
        cx.read(|cx| {
            let text = view.read(cx).editor.note_draft(cx).unwrap().text;
            assert_eq!(text, "before", "typed text while sealed must not appear");
        });

        // Reopen again: typing and drawing work normally.
        cx.update(|window, cx| {
            test_support::set_state(
                StateSummary::Ready {
                    version: "0.2.1".into(),
                },
                cx,
            );
            view.update(cx, |viewer, cx| {
                viewer.dismiss_update_restart_prompt(window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_input(" after");
        cx.read(|cx| {
            let text = view.read(cx).editor.note_draft(cx).unwrap().text;
            assert_eq!(text, "before after", "typing must work again after reopen");
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.cancel_note(window, cx);
                viewer.arm(Tool::Draw, cx);
                assert!(viewer.stroke_from(at));
                viewer.stroke_to(at + gpui::point(px(30.), px(45.)));
                viewer.stroke_end(cx);
            });
        });
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(
                viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .edits
                    .as_ref()
                    .unwrap()
                    .live()
                    .count(),
                1,
                "drawing must succeed and stay visible after reopen"
            );
        });
        let _ = fs::remove_dir_all(dir);
    }
}
