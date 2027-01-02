//! One window: its panes, their tab strips and the tab views (section 7.1).
//!
//! A tab view is a `Viewer`. This window owns which tab each pane shows, which pane is in front, the
//! close handshake for every tab, the window's crash checkpoint, and both ends of a tab transfer:
//! - the destination restores the tab from the source's snapshot (same tab id, same shared document,
//!   its view, history and note draft) and checkpoints it marked with its source;
//! - once the destination's view has opened, the source drops its tab and checkpoints, then the
//!   destination clears the mark. A destination that fails or does not answer in 12 s rolls back: the
//!   source keeps its tab, its document and its edits, and says so.
//!
//! A window whose only tab moved away closes (`shouldCloseSourceWindowAfterTransfer`).
#[cfg(test)]
mod first_frame;
#[cfg(test)]
mod focus_redraw;
#[cfg(test)]
mod linked_wake;
#[cfg(test)]
mod same_place;
pub(crate) mod teardown;

use super::{
    actions::*,
    attention,
    checkpoint::{NotReopened, PaneState, Stored, TabState, Workspace},
    close::{Confirmations, Decision, Scope},
    document::SharedDocument,
    layout::{Direction, Node, Orientation},
    model::{Model, Pane, Removed, new_id},
    session,
    tab_menu::{self, TabCommand},
};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::{
    bounded_json::shown,
    engine::Error,
    field,
    jobs::files,
    pilot_edit::combine::FileLoss,
    shell::{
        self,
        catalog::Command,
        commands::{self, Action, Origin},
        placement::{MIN_WINDOW_SIZE, Placement},
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    store::{
        installed::left_out,
        kept_notices::{self, KeptOriginal},
        lease, reach,
    },
    ui::{
        self, TooltipExt as _,
        chrome::{self, Frame},
        tokens,
    },
    viewport::{
        AboutFrom, ChoiceRow, LostWork, Opened, Options, SharedChrome, Sides, Silent, TabEvent,
        TabLifecycleInput, TabSeed, TabTemperature, ViewState, Viewer, WorkspaceContext,
        losses_in_files, pool_tier, resolve_tab_lifecycle,
    },
};
use evb_ui::Look;
use futures::{FutureExt as _, channel::oneshot};
use gpui::{
    AnyElement, AnyWindowHandle, App, AppContext, Bounds, ClickEvent, Context, Entity, EntityId,
    FocusHandle, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseUpEvent,
    ParentElement, Pixels, Point, Render, Role, ScrollEvent, ScrollHandle, Styled, Subscription,
    Window, WindowHandle, WindowId, WindowOptions, canvas, div, point, prelude::*, px, relative,
    size, svg,
};
use serde_json::json;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

/// M23: the active tab, then each tab with its pane, whether it is shown, and its view.
pub type AgentTabs<'a> = (
    Option<&'a String>,
    Vec<(&'a String, &'a String, bool, &'a Entity<Viewer>)>,
);

fn open_failure_id(path: &Path) -> String {
    format!("open-failure-{path:?}")
}

/// How long the drive of a closed tab's file has to answer before the tab says that it cannot be read.
const REOPEN_LIMIT: Duration = Duration::from_secs(3);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(12);
/// `MAX_WINDOW_TITLE_FILE_NAME_LENGTH` in `appWindowTitle.ts`, in UTF-16 units as JavaScript counts.
const TITLE_LIMIT: usize = 60;
const CHECKPOINT_DELAY: Duration = Duration::from_millis(400);

/// How a tab starts: a seed for its view, and the pane it goes in.
pub struct Seed {
    pub tab: TabSeed,
    pub pane: Option<String>,
    /// Restored with this message about the unsaved changes of its file.
    notice: Option<String>,
    from: Option<String>,
    /// Toast countdowns and retirement state carried across a tab transfer.
    toasts: Option<ui::ToastCarryover>,
}

impl Seed {
    pub fn blank() -> Self {
        Self::of(TabSeed::default())
    }

    pub fn opened(opened: Result<Opened, Error>) -> Self {
        Self::of(TabSeed {
            initial: Some(opened),
            ..TabSeed::default()
        })
    }

    pub fn of(tab: TabSeed) -> Self {
        Self {
            tab,
            pane: None,
            notice: None,
            from: None,
            toasts: None,
        }
    }
}

/// What a restored tab says about the unsaved changes of its file, which are in `kept`.
pub(super) fn restore_notice(
    key: &'static str,
    kept: &Path,
    file_name: &str,
    has_file: bool,
    cx: &App,
) -> String {
    let strings = &cx.global::<Settings>().active.strings;
    let mut text = strings.text(key).to_owned();
    // A draft that was never saved has no file to open instead.
    if key == "errors.workspace.unsavedWorkKeptDescription" && has_file {
        text.push(' ');
        text.push_str(strings.text("errors.workspace.openedAsLastSaved"));
    }
    text.replace("{path}", &kept.display().to_string())
        .replace("{fileName}", file_name)
}

/// The seeds of a claimed checkpoint's tabs, in its order.
pub fn seeds(
    stored: &Stored,
    shared: &BTreeMap<String, Entity<SharedDocument>>,
    notices: &BTreeMap<String, &'static str>,
    documents: &Path,
    cx: &App,
) -> Vec<Seed> {
    stored
        .workspace
        .tabs
        .iter()
        .map(|tab| {
            let directory = stored.directories.get(&tab.tab_id);
            let document = directory.and_then(|d| shared.get(d)).cloned();
            // A file that was still opening for the first time has no view yet, and opens as any file.
            let view = (document.is_some() || tab.current_page.is_some())
                .then_some(tab)
                .filter(|tab| tab.has_document())
                .map(ViewState::from_checkpoint);
            let path = tab.source_ref.clone().map(PathBuf::from);
            let key = directory.and_then(|directory| notices.get(directory).copied());
            let unsaved = key == Some(session::DRIVE_SILENT);
            let restoring = path.as_deref().is_some_and(lease::may_restore);
            let arrives = restoring || path.as_deref().is_some_and(reach::is_arriving);
            let is_silent = document.is_none()
                && path
                    .as_deref()
                    .is_some_and(|path| unsaved || restoring || reach::is_known_silent(path));
            Seed {
                tab: TabSeed {
                    tab_id: Some(tab.tab_id.clone()),
                    path: if document.is_some() { None } else { path },
                    // A recovered working copy supplies its owner explicitly.
                    // A plain source tab must not inherit its unsaved edits.
                    from_disk: document.is_none(),
                    lost_work: directory
                        .or(tab.lost_directory.as_ref())
                        .filter(|_| document.is_none())
                        .map(|directory| LostWork {
                            directory: directory.clone(),
                            source_ref: tab.source_ref.clone(),
                        }),
                    holders: tab.holders,
                    shared: document,
                    history: view
                        .as_ref()
                        .and_then(|_| tab.navigation.clone())
                        .and_then(super::navigation::History::restored)
                        .unwrap_or_default(),
                    view,
                    silent: is_silent.then_some(Silent {
                        unsaved,
                        asking: false,
                        arrives,
                    }),
                    ..TabSeed::default()
                },
                pane: tab.pane_id.clone(),
                // The tab says it itself, for as long as it waits.
                notice: directory.zip(key).filter(|_| !(is_silent && unsaved)).map(
                    |(directory, key)| {
                        let file = tab.file_name.as_deref().unwrap_or_default();
                        let kept = documents.join(directory);
                        restore_notice(key, &kept, file, tab.source_ref.is_some(), cx)
                    },
                ),
                from: None,
                toasts: None,
            }
        })
        .collect()
}

/// The window's title (`resolveAppWindowTitle` for the desktop): the active
/// tab's file name, cut at whole characters with an ellipsis, or the product
/// name when the tab shows no document. The app switcher, taskbar and the
/// Window menu name windows by it (W20).
pub(super) fn window_title(file_name: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    let name = file_name.trim();
    if name.is_empty() {
        return crate::version::product_name().to_owned();
    }
    let units = |text: &str| text.encode_utf16().count();
    if units(name) <= TITLE_LIMIT {
        return name.to_owned();
    }
    let mut kept = String::new();
    for grapheme in name.graphemes(true) {
        if units(&kept) + units(grapheme) > TITLE_LIMIT - 1 {
            break;
        }
        kept.push_str(grapheme);
    }
    format!("{}…", kept.trim_end())
}

/// An open tab menu: the tab it was opened on, the view that shows it and its commands.
struct OpenTabMenu {
    tab: String,
    surface: EntityId,
    commands: Vec<TabCommand>,
}

/// A workspace window. Its root view is the component layer's `Root`
/// around a `WorkspaceWindow` (D32); the session finds and reaches every
/// workspace through this handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorkspaceHandle(WindowHandle<ui::Root>);

impl WorkspaceHandle {
    /// A workspace window, including one being updated whose root cannot be read.
    /// Session enumeration excludes the temporary opening view first.
    pub fn of(window: AnyWindowHandle) -> Option<Self> {
        window.downcast::<ui::Root>().map(Self)
    }

    pub fn window_id(&self) -> WindowId {
        self.0.window_id()
    }

    #[cfg(test)]
    pub fn window(&self) -> AnyWindowHandle {
        self.0.into()
    }

    pub fn read<'a>(&self, cx: &'a App) -> gpui::Result<&'a WorkspaceWindow> {
        Ok(workspace(self.0.read(cx)?).read(cx))
    }

    pub fn update<C: AppContext, R>(
        &self,
        cx: &mut C,
        update: impl FnOnce(&mut WorkspaceWindow, &mut Window, &mut Context<WorkspaceWindow>) -> R,
    ) -> gpui::Result<R> {
        self.0.update(cx, |root, window, cx| {
            workspace(root).update(cx, |workspace, cx| update(workspace, window, cx))
        })
    }
}

/// A root's view is fixed when its window opens.
fn workspace(root: &ui::Root) -> Entity<WorkspaceWindow> {
    ui::content(root).expect("a workspace window's root wraps its workspace")
}

/// A job can finish while its viewer or workspace is being updated. Resolve
/// the keyboard target after those borrows end, using the current tab.
pub(crate) fn focus_after_question(viewer: &Viewer, window: &mut Window, cx: &mut Context<Viewer>) {
    let Some(root) = window.root::<ui::Root>().flatten() else {
        // A standalone viewer has no panes or tab strip.
        window.focus(&viewer.focus_handle(cx), cx);
        return;
    };
    let id = cx.entity_id();
    window.defer(cx, move |window, cx| {
        let workspace = workspace(root.read(cx));
        if let Some(active) = workspace.read(cx).active_viewer()
            && active.entity_id() == id
        {
            let viewer = active.read(cx);
            // Activation focuses a waiting question. Once it closes, replace
            // its retired handle even while this window is in the background.
            if viewer.has_job_question() && !window.is_window_active() {
                return;
            }
            let focus = viewer.focus_handle(cx);
            window.focus(&focus, cx);
        }
    });
}

/// During key dispatch the window is borrowed, so read its root directly.
pub(crate) fn escape_fullscreen(window: &mut Window, cx: &mut App) -> bool {
    if crate::application::update::sealed(cx) {
        return false;
    }
    if let Some(root) = window.root::<ui::Root>().flatten() {
        let workspace = workspace(root.read(cx));
        let workspace = workspace.read(cx);
        if workspace.split_menu_open(cx) {
            return false;
        }
        if let Some(viewer) = workspace.active_viewer().cloned() {
            return viewer.update(cx, |viewer, cx| viewer.escape(window, cx));
        }
    }
    crate::shell::toggle_fullscreen(window);
    true
}

/// The first window while the locked store or the session claim still awaits a drive.
/// This has no tabs, checkpoint, activation target or update health signal.
struct OpeningView;

impl Render for OpeningView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = &cx.global::<Settings>().active;
        let theme = Theme::new(settings.dark);
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .bg(theme.chrome)
            .text_color(theme.muted)
            .child(ui::motion::icon("ph:circle-notch", px(16.), theme.primary))
            .child(settings.strings.text("combinePdf.opening").to_owned())
    }
}

type OpeningTask = gpui::Task<gpui::Result<WindowHandle<ui::Root>>>;

struct FirstWindow {
    _delay: gpui::Task<()>,
    // Own the request directly. Dropping a task awaiting it only drops its future on a later poll.
    _open: Option<OpeningTask>,
    handle: Option<AnyWindowHandle>,
}
impl gpui::Global for FirstWindow {}

pub(super) fn opening(cx: &App) -> Option<WindowId> {
    cx.try_global::<FirstWindow>()?
        .handle
        .map(|handle| handle.window_id())
}

pub(crate) fn show_if_slow(
    place: Option<Placement>,
    size: Option<(f32, f32)>,
    delay: Duration,
    close: Rc<std::cell::Cell<bool>>,
    cx: &mut App,
) {
    let show = cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        cx.update(|cx| {
            let place = place.or_else(|| cx.global::<Settings>().placement());
            let (display, bounds) = Placement::opening(place, size, cx);
            let options = window_options(Frame::chosen(cx), display, bounds, true);
            let activate = !options.show && options.focus;
            let open = cx.open_window(options, move |window, cx| {
                cx.global_mut::<FirstWindow>().handle = Some(window.window_handle());
                if activate {
                    window.activate_window();
                }
                window.on_window_should_close(cx, move |_, _| {
                    close.set(true);
                    false
                });
                let view = cx.new(|_| OpeningView);
                cx.new(|cx| ui::root(view, window, cx))
            });
            cx.global_mut::<FirstWindow>()._open = Some(open);
        });
    });
    cx.set_global(FirstWindow {
        _delay: show,
        _open: None,
        handle: None,
    });
}

/// Opens a workspace window whose root wraps the view `build` makes.
fn open_window(
    placement: Option<Placement>,
    restoring: bool,
    cx: &mut App,
    build: impl FnOnce(Placement, &mut Window, &mut Context<WorkspaceWindow>) -> WorkspaceWindow
    + 'static,
) -> OpeningTask {
    session::window_opens(cx);
    // The `systemTitleBar` setting chooses how a window is built when it opens.
    let frame = Frame::chosen(cx);
    let (display_id, bounds) =
        Placement::opening(placement, cx.global::<session::Session>().size, cx);
    let initial = Placement::initial(bounds, display_id, cx);
    let options = window_options(frame, display_id, bounds, restoring);
    let activate = !options.show && options.focus;
    #[cfg(test)]
    if let Err(error) = crate::store::drill::point("open-workspace-window") {
        return gpui::Task::ready(Err(error.into()));
    }
    let make = move |window: &mut Window, cx: &mut App| {
        session::window_opens(cx);
        cx.new(|cx| WorkspaceWindow {
            frame,
            ..build(initial, window, cx)
        })
    };
    // The claim maps oldest first. Reuse that first window in place and let
    // the remaining ones open above it, in normal order.
    if cx.has_global::<FirstWindow>()
        && let Some(handle) = cx.remove_global::<FirstWindow>().handle
    {
        return gpui::Task::ready(handle.update(cx, |_, window, cx| {
            let workspace = make(window, cx);
            window.replace_root(cx, |window, cx| ui::root(workspace, window, cx));
            handle.downcast::<ui::Root>().unwrap()
        }));
    }
    cx.open_window(options, move |window, cx| {
        if activate {
            window.activate_window();
        }
        let workspace = make(window, cx);
        cx.new(|cx| ui::root(workspace, window, cx))
    })
}

struct Incoming {
    written: Option<oneshot::Receiver<bool>>,
    source: WorkspaceHandle,
    from: String,
    created_for_transfer: bool,
}

#[derive(Clone, Copy)]
pub enum Target {
    NewWindow,
    Window(WorkspaceHandle),
}

#[derive(Clone)]
struct DraggedTab {
    tab: String,
    title: String,
    /// It was its pane's shown tab and a linkable PDF, or the pane's only tab, before it was lifted:
    /// dropped on its own pane's edge it opens a second view there (`linkOnOwnEdge`).
    view_on_own_edge: bool,
}

/// The nearest outer quarter of a pane's content previews a split; the centre never changes the
/// layout (`edgeAt` in `useTabDragReorder.ts`).
fn edge_at(bounds: Bounds<Pixels>, point: gpui::Point<Pixels>) -> Option<Direction> {
    let dx = (point.x - bounds.origin.x) / bounds.size.width;
    let dy = (point.y - bounds.origin.y) / bounds.size.height;
    let distance = dx.min(dy).min(1. - dx).min(1. - dy);
    if !(0. ..=0.25).contains(&distance) {
        return None;
    }
    Some(if distance == dx {
        Direction::Left
    } else if distance == dy {
        Direction::Up
    } else if distance == 1. - dx {
        Direction::Right
    } else {
        Direction::Down
    })
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(theme.overlay)
            .border_1()
            .border_color(theme.border)
            .child(self.title.clone())
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct MenuSnapshot {
    pub focus: commands::Focus,
    pub text_edit: Option<field::EditState>,
    pub scan_undo: bool,
    pub scan_redo: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CopyNotice {
    /// Verified on disk; dismissing marks it as told.
    Checked(PathBuf),
    /// Exists on disk, but could not be checked yet; dismissing does not mark it as told.
    Unchecked(PathBuf),
}

impl CopyNotice {
    fn path(&self) -> &Path {
        match self {
            Self::Checked(path) | Self::Unchecked(path) => path,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct WindowNotice {
    pub id: u64,
    pub text: String,
    pub detail: Option<String>,
    pub persistent: bool,
    retry_work: Option<String>,
    /// If set, dismissing this notice forgets this persisted kept-original notice (ED-24).
    pub kept_original: Option<KeptOriginal>,
    exports: Vec<crate::output::ExportReceipt>,
    /// A copy of unsaved changes. A checked copy's notice counts as told once dismissed.
    pub copy: Option<CopyNotice>,
    /// The folder of a document that cannot open yet. Its notice comes at every start until the reader
    /// wants to hear no more of it.
    pub unproved: Option<PathBuf>,
    /// The specific detached Scan Cleanup write whose failure this notice reports; acknowledged by
    /// write id on dismissal or expiry so closing an older notice never clears a newer failure.
    pub scan_failure: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SplitChoice {
    /// Split this pane in `Direction` (when not yet split).
    Split(Direction),
    /// Flip the enclosing split between side-by-side and one above the other (when already split).
    SwitchOrientation {
        split_id: String,
        orientation: Orientation,
    },
    OpenFile,
    NewWhiteboard,
    MoveTab(String),
    /// Close only this side, keeping its tabs open on a surviving side.
    CloseSide,
    /// Collapse every pane into this pane, keeping unique tabs and closing redundant linked views.
    JoinPanes,
}

enum WhiteboardTarget {
    Here,
    Split(String, Direction),
    Pane(String),
}

/// Where the split menu's "Open on the other side" opens a new pane when not yet split.
const NEW_PANE_SIDE: Direction = Direction::Right;

pub(super) const RECENT_RESTORE_TOAST_ID: &str = "recent-restore";

fn toast_labels(cx: &App) -> ui::ToastLabels {
    let strings = &cx.global::<Settings>().active.strings;
    ui::ToastLabels {
        dismiss: strings.text("common.dismiss").to_owned().into(),
        dismiss_all: strings.text("common.dismissAll").to_owned().into(),
        details: strings.text("errors.runtime.details").to_owned().into(),
        copy: strings.text("errors.runtime.copy").to_owned().into(),
        copied: strings.text("errors.runtime.copied").to_owned().into(),
    }
}

/// What decides where a pane's shown tab is in its strip.
#[derive(PartialEq)]
struct TabPlace {
    shown: String,
    /// The width of the strip, what its row reserves at each end, and the interface scale.
    room: [Pixels; 4],
    labels: Vec<String>,
}

/// No view is retired until every affected view has agreed to this close.
struct SideClose {
    pane: String,
    join_all: bool,
    before: Model,
    asking: String,
    answers: Confirmations,
}

/// A reader waiting for its first picture. Only new tabs need an insertion point.
struct Opening {
    id: String,
    hold: Option<gpui::Task<()>>,
    background: bool,
    source: Option<String>,
    command: Option<TabCommand>,
    pending: std::rc::Weak<()>,
    closed: Option<session::ClosedTab>,
}

impl Opening {
    fn new(
        id: String,
        source: Option<String>,
        closed: Option<session::ClosedTab>,
        cx: &mut Context<WorkspaceWindow>,
    ) -> Self {
        let tab = id.clone();
        // A new file gets its tab after a while. A tab that is in the strip already leaves the last
        // picture, with the opening mark over it, until it has one of its own.
        let hold = source.is_some().then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(crate::viewport::PAGE_TURN_HOLD_LIMIT)
                    .await;
                let _ = this.update(cx, |workspace, cx| {
                    if let Some(opening) = workspace.opening.iter_mut().find(|o| o.id == tab) {
                        opening.hold = None;
                        cx.notify();
                    }
                });
            })
        });
        Self {
            id,
            hold,
            background: false,
            source,
            command: None,
            pending: crate::application::pending_view(cx),
            closed,
        }
    }
}

pub struct WorkspaceWindow {
    /// The checkpoint owner id.
    pub id: String,
    window: WindowId,
    model: Model,
    tabs: HashMap<String, Entity<Viewer>>,
    /// Most-recently-activated tab ids, front = newest (W22 inactive tab memory policy).
    activation_order: Vec<String>,
    opening: VecDeque<Opening>,
    subscriptions: HashMap<String, Vec<Subscription>>,
    options: Options,
    /// Tabs one command still has to close; the first is asking about unsaved work.
    closing_tabs: VecDeque<String>,
    closing_side: Option<SideClose>,
    checkpoint_due: bool,
    checkpoint_scheduled: bool,
    last_written: Option<Vec<u8>>,
    /// Tabs of a restored checkpoint still opening; the checkpoint stays marked until they have, or until
    /// an orderly end shows that they did not stop the app.
    restoring: BTreeSet<String>,
    incoming: HashMap<String, Incoming>,
    outgoing: HashMap<String, Rc<()>>,
    merge: Option<(WorkspaceHandle, VecDeque<String>)>,
    notices: Vec<WindowNotice>,
    next_notice_id: u64,
    /// Window-owned shared toolbar and status bar entities (R17.1).
    chrome: SharedChrome,
    /// Whether the sidebar and the Assistant are open, shared with every tab.
    sides: Sides,
    toasts: Entity<ui::ToastHost>,
    /// Last document destination checked for a persisted kept-original notice per tab (ED-24).
    checked_kept_notices: HashMap<String, PathBuf>,
    /// The documents this window has said may lack pages, by key: a dismissed notice stays away.
    noticed_missing_pages: BTreeSet<u64>,
    split_bounds: HashMap<String, (Orientation, Bounds<Pixels>, [Pixels; 2])>,
    /// Each tab as last painted: its menu opens under it from the keyboard.
    tab_bounds: HashMap<String, Bounds<Pixels>>,
    /// Per-tab focus handles for arrow/Home/End keyboard navigation along the strip.
    tab_focuses: HashMap<String, FocusHandle>,
    /// Tabs whose painted title is cut short: hovering one shows the whole name.
    shortened_tabs: Rc<RefCell<HashSet<String>>>,
    /// Per-pane horizontal scroll handles for overflowing tab strips.
    tab_scrolls: HashMap<String, ScrollHandle>,
    /// Tab and pointer position where a middle-button press began (closed on matching release).
    middle_press: Option<(String, Point<Pixels>)>,
    /// Pane whose non-title-row empty strip received a left press (opens a new tab on double-click).
    empty_strip_down: Option<String>,
    /// What placed each pane's shown tab in its strip, to follow it when that changes.
    tab_shown: RefCell<HashMap<String, TabPlace>>,
    /// Anchored split-view menu built on C3 `ui::Menu`.
    split_menu: Entity<ui::Menu<SplitChoice>>,
    /// Pane that currently owns the open split-view menu.
    split_menu_pane: Option<String>,
    /// The pane edge a dragged tab would split now, previewed on that pane.
    split_preview: Option<(String, Direction)>,
    /// The title the platform window shows now.
    title: String,
    /// How the window was built: the system's title bar or the drawn title row.
    frame: Frame,
    /// Title-row move/double-click gesture state, kept across re-renders.
    title_drag: Rc<chrome::DragState>,
    /// Painted bounds of the Windows/Linux `≡` window menu button, so `F10`,
    /// bare `Alt`, and `Alt+<letter>` anchor directly beneath it.
    window_menu_bounds: Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// The assistant panel takes the title row's end in this frame.
    /// Width of the mounted right-side assistant column (panel + sash, collapsed rail, or 0).
    assistant_reserve: Pixels,
    tab_menu: Option<OpenTabMenu>,
    maximized_pane: Option<String>,
    menu_snapshot: MenuSnapshot,
    frame_rendered: bool,
    placement: Placement,
    /// `Placement::below` when the last update restart began, and after it what to put back.
    pub(super) below: Option<u32>,
    /// Focus handle for the window-wide handover cover shown while `update::sealed(cx)`.
    seal_focus: FocusHandle,
    /// Focus captured when the handover cover opened, restored when the seal opens.
    seal_return: Option<Option<FocusHandle>>,
    _bounds: Subscription,
    _activation: Option<Subscription>,
    _split_menu_chosen: Subscription,
    _split_menu_closed: Subscription,
    _menu_keys: Subscription,
    _restore_focus: Subscription,
    /// The focus the last frame was drawn with, and whether the window was active.
    drawn_focus: (Option<gpui::WeakFocusHandle>, bool),
}

/// Scrolls an overflowing horizontal tab list from either horizontal or vertical
/// wheel deltas; returns `true` when the strip overflows and handled the wheel.
fn scroll_tab_strip(scroll: &ScrollHandle, event: &ScrollEvent, line_height: Pixels) -> bool {
    let max_x = scroll.max_offset().x;
    if max_x <= px(0.) {
        return false;
    }
    let delta = event.delta.pixel_delta(line_height);
    let dx = if f32::from(delta.x).abs() > 0.01 {
        delta.x
    } else {
        delta.y
    };
    if f32::from(dx).abs() <= 0.01 {
        return false;
    }
    let current = scroll.offset();
    let next_x = (current.x + dx).clamp(-max_x, px(0.));
    scroll.set_offset(point(next_x, current.y));
    true
}

fn pane_title_row_reserve_end(
    right_edge: bool,
    frame_reserve_end: Pixels,
    assistant_reserve: Pixels,
) -> Pixels {
    if right_edge {
        (frame_reserve_end - assistant_reserve.max(px(0.))).max(px(0.))
    } else {
        px(0.)
    }
}

/// The length of the page areas a split shares between its two sides, and the length each side gets.
/// `strips` are the tab strips the sides start with, which no side pays for alone: equal shares give
/// equal page areas. The layout puts edges on device pixels, so the lengths are whole ones.
pub(super) fn split_lengths(
    ratio: f64,
    length: Pixels,
    strips: [Pixels; 2],
    window: &Window,
) -> (f64, Pixels, Pixels) {
    let free = (length - window.pixel_snap(px(ui::Sash::GAP))).max(px(0.));
    let pages = (free - strips[0] - strips[1]).max(px(0.));
    let available = f64::from(pages);
    let share = Node::clamp_ratio_for_size(ratio, available) as f32;
    let first = (strips[0] + window.pixel_snap(pages * share)).min(free);
    (available, first, free - first)
}

/// The height of the tab strip a pane below another keeps above its pages.
fn lower_strip_height(window: &Window, cx: &App) -> Pixels {
    if shell::fullscreen(window) {
        return px(0.);
    }
    let scale = Look::of(cx).scale(window);
    window.pixel_snap(px((chrome::ROW * scale).round()))
}

/// Whether the document of `viewer` stays open in another window after a close of `scope`. `here`
/// counts the tabs of this window that show each document.
fn survives(viewer: &Viewer, scope: Scope, here: &HashMap<u64, usize>, cx: &App) -> bool {
    !matches!(scope, Scope::Quit | Scope::UpdateRestart)
        && viewer.shared().is_some_and(|shared| {
            let shared = shared.read(cx);
            shared.views() > here.get(&shared.key).copied().unwrap_or(0)
        })
}

fn window_options(
    frame: Frame,
    display_id: Option<gpui::DisplayId>,
    bounds: gpui::WindowBounds,
    _restoring: bool,
) -> WindowOptions {
    frame.window_options(
        crate::version::product_name().into(),
        WindowOptions {
            display_id,
            #[cfg(target_os = "macos")]
            focus: !_restoring || !gpui_platform_macos::restore_in_background(),
            #[cfg(windows)]
            focus: !_restoring || !gpui_platform_windows::restore_in_background(),
            // GPUI Windows can stage zoom before the first activation.
            show: !(cfg!(windows) && matches!(bounds, gpui::WindowBounds::Maximized(_))),
            window_bounds: Some(bounds),
            window_min_size: Some(size(px(MIN_WINDOW_SIZE.0), px(MIN_WINDOW_SIZE.1))),
            // The desktop entry's name: Linux docks find the icon by it.
            app_id: Some(crate::version::Identity::THIS_BUILD.package_name().into()),
            ..Default::default()
        },
    )
}

/// Opens a window with `seeds` as its tabs. `ready` tells which window it is, once that exists.
pub fn open(
    options: Options,
    seeds: Vec<Seed>,
    ready: Option<oneshot::Sender<WorkspaceHandle>>,
    cx: &mut App,
) {
    // The process is about to exit: nothing done in a new window would be asked about or kept.
    if session::quit_ended(cx) {
        return;
    }
    let placement = match session::front(cx) {
        Some(source) => source
            .read(cx)
            .ok()
            .map(|w| w.placement.clone())
            .or_else(|| cx.global::<Settings>().placement())
            .map(Placement::cascade),
        None => cx.global::<Settings>().placement(),
    };
    let first = cx.windows().is_empty();
    let task = open_window(placement, first, cx, |initial, window, cx| {
        let workspace =
            WorkspaceWindow::new(options, Model::new(), seeds, initial, None, window, cx);
        if let Some(ready) = ready
            && let Some(handle) = WorkspaceHandle::of(window.window_handle())
        {
            let _ = ready.send(handle);
        }
        workspace
    });
    cx.spawn(async move |cx| {
        if let Err(error) = task.await {
            stderr_line!("evb-viewer-next: cannot open a window: {error}");
            cx.update(|cx| {
                if cx.windows().is_empty() {
                    let report = first
                        && cx
                            .global::<session::Session>()
                            .store
                            .as_ref()
                            .is_some_and(crate::store::Store::has_lock);
                    crate::application::startup::show(
                        &cx.global::<Settings>().active.strings,
                        &std::io::Error::other(error.to_string()),
                        cx.global::<session::Session>().viewer_log.as_deref(),
                        report,
                    );
                    crate::application::shutdown::quit(cx);
                } else {
                    session::show_error("errors.file.open", None, cx);
                }
            });
        }
    })
    .detach();
}

/// Only explicit links between plain source tabs can supply a sleeping view's owner.
/// Recovered copies already have one, and a missing directory must stay a separate recovery.
#[derive(Default)]
pub struct RestoreLinks(BTreeMap<String, Rc<crate::viewport::RestoreGroup>>);

impl RestoreLinks {
    pub fn new(windows: &[Stored]) -> Self {
        let sources: BTreeMap<_, _> = windows
            .iter()
            .flat_map(|w| {
                w.workspace
                    .tabs
                    .iter()
                    .filter(|t| {
                        !t.picture
                            && t.lost_directory.is_none()
                            && !w.directories.contains_key(&t.tab_id)
                            && t.source_ref.is_some()
                    })
                    .map(|t| (t.tab_id.as_str(), t))
            })
            .collect();
        let present: HashSet<_> = windows
            .iter()
            .flat_map(|w| w.workspace.tabs.iter().map(|t| t.tab_id.as_str()))
            .collect();
        let mut links = Self::default();
        let mut missing = BTreeMap::new();
        for tab in sources.values() {
            let Some(root) = tab.linked_to_tab_id.as_deref().filter(|id| !id.is_empty()) else {
                continue;
            };
            let group = if let Some(first) = sources.get(root) {
                if first.linked_to_tab_id.is_some() || first.source_ref != tab.source_ref {
                    continue;
                }
                links.0.entry(first.tab_id.clone()).or_default()
            } else if !present.contains(root) {
                // Another window may have been left out of the claim. A present but
                // excluded root (a recovery or picture) cannot authorize this link.
                missing
                    .entry((root, tab.source_ref.as_deref()))
                    .or_default()
            } else {
                continue;
            };
            let group = group.clone();
            links.0.insert(tab.tab_id.clone(), group);
        }
        links
    }

    pub fn prepare(&self, seeds: &mut [Seed]) {
        for seed in seeds {
            seed.tab.restore_group = seed
                .tab
                .tab_id
                .as_ref()
                .and_then(|id| self.0.get(id))
                .cloned();
        }
    }
}

/// Opens a claimed window under `id`, whose checkpoint the claim already wrote marked restoring.
pub fn open_restored(
    options: Options,
    id: String,
    stored: Stored,
    mut seeds: Vec<Seed>,
    cx: &mut App,
) -> oneshot::Receiver<()> {
    let workspace = &stored.workspace;
    let panes = workspace
        .panes
        .iter()
        .map(|pane| Pane {
            id: pane.pane_id.clone(),
            tabs: pane.tab_ids.clone(),
            active: pane.active_tab_id.clone(),
        })
        .collect();
    let model = Model::restore(
        workspace.layout.clone(),
        panes,
        workspace.active_pane_id.as_deref(),
    )
    .unwrap_or_else(Model::new);
    let inspect = session::needs_activation_inspection(cx);
    for (seed, tab) in seeds.iter_mut().zip(&workspace.tabs) {
        if (!inspect || tab.picture)
            && seed.notice.is_none()
            && seed.tab.silent.is_none()
            && seed.tab.shared.is_none()
            && tab.has_document()
            && tab.requires_save_as_on_first_save != Some(true)
            && model
                .pane_of(&tab.tab_id)
                .is_some_and(|pane| pane.active.as_deref() != Some(&tab.tab_id))
        {
            seed.tab.cold_checkpoint = Some(tab.clone());
        }
    }
    let notices = workspace.not_reopened.clone().unwrap_or_default();
    let (sidebar, assistant) = workspace.sides();
    let below = workspace.native_placement.as_ref().and_then(|p| p.below);
    let task = open_window(
        workspace.native_placement.clone(),
        true,
        cx,
        move |initial, window, cx| {
            let mut workspace =
                WorkspaceWindow::new(options, model, seeds, initial, Some(id), window, cx);
            workspace.sides.start(sidebar, assistant);
            workspace.below = below;
            if assistant {
                // Nobody presses its button, which reads the providers.
                crate::assistant::runtime::recheck_on_return(cx);
            }
            workspace.not_reopened(notices, cx);
            workspace.write_checkpoint_now(cx);
            workspace
        },
    );
    // Do not route a file association until the restored windows are
    // addressable. A slow document inside one does not delay other files.
    let (ready, mapped) = oneshot::channel();
    cx.spawn(async move |_| match task.await {
        Ok(_) => {
            let _ = ready.send(());
        }
        Err(error) => stderr_line!("evb-viewer-next: cannot open a restored window: {error}"),
    })
    .detach();
    mapped
}

impl WorkspaceWindow {
    fn new(
        options: Options,
        model: Model,
        seeds: Vec<Seed>,
        placement: Placement,
        id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::app_log::log_graphics_adapter(window);
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |workspace, cx| workspace.try_close(window, cx))
                .unwrap_or(true)
        });
        let activation = cx.observe_window_activation(window, |workspace, window, cx| {
            let active = window.is_window_active();
            workspace
                .toasts
                .update(cx, |host, cx| host.set_window_active(active, cx));
            if active {
                attention::window_activated(window, cx);
                if workspace
                    .active_viewer()
                    .is_some_and(|v| v.read(cx).has_job_question())
                {
                    workspace.focus_active(window, cx);
                }
                workspace.record_placement(window, cx);
                crate::shell::settings::Settings::follow_text_size(cx);
                ui::motion::follow_system(cx);
                ui::contrast::follow_system(cx);
                let settings_shown = workspace.has_visible_settings_page(cx);
                crate::default_app::refresh_on_activation(settings_shown, cx);
                session::set_front(window.window_handle(), cx);
                if crate::application::update::update_notice(window, cx).is_some() {
                    cx.refresh_windows();
                }
                // Refresh the snapshot and defer menu rebuilding until this
                // `&mut WorkspaceWindow` borrow ends; calling `shell::menus`
                // synchronously here fails `front_handle.read(cx)` with a
                // re-entrant borrow and falls back to the no-document menu set.
                workspace.sync_menus(window, cx);
                cx.defer(shell::menus);
            } else if let Some(viewer) = workspace.active_viewer().cloned() {
                viewer.update(cx, |viewer, cx| viewer.share_open_note(window, cx));
            }
        });
        // A contrast theme can change while the window stays in front.
        cx.observe_window_appearance(window, |_, _, cx| ui::contrast::follow_system(cx))
            .detach();
        let restored = !model.tabs().is_empty();
        let split_menu = ui::Menu::new(cx);
        let _split_menu_chosen = cx.subscribe_in(
            &split_menu,
            window,
            |workspace, _, chosen: &ui::MenuChosen<SplitChoice>, window, cx| {
                workspace.run_split_choice(chosen.0.clone(), window, cx);
            },
        );
        let _split_menu_closed = cx.subscribe_in(
            &split_menu,
            window,
            |workspace, _, _: &ui::menu::MenuClosed, _, cx| {
                if !workspace.split_menu.read(cx).is_open() {
                    workspace.split_menu_pane = None;
                }
                workspace.sync_context(cx);
                cx.notify();
            },
        );
        let toasts = ui::ToastHost::new(toast_labels(cx), cx);
        toasts.update(cx, |host, cx| {
            host.set_window_active(window.is_window_active(), cx)
        });
        let mut had_toasts = false;
        cx.observe(&toasts, move |workspace, toasts, cx| {
            let empty = toasts.read(cx).is_empty();
            if had_toasts && empty && workspace.notices.is_empty() {
                cx.defer(crate::default_app::maybe_show_offer);
            }
            had_toasts = !empty;
        })
        .detach();
        let chrome = SharedChrome::new(cx);
        let mut workspace = Self {
            id: id.unwrap_or_else(|| new_id("window")),
            window: window.window_handle().window_id(),
            model,
            tabs: HashMap::new(),
            activation_order: Vec::new(),
            opening: VecDeque::new(),
            subscriptions: HashMap::new(),
            options,
            closing_tabs: VecDeque::new(),
            closing_side: None,
            checkpoint_due: false,
            checkpoint_scheduled: false,
            last_written: None,
            restoring: BTreeSet::new(),
            incoming: HashMap::new(),
            outgoing: HashMap::new(),
            merge: None,
            notices: Vec::new(),
            next_notice_id: 1,
            chrome,
            sides: Sides::default(),
            toasts,
            checked_kept_notices: HashMap::new(),
            noticed_missing_pages: BTreeSet::new(),
            split_bounds: HashMap::new(),
            tab_bounds: HashMap::new(),
            tab_focuses: HashMap::new(),
            shortened_tabs: Rc::default(),
            tab_scrolls: HashMap::new(),
            middle_press: None,
            empty_strip_down: None,
            tab_shown: RefCell::default(),
            split_menu,
            split_menu_pane: None,
            split_preview: None,
            // The first frame names the window.
            title: String::new(),
            frame: Frame::System,
            title_drag: Rc::default(),
            window_menu_bounds: Rc::default(),
            assistant_reserve: px(0.),
            tab_menu: None,
            maximized_pane: None,
            menu_snapshot: MenuSnapshot::default(),
            frame_rendered: false,
            placement,
            below: None,
            seal_focus: cx.focus_handle(),
            seal_return: None,
            _bounds: cx.observe_window_bounds(window, Self::record_placement),
            _activation: Some(activation),
            _split_menu_chosen,
            _split_menu_closed,
            _menu_keys: {
                let window_id = window.window_handle().window_id();
                let weak_workspace = cx.weak_entity();
                cx.intercept_keystrokes(move |event, window, cx| {
                    if cfg!(target_os = "macos") || window.window_handle().window_id() != window_id
                    {
                        return;
                    }
                    if crate::application::update::sealed(cx) {
                        let key = event.keystroke.key.as_str();
                        let m = event.keystroke.modifiers;
                        let can_cancel = crate::application::update::Command::Cancel.enabled(cx);
                        let allow_cancel = can_cancel
                            && ((!m.modified() && matches!(key, "enter" | "space" | "escape"))
                                || (key == "tab" && !m.control && !m.platform && !m.alt));
                        let allow_quit = can_cancel
                            && key == "q"
                            && if cfg!(target_os = "macos") {
                                m.platform && !m.control && !m.alt && !m.shift
                            } else {
                                m.control && !m.platform && !m.alt && !m.shift
                            };
                        if !allow_cancel && !allow_quit {
                            cx.stop_propagation();
                        }
                        return;
                    }
                    let handled = weak_workspace
                        .update(cx, |workspace, cx| {
                            workspace.handle_menu_key(&event.keystroke, window, cx)
                        })
                        .unwrap_or(false);
                    if handled {
                        cx.stop_propagation();
                    }
                })
            },
            // A button can disappear when its action succeeds (clear history,
            // dismiss an error), or when a resize folds it into the menu.
            _restore_focus: cx.on_focus_lost(window, |workspace, window, cx| {
                if crate::application::update::sealed(cx) {
                    window.focus(&workspace.seal_focus, cx);
                } else if let Some(prior) = workspace.seal_return.take() {
                    match prior {
                        Some(handle) => window.focus(&handle, cx),
                        None => workspace.focus_active(window, cx),
                    }
                } else {
                    let kept = workspace
                        .toasts
                        .update(cx, |toasts, cx| toasts.keep_focus(window, cx));
                    if !kept {
                        workspace.focus_active(window, cx);
                    }
                }
                // GPUI draws no frame for a focus moved here.
                cx.defer_in(window, |_, _, cx| cx.notify());
            }),
            drawn_focus: (None, false),
        };
        Settings::remember_placement(&workspace.placement, cx);
        for seed in seeds {
            let has_document = seed.tab.shared.is_some() || seed.tab.path.is_some();
            if let Some(notice) = &seed.notice {
                let retry = seed
                    .tab
                    .lost_work
                    .as_ref()
                    .filter(|_| has_document)
                    .map(|w| w.directory.clone());
                workspace.push_notices([(notice.clone(), None)], true, retry, cx);
                // Lost work with no file to show as last saved (#1609): only the notice comes back.
                if !has_document {
                    continue;
                }
            }
            let id = workspace.add(seed, restored, window, cx);
            if restored && has_document {
                let viewer = workspace.tabs[&id].read(cx);
                if viewer.is_cold() || viewer.silent().is_some() {
                    session::restored_tab(&id, viewer.is_cold(), cx);
                } else {
                    workspace.restoring.insert(id);
                }
            }
        }
        // A restored pane whose tabs could not come back keeps a blank tab of its own.
        for pane in workspace.model.panes.clone() {
            for tab in &pane.tabs {
                if !workspace.tabs.contains_key(tab) {
                    workspace.model.remove(tab);
                }
            }
        }
        for pane in workspace.model.panes.clone() {
            if pane.tabs.is_empty() {
                workspace.add(
                    Seed {
                        pane: Some(pane.id.clone()),
                        ..Seed::blank()
                    },
                    false,
                    window,
                    cx,
                );
            }
        }
        if workspace.model.tabs().is_empty() {
            workspace.add(Seed::blank(), false, window, cx);
        }
        if restored {
            workspace.reconcile_tab_lifecycle(cx);
        }
        workspace.focus_active(window, cx);
        workspace.sync_chrome(window, cx);
        session::set_front(window.window_handle(), cx);
        workspace.sync_menus(window, cx);
        cx.defer(shell::menus);
        workspace
    }

    /// Brings the Combine page to the front: the active one, else the one with files, else another open one, else
    /// one in the active tab if that shows no document, in an empty tab or in a new one. Returns its tab.
    /// `idle` is for files from outside: it passes over a page that is making a PDF, as its list is closed, and
    /// over Settings and the Task Manager.
    pub(super) fn show_combine_page(
        &mut self,
        idle: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let tabs = self.model.tabs();
        let active = self.model.active_tab().cloned();
        let find = |tabs: &[String], fits: fn(&Viewer) -> bool| {
            let mut tabs = tabs.iter();
            let tab = tabs.find(|tab| {
                let viewer = self.tabs[*tab].read(cx);
                fits(viewer) && !(idle && viewer.combine_running())
            });
            tab.cloned()
        };
        let open = find(active.as_slice(), |viewer| {
            viewer.is_combine_page() || viewer.has_combine_list()
        })
        .or_else(|| find(&tabs, Viewer::has_combine_list))
        .or_else(|| find(&tabs, Viewer::is_combine_page));
        let vacant = |tab: &String| {
            self.interactive_viewer(tab)
                .is_some_and(|viewer| viewer.read(cx).vacant())
        };
        let takes_page = |tab: &String| {
            let viewer = self.interactive_viewer(tab);
            !idle && viewer.is_some_and(|viewer| viewer.read(cx).takes_page())
        };
        let tab = open
            .or_else(|| active.filter(|tab| vacant(tab) || takes_page(tab)))
            .or_else(|| tabs.into_iter().find(vacant))
            .unwrap_or_else(|| self.add(Seed::blank(), false, window, cx));
        self.activate(&tab, window, cx);
        let viewer = self.tabs.get(&tab)?;
        viewer.update(cx, |viewer, cx| viewer.open_combine_page(window, cx));
        Some(tab)
    }

    /// The Combine list in `tab` while it takes files.
    pub(super) fn combine_list(&self, tab: &str, cx: &App) -> Option<&Entity<Viewer>> {
        self.tabs.get(tab).filter(|viewer| {
            let viewer = viewer.read(cx);
            viewer.is_combine_page() && !viewer.combine_running()
        })
    }

    fn open_tab(
        &mut self,
        seed: Seed,
        closed: Option<session::ClosedTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((source, viewer)) = self.pane_viewer(seed.pane.as_deref())
            && (viewer.read(cx).has_last_complete_frame() || !self.opening.is_empty())
        {
            let id = self.create_tab(seed.tab, window, cx);
            session::call_off_close(Some(window), cx);
            self.opening
                .push_back(Opening::new(id, Some(source), closed, cx));
            self.schedule_checkpoint(cx);
        } else {
            let id = self.add(seed, false, window, cx);
            self.activate(&id, window, cx);
        }
    }

    #[cfg(test)]
    pub(super) fn opening_for_test(&self) -> &Entity<Viewer> {
        &self.tabs[&self.opening[0].id]
    }

    fn create_tab(
        &mut self,
        mut tab: TabSeed,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let id = tab.tab_id.get_or_insert_with(|| new_id("tab")).clone();
        tab.sides = self.sides.clone();
        let options = self.options.clone();
        let viewer = cx.new(|cx| Viewer::tab(options, tab, window, cx));
        let events = cx.subscribe_in(&viewer, window, {
            let id = id.clone();
            move |workspace, _, event: &TabEvent, window, cx| {
                workspace.on_tab_event(&id, event, window, cx)
            }
        });
        let mut had_modal = viewer.read(cx).modal_open(cx);
        let changes = cx.observe_in(&viewer, window, {
            let id = id.clone();
            move |workspace, viewer, window, cx| {
                if workspace.opening.front().is_some_and(|o| o.id == id) {
                    cx.notify();
                }
                workspace.check_kept_notice(&id, cx);
                workspace.check_missing_pages(&id, cx);
                workspace.sync_toasts(window, cx);
                let modal_open = viewer.read(cx).modal_open(cx);
                if had_modal && !modal_open {
                    cx.defer(crate::default_app::maybe_show_offer);
                }
                had_modal = modal_open;
                if workspace
                    .model
                    .active_tab()
                    .is_some_and(|active| *active == id)
                {
                    workspace.sync_menus(window, cx);
                }
                workspace.schedule_checkpoint(cx);
            }
        });
        self.subscriptions.insert(id.clone(), vec![events, changes]);
        self.tabs.insert(id.clone(), viewer);
        self.check_kept_notice(&id, cx);
        self.check_missing_pages(&id, cx);
        id
    }

    /// Adds a tab. `placed`: the model already names it (a restored graph).
    fn add(
        &mut self,
        seed: Seed,
        placed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let pane = seed.pane;
        let id = self.create_tab(seed.tab, window, cx);
        if !placed || self.model.pane_of(&id).is_none() {
            self.model.insert(id.clone(), pane.as_deref(), true);
        }
        self.record_activation(&id, cx);
        self.sync_chrome(window, cx);
        self.sync_context(cx);
        self.sync_menus(window, cx);
        self.reconcile_tab_lifecycle(cx);
        self.schedule_checkpoint(cx);
        id
    }

    fn sync_chrome(&self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active_viewer();
        // A moving tab exists twice under one id until its destination answers. If only one copy
        // shared the note, the two would contradict each other without end. The snapshot
        // carries the note. A closed tab's note was dealt with when it closed.
        let left = self.chrome.viewer(cx).filter(|left| Some(left) != active);
        let left = left.and_then(|left| self.tabs.iter().find(|(_, viewer)| **viewer == left));
        if let Some((tab, left)) = left
            && !self.moving(tab)
        {
            left.update(cx, |viewer, cx| viewer.share_open_note(window, cx));
        }
        self.bind_chrome(window, cx);
    }

    /// Shows the active view's tools without treating the last one as left by the reader.
    fn bind_chrome(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.chrome.bind(self.active_viewer().cloned(), window, cx);
    }

    #[cfg(test)]
    pub(super) fn chrome(&self) -> &SharedChrome {
        &self.chrome
    }

    fn record_activation(&mut self, tab: &str, cx: &Context<Self>) {
        crate::app_log::interaction(|| crate::app_log::Event::Activated {
            window: cx.entity_id().as_u64(),
            view: self
                .active_viewer()
                .map(|viewer| viewer.entity_id().as_u64()),
        });
        self.activation_order.retain(|id| id != tab);
        self.activation_order.insert(0, tab.to_owned());
    }

    /// Applies the W22 inactive tab memory policy (`tabMemoryPolicy`): resumes
    /// visible (`Hot`) cold tabs and releases unprotected background (`Cold`)
    /// tabs beyond the tier's warm-viewer budget.
    fn reconcile_tab_lifecycle(&mut self, cx: &mut Context<Self>) {
        cx.defer(|cx| {
            let _ = session::maybe_release_on_low_available(cx);
        });
        let policy = cx.global::<Settings>().active.tab_memory_policy;
        let tier = pool_tier(cx);
        let visible: std::collections::HashSet<&str> = self
            .model
            .panes
            .iter()
            .filter_map(|pane| pane.active.as_deref())
            .chain(self.opening.iter().map(|o| o.id.as_str()))
            .collect();
        let visibility_updates: Vec<(Entity<Viewer>, bool)> = self
            .tabs
            .iter()
            .map(|(id, viewer)| (viewer.clone(), visible.contains(id.as_str())))
            .collect();
        let shown_readers: Vec<_> = (visibility_updates.iter().filter(|(_, shown)| *shown))
            .filter_map(|(viewer, _)| viewer.read(cx).reader_key())
            .collect();
        for (viewer, shown) in visibility_updates {
            viewer.update(cx, |v, cx| {
                if v.reconcile_visibility(shown, cx) {
                    let key = v.reader_key();
                    v.release_later(key.is_some_and(|key| !shown_readers.contains(&key)), cx);
                }
                v.sync_rest_watch(cx);
                v.commit_open_if_ready(cx);
            });
        }
        let inputs: Vec<TabLifecycleInput<'_>> = self
            .tabs
            .iter()
            .map(|(id, viewer)| {
                let v = viewer.read(cx);
                TabLifecycleInput {
                    id: id.as_str(),
                    visible: visible.contains(id.as_str()),
                    has_document: v.has_document_or_cold(),
                    protected: self.moving(id)
                        || self.restoring.contains(id)
                        || v.is_eviction_protected(cx),
                }
            })
            .collect();
        let states = resolve_tab_lifecycle(&inputs, &self.activation_order, tier, policy);
        for (id, temp) in states {
            let Some(viewer) = self.tabs.get(&id).cloned() else {
                continue;
            };
            match temp {
                TabTemperature::Hot => {
                    viewer.update(cx, |v, cx| {
                        v.resume_if_cold(cx);
                    });
                }
                TabTemperature::Cold => {
                    viewer.update(cx, |v, cx| {
                        v.release_cold(cx);
                    });
                }
                TabTemperature::Warm => {
                    let area = (self.model.pane_of(&id))
                        .and_then(|pane| self.tabs.get(pane.active.as_ref()?))
                        .and_then(|shown| shown.read(cx).drawn_area());
                    if let Some((bounds, scale)) = area {
                        viewer.update(cx, |v, cx| v.draw_behind(bounds, scale, cx));
                    }
                }
            }
        }
    }

    pub(super) fn moving(&self, tab: &str) -> bool {
        self.outgoing.contains_key(tab) || self.incoming.contains_key(tab)
    }

    // The snapshot already carries the draft. Neither temporary copy can take
    // input until the destination's checkpoint decides which one survives.
    fn interactive_viewer(&self, tab: &str) -> Option<&Entity<Viewer>> {
        self.tabs.get(tab).filter(|_| !self.moving(tab))
    }

    pub(crate) fn active_viewer(&self) -> Option<&Entity<Viewer>> {
        self.interactive_viewer(self.model.active_tab()?)
    }

    /// M23, read-only: the active tab, then each tab in pane order with its
    /// pane, whether it is that pane's shown tab, and its view.
    pub fn agent_tabs(&self) -> AgentTabs<'_> {
        let tabs = self
            .model
            .panes
            .iter()
            .flat_map(|pane| {
                pane.tabs.iter().filter_map(move |tab| {
                    let viewer = self.tabs.get(tab)?;
                    Some((tab, &pane.id, pane.active.as_ref() == Some(tab), viewer))
                })
            })
            .collect();
        (self.model.active_tab(), tabs)
    }

    /// Includes tabs still preparing their first frame before joining the tab strip.
    pub(crate) fn owned_tabs(&self) -> impl Iterator<Item = (&String, &Entity<Viewer>)> {
        self.tabs.iter()
    }

    pub(super) fn tab_viewer(&self, tab: &str) -> Option<&Entity<Viewer>> {
        self.tabs.get(tab)
    }

    /// M23: brings a tab to the front as clicking it would.
    pub fn activate_tab(&mut self, tab: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.tabs.contains_key(tab) {
            return false;
        }
        self.activate(tab, window, cx);
        true
    }

    /// Draws once more after a frame with a new focus. Its focus listeners run at the end of that
    /// draw, when GPUI drops their request for the next frame.
    fn redraw_after_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = window.focused(cx).map(|focus| focus.downgrade());
        let now = (focused, window.is_window_active());
        if self.drawn_focus != now {
            self.drawn_focus = now;
            cx.defer_in(window, |_, _, cx| cx.notify());
        }
    }

    fn focus_active(&self, window: &mut Window, cx: &mut App) {
        if let Some(viewer) = self.active_viewer() {
            let focus = viewer.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        } else {
            window.blur(cx);
        }
    }

    fn switching(&self) -> Option<&String> {
        self.opening
            .front()
            .filter(|o| o.source.is_none())
            .map(|o| &o.id)
    }

    fn chosen_tab(&self) -> Option<&String> {
        self.switching().or_else(|| self.model.active_tab())
    }

    fn placed_tabs(&self) -> usize {
        self.model.panes.iter().map(|p| p.tabs.len()).sum()
    }

    pub(super) fn activate(&mut self, tab: &str, window: &mut Window, cx: &mut Context<Self>) {
        // A new tab is already the active one here, so compare with the tab that asks.
        let asks = |viewer: &Entity<Viewer>| viewer.read(cx).deciding_close().is_some();
        if !self.tabs.get(tab).is_some_and(asks) {
            session::call_off_close(Some(window), cx);
        }
        if self.model.active_tab().map(String::as_str) != Some(tab)
            && let Some(prev) = self.active_viewer().cloned()
        {
            prev.update(cx, |viewer, cx| {
                viewer.leave_toolbar_transients(window, cx);
            });
        }
        self.opening.pop_front_if(|o| o.source.is_none());
        if self
            .model
            .pane_of(tab)
            .and_then(|p| p.active.as_deref())
            .is_some_and(|active| {
                active != tab && self.tabs[active].read(cx).shows_something_whole()
            })
            && !self.prepare_opening(tab, None, window, cx)
        {
            self.opening
                .push_front(Opening::new(tab.into(), None, None, cx));
            if let Some(handle) = self.tab_focuses.get(tab) {
                window.focus(handle, cx);
            }
            self.sync_context(cx);
            self.reconcile_tab_lifecycle(cx);
            cx.notify();
            return;
        }
        self.show_tab(tab, window, cx);
    }

    /// Asks for the first view of a tab behind the one that is shown, and says whether it can come
    /// to the front. A new file opens beside the tab `source`; any other is in the strip already.
    fn prepare_opening(
        &self,
        tab: &str,
        source: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let pane = (self.model.pane_of(source.unwrap_or(tab))).map(|pane| pane.id.as_str());
        let (Some(viewer), Some((_, shown))) = (self.tabs.get(tab), self.pane_viewer(pane)) else {
            return true;
        };
        let shown = shown.read(cx);
        let mut pane = shown.pane();
        if self.sides.sidebar_open() && !shown.sidebar_shown(cx) {
            // The page in front takes the whole window; the document will stand beside the sidebar.
            pane.width -= shown.sidebar_place(pane, 1, window, cx).taken(window);
        }
        viewer.update(cx, |viewer, cx| {
            viewer.prepare_opening_tab(pane, window, cx)
                || source.is_none() && viewer.retry_delayed()
        })
    }

    fn show_tab(&mut self, tab: &str, window: &mut Window, cx: &mut Context<Self>) {
        let leaving_settings = self.model.active_tab().map(String::as_str) != Some(tab)
            && self
                .active_viewer()
                .is_some_and(|v| v.read(cx).is_settings_page());
        self.model.activate(tab);
        if leaving_settings {
            crate::assistant::runtime::recheck_on_return(cx);
        }
        // Choosing the shown tab again also brings it back into view.
        if let Some(pane) = self.model.pane_of(tab) {
            self.tab_shown.get_mut().remove(&pane.id);
        }
        self.record_activation(tab, cx);
        self.focus_active(window, cx);
        self.sync_chrome(window, cx);
        self.sync_context(cx);
        self.sync_menus(window, cx);
        self.reconcile_tab_lifecycle(cx);
        self.schedule_checkpoint(cx);
        cx.notify();
    }

    /// Scrolls the shown tab into view when it is chosen and when its layout changes: the strip
    /// has a new width, or its tabs do. Scrolling the strip by hand changes neither. The strip
    /// scrolls in the frame being built.
    fn follow_shown_tab(&self, pane: &Pane, place: TabPlace, cx: &App) {
        let Some(scroll) = self.tab_scrolls.get(&pane.id) else {
            return;
        };
        let shown = pane.tabs.iter().position(|id| *id == place.shown);
        let mut places = self.tab_shown.borrow_mut();
        if cx.has_active_drag() || places.get(&pane.id) == Some(&place) {
            return;
        }
        if let Some(index) = shown {
            scroll.scroll_to_item(index);
            places.insert(pane.id.clone(), place);
        }
    }

    /// Maximum pointer travel (logical px) between middle-button press and release
    /// that still counts as a middle-click rather than a middle-drag.
    const MIDDLE_CLICK_DRAG_LIMIT: f32 = 8.0;

    fn take_middle_click(&mut self, tab: &str, release: Point<Pixels>) -> bool {
        let Some((pressed_tab, origin)) = self.middle_press.take() else {
            return false;
        };
        if pressed_tab != tab {
            return false;
        }
        let dx = f32::from(release.x - origin.x);
        let dy = f32::from(release.y - origin.y);
        dx * dx + dy * dy <= Self::MIDDLE_CLICK_DRAG_LIMIT * Self::MIDDLE_CLICK_DRAG_LIMIT
    }

    fn move_tab_focus(
        &mut self,
        from_tab: &str,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pane) = self.model.pane_of(from_tab) else {
            return false;
        };
        let len = pane.tabs.len();
        let Some(index) = pane.tabs.iter().position(|id| id == from_tab) else {
            return false;
        };
        let target_index = match key {
            "left" | "up" if len > 1 => (index + len - 1) % len,
            "right" | "down" if len > 1 => (index + 1) % len,
            "home" if index != 0 => 0,
            "end" if index + 1 < len => len - 1,
            _ => return false,
        };
        let target_tab = pane.tabs[target_index].clone();
        if let Some(scroll) = self.tab_scrolls.get(&pane.id) {
            scroll.scroll_to_item(target_index);
        }
        let handle = self
            .tab_focuses
            .entry(target_tab)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        window.focus(&handle, cx);
        cx.notify();
        true
    }

    #[cfg(test)]
    pub(super) fn focus_tab_for_test(
        &mut self,
        tab: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let handle = self
            .tab_focuses
            .entry(tab.to_owned())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        window.focus(&handle, cx);
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn set_frame_for_test(&mut self, frame: Frame, cx: &mut Context<Self>) {
        self.frame = frame;
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn tab_scroll_offset_for_test(&self, pane: &str) -> Option<(Pixels, Pixels)> {
        let scroll = self.tab_scrolls.get(pane)?;
        Some((scroll.offset().x, scroll.max_offset().x))
    }

    #[cfg(test)]
    pub(super) fn shortened_tab_for_test(&self, tab: &str) -> bool {
        self.shortened_tabs.borrow().contains(tab)
    }

    #[cfg(test)]
    pub(super) fn notice_texts_for_test(&self) -> Vec<String> {
        self.notices.iter().map(|n| n.text.clone()).collect()
    }

    /// Opens `tab`'s menu on its pane's shown view, at the pointer `at`, else under the tab (Shift+F10).
    /// Nothing changes until a command is chosen.
    pub(super) fn tab_menu(
        &mut self,
        tab: &str,
        at: Option<gpui::Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.model.pane_of(tab) else {
            return;
        };
        let Some(surface) = self.active_viewer().cloned() else {
            return;
        };
        let me = window.window_handle().window_id();
        let context = tab_menu::Context {
            index: pane.tabs.iter().position(|t| t == tab).unwrap_or_default(),
            pane_tabs: pane.tabs.len(),
            window_tabs: self.placed_tabs(),
            moving: !self.outgoing.is_empty() || !self.incoming.is_empty(),
            can_split: self.model.can_split_pane(&pane.id),
            has_file: self.tabs[tab].read(cx).file(cx).is_some(),
            others: session::workspaces(cx)
                .into_iter()
                .filter(|other| other.window_id() != me)
                .filter_map(|other| Some((other, other.read(cx).ok()?.title().to_owned())))
                .collect(),
        };
        let settings = cx.global::<Settings>();
        let (commands, rows): (Vec<_>, Vec<_>) =
            tab_menu::commands(&context, &settings.active.strings)
                .into_iter()
                .map(|(command, label, disabled)| {
                    let row = ChoiceRow {
                        label,
                        disabled: disabled
                            || (command == TabCommand::ReopenClosedTab
                                && !session::has_closed_tabs(cx)),
                        icon: command.icon(),
                        section: command.section(),
                    };
                    (command, row)
                })
                .unzip();
        let mut title = self.tabs[tab].read(cx).shown_title(cx);
        if title.is_empty() {
            title = settings.active.strings.text("emptyState.start").to_owned();
        }
        let labels: Vec<_> = rows.iter().map(|row| row.label.clone()).collect();
        session::log(json!({"event": "tab-menu", "tab": tab, "rows": labels}), cx);
        let anchor = match (at, self.tab_bounds.get(tab)) {
            (Some(point), _) => ui::MenuAnchor::Point(point),
            (None, Some(bounds)) => ui::MenuAnchor::Below(*bounds),
            (None, None) => ui::MenuAnchor::Point(gpui::point(px(0.), px(ui::chrome::ROW))),
        };
        if surface.update(cx, |viewer, cx| {
            viewer.show_choices(title, rows, anchor, window, cx)
        }) {
            self.tab_menu = Some(OpenTabMenu {
                tab: tab.to_owned(),
                surface: surface.entity_id(),
                commands,
            });
        }
    }

    /// A tab menu names its own target even while another tab is on screen.
    fn run_tab_command(
        &mut self,
        tab: &str,
        command: TabCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use TabCommand::*;
        if !self.tabs.contains_key(tab) || crate::application::update::sealed(cx) {
            return;
        }
        if !matches!(command, Close | MoveToNewWindow | MoveToWindow(_))
            && self.model.active_tab().is_none_or(|id| id != tab)
        {
            self.activate(tab, window, cx);
            // Only these commands need a live document in front.
            if matches!(command, SplitRight | SplitDown | CopyPath)
                && let Some(opening) = self.opening.front_mut().filter(|o| o.id == tab)
            {
                opening.command = Some(command);
                return;
            }
        }
        match command {
            NewTab => self.run_guarded(Action::NewTab, window, cx),
            ReopenClosedTab => self.run_guarded(Action::ReopenClosedTab, window, cx),
            Close => self.close_tab(tab, window, cx),
            CloseOthers | CloseToRight => {
                self.close_relative_tabs(tab, command == CloseOthers, window, cx)
            }
            SplitRight => self.split_linked_or_blank(Direction::Right, window, cx),
            SplitDown => self.split_linked_or_blank(Direction::Down, window, cx),
            RevealInFolder => self.reveal_in_folder(tab, cx),
            CopyPath => self.dispatch_viewer_action(Action::CopyPath, Origin::Platform, window, cx),
            MoveToNewWindow => self.transfer(tab, Target::NewWindow, window, cx),
            MoveToWindow(handle) => self.transfer(tab, Target::Window(handle), window, cx),
        }
        session::log(
            json!({"event": "tab-command", "tab": tab, "command": format!("{command:?}")}),
            cx,
        );
    }

    fn split_linked_or_blank(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let linked = self
            .active_viewer()
            .is_some_and(|viewer| viewer.read(cx).shared().is_some());
        let action = match (direction, linked) {
            (Direction::Right, true) => Action::SplitRight,
            (Direction::Right, false) => Action::NewPaneRight,
            (Direction::Down, true) => Action::SplitDown,
            (Direction::Down, false) => Action::NewPaneDown,
            _ => return,
        };
        self.run_guarded(action, window, cx);
    }

    fn reveal_in_folder(&self, tab: &str, cx: &mut App) {
        if let Some(path) = self.tabs.get(tab).and_then(|v| v.read(cx).file(cx)) {
            let _ = crate::shell::reveal::reveal_in_folder(&path, cx);
        }
    }

    fn move_active_tab_to_window(
        &mut self,
        window_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = session::workspaces(cx)
            .into_iter()
            .find(|h| h.window_id().as_u64() == window_id);
        if let (Some(target), Some(tab)) = (target, self.chosen_tab().cloned()) {
            self.transfer(&tab, Target::Window(target), window, cx);
        }
    }

    fn close_relative_tabs(
        &mut self,
        tab: &str,
        others: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_tabs = self
            .model
            .pane_of(tab)
            .map(|pane| pane.tabs.clone())
            .unwrap_or_default();
        let Some(index) = pane_tabs.iter().position(|t| t == tab) else {
            return;
        };
        let closing: VecDeque<String> = pane_tabs
            .into_iter()
            .enumerate()
            .filter(|(i, _)| if others { *i != index } else { *i > index })
            .map(|(_, t)| t)
            .collect();
        self.closing_tabs = closing;
        self.close_next(window, cx);
    }

    /// Closes the remaining tabs of Close Others or Close Tabs to the Right. An unsaved one comes to
    /// the front to ask and stays first in the list; the rest wait for its answer.
    fn close_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(tab) = self.closing_tabs.front().cloned() {
            if self.try_close_tab(&tab, &Confirmations::default(), window, cx) == Decision::Prompted
            {
                return;
            }
            self.closing_tabs.pop_front();
        }
    }

    /// The question in `tab` is settled, whatever the answer: go on with the tabs waiting for it.
    fn close_answered(&mut self, tab: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .closing_tabs
            .front()
            .is_some_and(|asking| asking == tab)
        {
            self.closing_tabs.pop_front();
            self.close_next(window, cx);
        }
    }

    /// The name the platform and the Window menu give this window (W20).
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Handles Windows/Linux keyboard access to the `≡` application menu:
    /// plain `F10` or bare `Alt` tap toggles the menu, and `Alt+<letter>`
    /// opens the matching top-level menu section. Returns `true` if handled.
    pub(crate) fn handle_menu_key(
        &mut self,
        stroke: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(viewer) = self.active_viewer().cloned() else {
            return false;
        };
        if viewer.read(cx).dialog_kind().is_some() {
            return false;
        }
        let anchor = if self.frame.drawn(window) {
            self.window_menu_bounds.get()
        } else {
            Bounds::default()
        };
        let m = stroke.modifiers;
        let plain = !m.control && !m.platform && !m.alt && !m.shift && !m.function;
        // Coming back with Alt+Tab ends in a lone "alt" too, before the window counts as active.
        let tapped_alt = stroke.key == "alt" && window.is_window_active();
        if plain && (stroke.key == "f10" || tapped_alt) {
            viewer.update(cx, |viewer, cx| {
                viewer.toggle_app_menu_from(anchor, window, cx);
            });
            return true;
        }
        if m.alt && !m.control && !m.platform && !m.shift && !m.function {
            let mut chars = stroke.key.chars();
            if let (Some(ch), None) = (chars.next(), chars.next())
                && ch.is_alphabetic()
            {
                return viewer.update(cx, |viewer, cx| {
                    viewer.open_app_menu_section_by_key(ch, anchor, window, cx)
                });
            }
        }
        false
    }

    /// The title row's ends on a drawn frame: the `≡` window menu button at
    /// the start, and the caption buttons at the end, over the strips.
    fn caption_overlays(
        &self,
        theme: Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if !self.frame.drawn(window) {
            return Vec::new();
        }
        let strings = &cx.global::<Settings>().active.strings;
        let labels = chrome::Labels {
            minimize: strings.text("menu.minimizeWindow").to_owned(),
            maximize: strings.text("menu.maximizeWindow").to_owned(),
            restore: strings.text("menu.restoreWindow").to_owned(),
            close: strings.text("common.close").to_owned(),
            menu: strings.text("toolbar.appMenu").to_owned(),
        };
        let workspace = cx.weak_entity();
        let menu = chrome::window_menu_button(
            theme,
            &labels,
            self.window_menu_bounds.clone(),
            {
                let workspace = workspace.clone();
                move |cx| {
                    workspace
                        .upgrade()
                        .and_then(|workspace| workspace.read(cx).active_viewer().cloned())
                        .is_some_and(|viewer| viewer.read(cx).menu_opened_by("window-menu", cx))
                }
            },
            move |button, window, cx| {
                let _ = workspace.update(cx, |workspace, cx| {
                    if let Some(viewer) = workspace.active_viewer().cloned() {
                        viewer.update(cx, |viewer, cx| viewer.app_menu_from(button, window, cx));
                    }
                });
            },
        );
        let workspace = cx.weak_entity();
        // The caption Close runs the same handshake as the window manager's.
        let close = move |window: &mut Window, cx: &mut App| {
            let closes = workspace
                .update(cx, |workspace, cx| workspace.try_close(window, cx))
                .unwrap_or(true);
            if closes {
                window.remove_window();
            }
        };
        let captions = chrome::caption_controls(theme, &labels, close, window);
        let mut overlays: Vec<AnyElement> = Vec::new();
        if let Some(menu) = menu {
            overlays.push(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .child(menu)
                    .into_any_element(),
            );
        }
        if let Some(captions) = captions {
            overlays.push(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .flex()
                    .items_center()
                    .h(px(chrome::ROW))
                    .child(captions)
                    .into_any_element(),
            );
        }
        overlays
    }

    fn sync_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self
            .model
            .active_tab()
            .and_then(|tab| self.tabs.get(tab))
            .map(|viewer| viewer.read(cx).shown_title(cx))
            .unwrap_or_default();
        let title = window_title(&name);
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
            // The other windows' Window menus name this one.
            cx.defer(shell::menus);
        }
    }

    pub(super) fn menu_snapshot(&self) -> MenuSnapshot {
        self.menu_snapshot
    }

    fn sync_menus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (focus, scan_undo, scan_redo) = self
            .active_viewer()
            .map(|viewer| viewer.read(cx).menu_focus(window, cx))
            .unwrap_or_default();
        let password_can_paste = self
            .active_viewer()
            .is_some_and(|viewer| viewer.read(cx).password_can_paste());
        let text_edit = if self.frame_rendered {
            field::focused_edit_state(window, cx).or_else(|| {
                password_can_paste.then_some(field::EditState {
                    can_cut: false,
                    can_copy: false,
                    can_paste: true,
                    ..Default::default()
                })
            })
        } else {
            let entity = cx.entity();
            window.on_next_frame(move |_, cx| {
                entity.update(cx, |workspace, _| workspace.frame_rendered = true);
            });
            None
        };
        let next = MenuSnapshot {
            focus,
            text_edit,
            scan_undo,
            scan_redo,
        };
        if self.menu_snapshot != next {
            self.menu_snapshot = next;
            let is_front = window.is_window_active()
                || session::front(cx)
                    .is_some_and(|front| front.window_id() == window.window_handle().window_id());
            if is_front {
                cx.defer(shell::menus);
            }
        }
    }

    /// The panes on screen: the active one alone in fullscreen, the maximized
    /// one, else the whole layout.
    fn shown_layout(&self, window: &Window) -> Node {
        if shell::fullscreen(window) {
            return Node::leaf(&self.model.active_pane);
        }
        match &self.maximized_pane {
            Some(pane) => Node::leaf(pane),
            None => self.model.layout.clone(),
        }
    }

    fn reconcile_maximized_pane(&mut self) {
        if self.model.panes.len() <= 1
            || self
                .maximized_pane
                .as_deref()
                .is_some_and(|pane| pane != self.model.active_pane)
        {
            self.maximized_pane = None;
        }
    }

    /// What the tab views need to know of the window for their command states.
    fn sync_context(&mut self, cx: &mut Context<Self>) {
        self.reconcile_maximized_pane();
        let context = WorkspaceContext {
            switching: self.switching().is_some(),
            tabs: self.placed_tabs(),
            can_split: self.model.can_split(),
            is_split: self.model.panes.len() > 1,
            split_menu_open: self.split_menu.read(cx).is_open(),
            moving: !self.outgoing.is_empty() || !self.incoming.is_empty(),
            can_maximize_pane: self.model.panes.len() > 1,
            pane_maximized: self.maximized_pane.is_some(),
        };
        for viewer in self.tabs.values() {
            viewer.update(cx, |viewer, cx| {
                if viewer.set_context(context) {
                    cx.notify();
                }
            });
        }
    }

    pub(crate) fn dispatch_viewer_action(
        &mut self,
        action: Action,
        source: Origin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if crate::application::update::sealed(cx) {
            return;
        }
        if action == Action::Close
            && self.switching().is_some()
            && let Some(tab) = self.chosen_tab().cloned()
        {
            self.close_tab(&tab, window, cx);
            return;
        }
        if let Some(viewer) = self.active_viewer().cloned() {
            viewer.update(cx, |viewer, cx| {
                viewer.run_action(action, source, window, cx)
            });
        }
    }

    /// Before the system ends the app: what stands in an open field of any tab becomes an edit or a setting.
    pub(super) fn keep_typed_values(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let viewers: Vec<_> = self.tabs.values().cloned().collect();
        for viewer in viewers {
            viewer.update(cx, |viewer, cx| viewer.keep_typed_values(window, cx));
        }
    }

    pub(crate) fn open_save_log_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(viewer) = self.active_viewer().cloned() {
            viewer.update(cx, |viewer, cx| viewer.open_save_log_dialog(window, cx));
        }
    }

    #[cfg(test)]
    pub(super) fn show_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            Action::Reader(crate::shell::catalog::Command::Settings),
            window,
            cx,
        );
        if let Some(viewer) = self.active_viewer().cloned() {
            viewer.update(cx, |viewer, cx| viewer.show_about(window, cx));
        }
    }

    /// Opens About and Acknowledgements, whose Back button leads to what is in front now.
    pub(super) fn show_acknowledgements(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.active_viewer().cloned();
        let before_tab = self.model.active_tab().cloned();
        if let Some(viewer) = &before
            && viewer.read(cx).about_shown()
        {
            return;
        }
        let in_settings = before
            .as_ref()
            .is_some_and(|viewer| viewer.read(cx).is_settings_page());
        let tabs = self.tabs.len();
        self.run(
            Action::Reader(crate::shell::catalog::Command::Settings),
            window,
            cx,
        );
        let Some(viewer) = self.active_viewer().cloned() else {
            return;
        };
        let from = match before {
            Some(before) if before != viewer => AboutFrom::Tab {
                tab: before_tab.unwrap_or_default(),
                viewer: before.downgrade(),
                opened: self.tabs.len() > tabs,
            },
            _ if in_settings => AboutFrom::Settings,
            _ => AboutFrom::Start,
        };
        viewer.update(cx, |viewer, cx| viewer.show_acknowledgements(from, cx));
    }

    pub(super) fn show_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            Action::Reader(crate::shell::catalog::Command::Settings),
            window,
            cx,
        );
        if let Some(viewer) = self.active_viewer().cloned() {
            viewer.update(cx, |viewer, cx| viewer.show_shortcuts(window, cx));
        }
    }

    pub(crate) fn show_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            Action::Reader(crate::shell::catalog::Command::Settings),
            window,
            cx,
        );
        if let Some(viewer) = self.active_viewer().cloned() {
            viewer.update(cx, |viewer, cx| viewer.show_updates(window, cx));
        }
    }

    pub(crate) fn show_assistant_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            Action::Reader(crate::shell::catalog::Command::Settings),
            window,
            cx,
        );
        if let Some(viewer) = self.active_viewer().cloned() {
            viewer.update(cx, |viewer, cx| viewer.show_assistant_settings(window, cx));
        }
    }

    fn run_guarded(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if crate::application::update::sealed(cx) {
            return;
        }
        if self
            .active_viewer()
            .is_some_and(|viewer| !viewer.read(cx).accepts_workspace_action(action, window, cx))
        {
            return;
        }
        self.run(action, window, cx);
    }

    pub(super) fn add_notices(&mut self, notices: Vec<String>, cx: &mut Context<Self>) {
        let plain = notices.into_iter().map(|text| (text, None));
        self.push_notices(plain, false, None, cx);
    }

    pub(super) fn add_error_notice(
        &mut self,
        text: String,
        detail: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.add_error_notice_with(text, detail, false, cx);
    }

    pub(super) fn add_external_notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.add_error_notice_with(text, None, true, cx);
    }

    fn add_error_notice_with(
        &mut self,
        text: String,
        detail: Option<String>,
        wait_for_active_window: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.notices.iter().any(|existing| existing.text == text) {
            let id = self.next_notice_id;
            self.next_notice_id += 1;
            let notice = WindowNotice {
                id,
                text,
                detail,
                ..Default::default()
            };
            self.push_window_notice_toast(&notice, wait_for_active_window, cx);
            self.notices.push(notice);
        }
        cx.notify();
    }

    pub(super) fn add_scan_failure_notice(
        &mut self,
        failure_id: u64,
        text: String,
        detail: String,
        cx: &mut Context<Self>,
    ) {
        if self
            .notices
            .iter()
            .any(|notice| notice.scan_failure == Some(failure_id))
        {
            return;
        }
        let id = self.next_notice_id;
        self.next_notice_id += 1;
        let notice = WindowNotice {
            id,
            text,
            detail: Some(detail),
            scan_failure: Some(failure_id),
            ..Default::default()
        };
        self.push_window_notice_toast(&notice, false, cx);
        self.notices.push(notice);
        cx.notify();
    }

    pub(super) fn add_persistent_notices(&mut self, notices: Vec<String>, cx: &mut Context<Self>) {
        self.push_notices(notices.into_iter().map(|text| (text, None)), true, None, cx);
    }

    pub(super) fn push_notices(
        &mut self,
        notices: impl IntoIterator<Item = (String, Option<crate::output::ExportReceipt>)>,
        persistent: bool,
        retry_work: Option<String>,
        cx: &mut Context<Self>,
    ) {
        for (text, export) in notices {
            if !self.notices.iter().any(|shown| {
                shown.text == text
                    && (retry_work.is_none() || shown.retry_work == retry_work)
                    && match &export {
                        Some(receipt) => shown.exports.iter().any(|r| r.same_receipts(receipt)),
                        None => shown.exports.is_empty(),
                    }
            }) {
                let id = self.next_notice_id;
                self.next_notice_id += 1;
                let notice = WindowNotice {
                    id,
                    text,
                    persistent,
                    retry_work: retry_work.clone(),
                    exports: export.into_iter().collect(),
                    ..Default::default()
                };
                self.push_window_notice_toast(&notice, false, cx);
                self.notices.push(notice);
            }
        }
        cx.notify();
    }

    fn push_losses(&mut self, id: &'static str, lost: &[FileLoss], cx: &mut Context<Self>) {
        if lost.is_empty() {
            return;
        }
        let message = losses_in_files(lost, &cx.global::<Settings>().active.strings);
        let item = if message.lines().count() > 5 {
            let summary = message.lines().take(5).collect::<Vec<_>>().join("\n");
            ui::ToastItem::new(id, ui::ToastTone::Warning, format!("{summary}\n…"))
                .details(message.clone())
                .copy_text(message)
                .lifetime(ui::ToastLifetime::Persistent)
        } else {
            ui::ToastItem::new(id, ui::ToastTone::Warning, message)
        };
        self.toasts.update(cx, |host, cx| host.push(item, cx));
    }

    pub(super) fn add_kept_notice(&mut self, kept: KeptOriginal, cx: &mut Context<Self>) {
        if let Some(profile) = session::profile(cx)
            && kept_notices::is_dismissed(&profile, &kept)
        {
            return;
        }
        let strings = &cx.global::<Settings>().active.strings;
        let text = kept_notices::format_notice(&kept, strings);
        if let Some(existing) = self.notices.iter_mut().find(|notice| {
            notice
                .kept_original
                .as_ref()
                .is_some_and(|shown| shown.original == kept.original && shown.kept == kept.kept)
        }) {
            let Some(shown) = existing.kept_original.as_ref() else {
                return;
            };
            if !kept.replaces(shown) {
                return;
            }
            if !kept.same_receipt(shown) {
                let old_id = existing.id;
                existing.id = self.next_notice_id;
                self.next_notice_id += 1;
                self.toasts.update(cx, |host, cx| {
                    host.remove(&format!("window-notice-{old_id}"), cx);
                });
            }
            existing.text = text;
            existing.persistent = true;
            existing.kept_original = Some(kept);
            let updated = existing.clone();
            self.push_window_notice_toast(&updated, false, cx);
        } else {
            let id = self.next_notice_id;
            self.next_notice_id += 1;
            let notice = WindowNotice {
                id,
                text,
                persistent: true,
                kept_original: Some(kept),
                ..Default::default()
            };
            self.push_window_notice_toast(&notice, false, cx);
            self.notices.push(notice);
        }
        session::log(json!({"event": "kept-original-notice-shown"}), cx);
        cx.notify();
    }

    /// Names a kept copy of unsaved changes. A later notice of the same copy replaces the shown one.
    pub(super) fn add_copy_notice(
        &mut self,
        key: &'static str,
        copy: CopyNotice,
        cx: &mut Context<Self>,
    ) {
        let text = left_out::notice(&cx.global::<Settings>().active.strings, key, copy.path());
        let shown = self
            .notices
            .iter()
            .position(|notice| notice.copy.as_ref().map(CopyNotice::path) == Some(copy.path()));
        let notice = WindowNotice {
            id: shown.map_or(self.next_notice_id, |index| self.notices[index].id),
            text,
            persistent: true,
            copy: Some(copy),
            ..Default::default()
        };
        self.push_window_notice_toast(&notice, false, cx);
        match shown {
            Some(index) => self.notices[index] = notice,
            None => {
                self.next_notice_id += 1;
                self.notices.push(notice);
            }
        }
        session::log(json!({"event": "unsaved-copy-notice-shown"}), cx);
        cx.notify();
    }

    /// Whether this window is currently displaying a copy notice for `copy`.
    pub(super) fn has_copy_notice(&self, copy: &Path) -> bool {
        self.notices
            .iter()
            .any(|notice| notice.copy.as_ref().map(CopyNotice::path) == Some(copy))
    }

    /// Replaces an unchecked copy notice once its file can be verified, without clobbering
    /// an already-checked notice (for example one shown after Save).
    pub(super) fn promote_unchecked_copy_notice(&mut self, copy: PathBuf, cx: &mut Context<Self>) {
        if self.notices.iter().any(
            |notice| matches!(&notice.copy, Some(CopyNotice::Checked(shown)) if shown == &copy),
        ) {
            return;
        }
        self.add_copy_notice(
            "errors.workspace.changesLeftOut",
            CopyNotice::Checked(copy),
            cx,
        );
    }

    /// Names the `folder` of a document that cannot open yet.
    pub(super) fn add_unproved_notice(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        let strings = &cx.global::<Settings>().active.strings;
        let notice = WindowNotice {
            id: self.next_notice_id,
            text: left_out::unproved_notice(strings, &folder),
            persistent: true,
            unproved: Some(folder),
            ..Default::default()
        };
        self.next_notice_id += 1;
        self.push_window_notice_toast(&notice, false, cx);
        self.notices.push(notice);
        cx.notify();
    }

    fn push_window_notice_toast(
        &self,
        notice: &WindowNotice,
        wait_for_active_window: bool,
        cx: &mut Context<Self>,
    ) {
        let toast_id = format!("window-notice-{}", notice.id);
        let notice_id = notice.id;
        let weak = cx.weak_entity();
        let expire_weak = weak.clone();
        let is_warning = notice.kept_original.is_some() || notice.persistent;
        let mut item = if is_warning {
            ui::ToastItem::new(
                toast_id.clone(),
                ui::ToastTone::Warning,
                notice.text.clone(),
            )
            .lifetime(ui::ToastLifetime::Persistent)
        } else {
            ui::ToastItem::error(
                toast_id.clone(),
                notice.text.clone(),
                Option::<String>::None,
                notice.detail.clone(),
            )
            .lifetime(ui::ToastLifetime::Failure)
            .wait_for_active_window(wait_for_active_window)
        }
        .on_dismiss(move |_, cx| {
            let _ = weak.update(cx, |workspace, cx| {
                workspace.dismiss_notice_by_id(notice_id, cx);
            });
        })
        .on_expire(move |cx| {
            let _ = expire_weak.update(cx, |workspace, cx| {
                if let Some(index) = workspace
                    .notices
                    .iter()
                    .position(|entry| entry.id == notice_id)
                {
                    let removed = workspace.notices.remove(index);
                    if let Some(failure_id) = removed.scan_failure {
                        session::acknowledge_scan_write_failure(failure_id, cx);
                    }
                    if workspace.notices.is_empty() {
                        cx.defer(crate::default_app::maybe_show_offer);
                    }
                }
                cx.notify();
            });
        });
        if let Some(directory) = notice.retry_work.clone() {
            let strings = &cx.global::<Settings>().active.strings;
            let label = strings.text("common.retry").to_owned();
            item = item.action(ui::ToastAction::new("retry-work", label, move |_, cx| {
                let directory = directory.clone();
                cx.defer(move |cx| {
                    if let Some((_, viewer)) = session::tabs_waiting_for(&directory, cx)
                        .into_iter()
                        .find(|(_, v)| v.read(cx).retry_file(cx).is_some())
                    {
                        session::ask_drive_again(&viewer, cx);
                    }
                });
            }));
        }
        if let Some(folder) = &notice.unproved {
            let strings = &cx.global::<Settings>().active.strings;
            let show = strings.text("status.showInFolder").to_owned();
            let settle = strings.text("errors.workspace.hearNoMore").to_owned();
            let shown = folder.clone();
            let folder = folder.clone();
            let toasts = self.toasts.downgrade();
            item = item
                .action(ui::ToastAction::new("show-unproved", show, move |_, cx| {
                    let _ = crate::shell::reveal::reveal_in_folder(&shown, cx);
                }))
                .action(ui::ToastAction::new(
                    "settle-unproved",
                    settle,
                    move |window, cx| {
                        if let Err(error) = left_out::settle(&folder) {
                            stderr_line!("evb-viewer-next: a document is named again: {error}");
                        }
                        let _ = toasts.update(cx, |host, cx| host.dismiss(&toast_id, window, cx));
                    },
                ));
        }
        self.toasts.update(cx, |host, cx| host.push(item, cx));
    }

    /// Shows one toast summarizing what the one-time Stable-to-Next profile import copied,
    /// with an action button to open Settings. Never shown when nothing was copied.
    pub(super) fn show_stable_import_notice(
        &mut self,
        summary: &crate::stable_import::ImportSummary,
        cx: &mut Context<Self>,
    ) {
        let strings = &cx.global::<Settings>().active.strings;
        let Some((title, description)) = crate::stable_import::format_summary(summary, strings)
        else {
            return;
        };
        let open_label = strings.text("stableImport.openSettings").to_owned();
        let weak = cx.weak_entity();
        let toast_id = "stable-import-notice";
        let item = ui::ToastItem::new(toast_id, ui::ToastTone::Info, title)
            .description(description)
            .lifetime(ui::ToastLifetime::Persistent)
            .action(
                ui::ToastAction::new("open-settings", open_label, move |window, cx| {
                    let _ = weak.update(cx, |workspace, cx| {
                        workspace.toasts.update(cx, |host, cx| {
                            host.dismiss(toast_id, window, cx);
                        });
                        workspace.dispatch_viewer_action(
                            Action::Reader(Command::Settings),
                            Origin::Platform,
                            window,
                            cx,
                        );
                    });
                })
                .primary(),
            );
        self.toasts.update(cx, |host, cx| host.push(item, cx));
        cx.notify();
    }

    /// The session retains the notice until dismissal, even if this window closes.
    pub(super) fn show_next_import_notice(
        &mut self,
        id: &'static str,
        notice: crate::store::installed::next::Notice,
        cx: &mut Context<Self>,
    ) {
        use crate::store::installed::next::Notice;
        let strings = &cx.global::<Settings>().active.strings;
        let info = |id, title: &str, description: String| {
            ui::ToastItem::new(id, ui::ToastTone::Info, title.to_owned())
                .description(description)
                .lifetime(ui::ToastLifetime::Persistent)
        };
        let blocked = |key, path: &Path| {
            let path = format!("\u{2068}{}\u{2069}", path.display());
            info(
                id,
                strings.text("nextImport.laterTitle"),
                strings.text(key).replace("{path}", &path),
            )
        };
        let item = match notice {
            Notice::Moved(left) => {
                let paths = left
                    .iter()
                    .map(|folder| format!("\u{2068}{}\u{2069}", folder.display()))
                    .collect::<Vec<_>>();
                let kept = strings
                    .text("nextImport.leftDescription")
                    .replace("{path}", &paths.join(", "));
                let host = self.toasts.downgrade();
                info(
                    id,
                    strings.text("nextImport.movedTitle"),
                    format!("{} {kept}", strings.text("nextImport.movedDescription")),
                )
                .action(ui::ToastAction::new(
                    "show-old",
                    strings.text("nextImport.showOldFolder").to_owned(),
                    move |window, cx| {
                        if left
                            .iter()
                            .all(|folder| shell::reveal::reveal_in_folder(folder, cx).is_ok())
                        {
                            let _ = host.update(cx, |host, cx| host.dismiss(id, window, cx));
                        }
                    },
                ))
            }
            Notice::Complete { advice, marks } => {
                use evb_updater::successor::NextApp;
                #[cfg(target_os = "linux")]
                const LINUX_REMOVE_COMMAND: &str = "sudo apt remove evb-viewer-next";
                let path_text = |key, path: &Path| {
                    strings
                        .text(key)
                        .replace("{path}", &format!("\u{2068}{}\u{2069}", path.display()))
                };
                let mut message = match &advice {
                    Some(NextApp::CheckFolder(path)) => path_text("nextImport.checkFolder", path),
                    Some(NextApp::Unreadable(path)) => path_text("nextImport.unreadable", path),
                    Some(NextApp::Hidden(path)) => path_text("nextImport.hiddenCopy", path),
                    Some(NextApp::Installed(_)) => {
                        let message = strings.text("nextImport.completeDescription");
                        if cfg!(target_os = "macos") {
                            format!(
                                "{message} {}",
                                strings.text("nextImport.checkPersonalFiles")
                            )
                        } else {
                            message.to_owned()
                        }
                    }
                    None | Some(NextApp::Missing) => String::new(),
                };
                let warn_default = matches!(
                    advice,
                    Some(
                        NextApp::Installed(_)
                            | NextApp::CheckFolder(_)
                            | NextApp::Unreadable(_)
                            | NextApp::Hidden(_)
                    )
                ) && crate::default_app::status(cx)
                    == crate::default_app::Status::NotDefault;
                if warn_default {
                    message.push(' ');
                    message.push_str(strings.text("nextImport.chooseDefaultBeforeRemoving"));
                }
                #[cfg(target_os = "linux")]
                if matches!(advice, Some(NextApp::Installed(_))) {
                    message.push('\n');
                    message.push_str(LINUX_REMOVE_COMMAND);
                }
                let title = if advice.is_none() {
                    strings.text("nextImport.completeTitle")
                } else {
                    crate::version::NEXT_NAME
                };
                let item = info(id, title, message).on_shown(move |cx| {
                    cx.background_executor()
                        .spawn(async move {
                            crate::store::installed::next::completion_shown(&marks);
                        })
                        .detach();
                });
                let item = match advice {
                    Some(NextApp::CheckFolder(folder) | NextApp::Unreadable(folder)) => item
                        .action(ui::ToastAction::new(
                            "open-next-folder",
                            strings.text("nextImport.openFolder").to_owned(),
                            move |_, cx| {
                                if folder.is_dir() {
                                    let _ = shell::reveal::open_saved_file(&folder, cx);
                                }
                            },
                        )),
                    Some(NextApp::Hidden(path)) => item.action(ui::ToastAction::new(
                        "show-hidden-next",
                        strings.text("nextImport.showInFinder").to_owned(),
                        move |_, cx| {
                            let _ = shell::reveal::reveal_in_folder(&path, cx);
                        },
                    )),
                    Some(NextApp::Installed(_app)) => {
                        #[cfg(target_os = "macos")]
                        let item = item.action(ui::ToastAction::new(
                            "show-next",
                            strings.text("nextImport.showInFinder").to_owned(),
                            move |_, cx| {
                                let _ = shell::reveal::reveal_in_folder(&_app, cx);
                            },
                        ));
                        #[cfg(windows)]
                        let item = item.action(ui::ToastAction::new(
                            "installed-apps",
                            strings.text("nextImport.installedApps").to_owned(),
                            |_, cx| cx.open_url("ms-settings:appsfeatures"),
                        ));
                        #[cfg(target_os = "linux")]
                        let item = item.copy_text(LINUX_REMOVE_COMMAND);
                        item
                    }
                    _ => item,
                };
                if warn_default {
                    let weak = cx.weak_entity();
                    item.action(ui::ToastAction::new(
                        "open-settings",
                        strings.text("stableImport.openSettings").to_owned(),
                        move |window, cx| {
                            let _ = weak.update(cx, |workspace, cx| {
                                workspace.dispatch_viewer_action(
                                    Action::Reader(Command::Settings),
                                    Origin::Platform,
                                    window,
                                    cx,
                                );
                            });
                        },
                    ))
                } else {
                    item
                }
            }
            Notice::Later => info(
                id,
                strings.text("nextImport.laterTitle"),
                strings.text("nextImport.laterDescription").to_owned(),
            ),
            Notice::Full => info(
                id,
                strings.text("nextImport.laterTitle"),
                strings.text("nextImport.fullDescription").to_owned(),
            ),
            Notice::Shared(path) => blocked("nextImport.sharedDescription", &path),
            Notice::Linked(path) => blocked("nextImport.linkedDescription", &path),
            Notice::Unfinished(path) => blocked("nextImport.unfinishedDescription", &path),
        }
        .on_dismiss(move |_, cx| session::dismiss_next(id, cx));
        self.toasts.update(cx, |host, cx| host.push(item, cx));
        cx.notify();
    }

    fn has_visible_settings_page(&self, cx: &App) -> bool {
        self.model.panes.iter().any(|pane| {
            pane.active
                .as_ref()
                .and_then(|tab| self.tabs.get(tab))
                .is_some_and(|viewer| viewer.read(cx).is_settings_page())
        })
    }

    /// Reports `(has_rested_document, has_other_notice_or_dialog)` for the default-app offer rule.
    pub(super) fn default_app_offer_readiness(&self, window: &Window, cx: &App) -> (bool, bool) {
        let has_rested_document = self.model.panes.iter().any(|pane| {
            pane.active
                .as_ref()
                .and_then(|tab| self.tabs.get(tab))
                .is_some_and(|viewer| viewer.read(cx).has_rested_document())
        });
        let has_other_notice_or_dialog = !self.notices.is_empty()
            || !self.toasts.read(cx).is_empty()
            || self.has_dialog(window, cx);
        (has_rested_document, has_other_notice_or_dialog)
    }

    pub(super) fn has_dialog(&self, window: &Window, cx: &App) -> bool {
        self.tabs
            .values()
            .any(|viewer| viewer.read(cx).modal_open(cx))
            || crate::assistant::panel::has_open_guide(
                window.window_handle().window_id().as_u64(),
                cx,
            )
    }

    /// Shows the non-intrusive default-app offer toast with Set as Default (primary),
    /// Don't Ask Again, and X = Not Now.
    pub(crate) fn show_default_app_offer(&mut self, cx: &mut Context<Self>) {
        let strings = &cx.global::<Settings>().active.strings;
        let title = strings.text("dialogs.defaultViewer.title").to_owned();
        let description = strings.text("dialogs.defaultViewer.messageNext").to_owned();
        let set_label = strings.text("dialogs.defaultViewer.setDefault").to_owned();
        let dont_ask_label = strings
            .text("dialogs.defaultViewer.dontAskAgain")
            .to_owned();
        let toast_id = crate::default_app::OFFER_TOAST_ID;
        let toasts_set = self.toasts.downgrade();
        let toasts_dont_ask = self.toasts.downgrade();
        let item = ui::ToastItem::new(toast_id, ui::ToastTone::Info, title)
            .description(description)
            .lifetime(ui::ToastLifetime::Persistent)
            .action(
                ui::ToastAction::new("set-default", set_label, move |_, cx| {
                    let _ = toasts_set.update(cx, |host, cx| {
                        host.remove(toast_id, cx);
                    });
                    crate::default_app::answer_offer(
                        crate::default_app::OfferAnswer::SetAsDefault,
                        cx,
                    );
                })
                .primary(),
            )
            .action(ui::ToastAction::new(
                "dont-ask-again",
                dont_ask_label,
                move |_, cx| {
                    let _ = toasts_dont_ask.update(cx, |host, cx| {
                        host.remove(toast_id, cx);
                    });
                    crate::default_app::answer_offer(
                        crate::default_app::OfferAnswer::DontAskAgain,
                        cx,
                    );
                },
            ))
            .on_dismiss(move |_, cx| {
                crate::default_app::answer_offer(crate::default_app::OfferAnswer::NotNow, cx);
            });
        self.toasts.update(cx, |host, cx| host.push(item, cx));
        cx.notify();
    }

    pub(crate) fn remove_default_app_offer(&mut self, cx: &mut Context<Self>) {
        self.toasts.update(cx, |host, cx| {
            host.remove(crate::default_app::OFFER_TOAST_ID, cx);
        });
    }

    pub(super) fn show_recent_restore_offer(&mut self, cx: &mut Context<Self>) {
        let strings = &cx.global::<Settings>().active.strings;
        let title = strings.text("emptyState.unavailableRemoved").to_owned();
        let undo = strings.text("toolbar.undo").to_owned();
        let toasts = self.toasts.downgrade();
        let item = ui::ToastItem::new(RECENT_RESTORE_TOAST_ID, ui::ToastTone::Info, title)
            .lifetime(ui::ToastLifetime::SavedFile)
            .action(ui::ToastAction::new("undo", undo, move |_, cx| {
                let _ = toasts.update(cx, |host, cx| {
                    host.remove(RECENT_RESTORE_TOAST_ID, cx);
                });
                session::restore_removed_recent(cx);
            }));
        self.toasts.update(cx, |host, cx| host.push(item, cx));
    }

    pub(super) fn remove_recent_restore_offer(&mut self, cx: &mut Context<Self>) {
        self.toasts.update(cx, |host, cx| {
            host.remove(RECENT_RESTORE_TOAST_ID, cx);
        });
    }

    fn sync_toasts(&self, window: &Window, cx: &mut Context<Self>) {
        let labels = toast_labels(cx);
        let mut items = session::finished::items(cx);
        if let Some(item) = crate::application::update::update_notice(window, cx)
            && session::front(cx).is_some_and(|front| front.window_id() == self.window)
        {
            items.push(item);
        }
        let mut seen_ids: std::collections::HashSet<gpui::SharedString> =
            std::collections::HashSet::new();
        let mut seen_tabs = BTreeSet::new();
        let mut seen_documents = BTreeSet::new();
        let mut push_unique = |item: ui::ToastItem| {
            if seen_ids.insert(item.id.clone()) {
                items.push(item);
            }
        };
        for pane in &self.model.panes {
            if let Some(tab) = pane.active.as_ref()
                && seen_tabs.insert(tab.clone())
                && let Some(viewer) = self.tabs.get(tab)
            {
                let view = viewer.read(cx);
                for item in view.collect_toasts(tab, viewer, cx) {
                    push_unique(item.visible(true));
                }
                if view.ocr_dialog_open()
                    && let Some(doc) = view.shared()
                {
                    seen_documents.insert(doc.entity_id());
                }
            }
        }
        // Inactive tabs keep their toasts in the host as hidden so switching tabs
        // preserves countdowns and retired state instead of recreating expired notices.
        for (tab, viewer) in &self.tabs {
            if seen_tabs.contains(tab) {
                continue;
            }
            let view = viewer.read(cx);
            let extracted = view.extraction_notice().then(|| format!("export-{tab}"));
            for item in view.collect_toasts(tab, viewer, cx) {
                let shown = extracted.as_deref() == Some(item.id.as_ref());
                push_unique(item.visible(shown));
            }
        }
        for tab in seen_tabs.iter().chain(self.tabs.keys()) {
            if let Some(viewer) = self.tabs.get(tab)
                && let Some(doc) = viewer.read(cx).shared()
                && seen_documents.insert(doc.entity_id())
            {
                let workspace = cx.weak_entity();
                let tab = tab.clone();
                let target = viewer.downgrade();
                if let Some(item) = viewer.read(cx).ocr_toast(
                    move |save, window, cx| {
                        let _ = workspace
                            .update(cx, |workspace, cx| workspace.activate_tab(&tab, window, cx));
                        let _ = target.update(cx, |viewer, cx| {
                            if save {
                                viewer.run_action(
                                    Action::Reader(Command::Save),
                                    Origin::StatusBar,
                                    window,
                                    cx,
                                );
                            } else {
                                viewer.open_ocr_details(window, cx);
                            }
                        });
                    },
                    cx,
                ) {
                    push_unique(item);
                }
            }
        }
        self.toasts.update(cx, |host, cx| {
            host.set_labels(labels, cx);
            host.sync_group("viewer", items, cx);
        });
    }

    #[cfg(test)]
    pub(super) fn notice_texts(&self) -> Vec<String> {
        self.notices.iter().map(|n| n.text.clone()).collect()
    }

    pub(crate) fn toasts(&self) -> Entity<ui::ToastHost> {
        self.toasts.clone()
    }

    fn check_kept_notice(&mut self, tab: &str, cx: &mut Context<Self>) {
        let current = self
            .tabs
            .get(tab)
            .and_then(|viewer| viewer.read(cx).owner())
            .and_then(|owner| owner.read(cx).published_path().map(Path::to_owned));
        if self.checked_kept_notices.get(tab) == current.as_ref() {
            return;
        }
        match current {
            Some(destination) => {
                self.checked_kept_notices
                    .insert(tab.to_owned(), destination.clone());
                let Some(profile) = session::profile(cx) else {
                    return;
                };
                let find = {
                    let destination = destination.clone();
                    move || kept_notices::find(&profile, &destination)
                };
                let found = files::run(destination, cx.background_executor(), find);
                cx.spawn(async move |this, cx| {
                    let found = found.await;
                    let _ = this.update(cx, |workspace, cx| {
                        for kept in found {
                            workspace.add_kept_notice(kept, cx);
                        }
                    });
                })
                .detach();
            }
            None => {
                self.checked_kept_notices.remove(tab);
            }
        }
    }

    /// Says once for each document that its repaired copy may lack pages, until dismissed.
    fn check_missing_pages(&mut self, tab: &str, cx: &mut Context<Self>) {
        let missing = self
            .tabs
            .get(tab)
            .and_then(|viewer| viewer.read(cx).owner())
            .map(|owner| owner.read(cx))
            .filter(|document| document.pages_missing)
            .map(|document| (document.key, document.name()));
        if let Some((key, name)) = missing
            && self.noticed_missing_pages.insert(key)
        {
            self.persistent_notice("errors.workspace.pagesMissingDescription", &name, cx);
        }
    }

    pub(super) fn recovered_notice(&mut self, directory: &str, cx: &mut Context<Self>) {
        if let Some(index) = self
            .notices
            .iter()
            .position(|n| n.retry_work.as_deref() == Some(directory))
        {
            self.dismiss_notice(index, cx);
        }
    }

    pub(super) fn dismiss_notice(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(id) = self.notices.get(index).map(|notice| notice.id) {
            self.toasts.update(cx, |host, cx| {
                host.remove(&format!("window-notice-{id}"), cx);
            });
            self.dismiss_notice_by_id(id, cx);
        }
    }

    fn dismiss_notice_by_id(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(index) = self.notices.iter().position(|notice| notice.id == id) {
            let removed = self.notices.remove(index);
            if let Some(CopyNotice::Checked(copy)) = &removed.copy
                && let Err(error) = left_out::seen(copy)
            {
                stderr_line!("evb-viewer-next: a copy of unsaved changes is named again: {error}");
            }
            let forget = removed.kept_original.and_then(|kept| {
                let display = kept.original.display().to_string();
                session::profile(cx)
                    .map(|profile| (display, kept_notices::begin_forget(profile, kept)))
            });
            if forget.is_some() || !removed.exports.is_empty() {
                let work = files::run_apart(cx.background_executor(), move || {
                    if let Some((display, persist)) = forget
                        && let Err(error) = persist()
                    {
                        stderr_line!(
                            "evb-viewer-next: could not forget kept-original notice for {display}: {error}"
                        );
                    }
                    for receipt in removed.exports {
                        if let Err(error) = receipt.acknowledge() {
                            stderr_line!(
                                "evb-viewer-next: could not dismiss export notice: {error}"
                            );
                        }
                    }
                });
                cx.background_executor().spawn(work).detach();
            }
            if let Some(failure_id) = removed.scan_failure {
                session::acknowledge_scan_write_failure(failure_id, cx);
            }
            if self.notices.is_empty() {
                cx.defer(crate::default_app::maybe_show_offer);
            }
        }
        cx.notify();
    }

    fn notice(&mut self, key: &'static str, file: &str, cx: &mut Context<Self>) {
        let text = cx
            .global::<Settings>()
            .active
            .strings
            .text(key)
            .replace("{fileName}", file);
        self.add_notices(vec![text], cx);
    }

    fn persistent_notice(&mut self, key: &'static str, file: &str, cx: &mut Context<Self>) {
        let text = cx
            .global::<Settings>()
            .active
            .strings
            .text(key)
            .replace("{fileName}", file);
        self.add_persistent_notices(vec![text], cx);
    }

    fn not_reopened(&mut self, documents: Vec<NotReopened>, cx: &mut Context<Self>) {
        for document in documents {
            let name = document
                .file_name
                .or_else(|| Some(shown(&document.source_ref?).into_owned()))
                .unwrap_or_default();
            self.persistent_notice("errors.workspace.documentNotReopenedDescription", &name, cx);
        }
    }

    fn pane_viewer(&self, pane: Option<&str>) -> Option<(String, Entity<Viewer>)> {
        let tab = pane
            .and_then(|id| self.model.pane(id))
            .and_then(|pane| pane.active.as_ref())
            .or_else(|| self.model.active_tab())?;
        Some((tab.clone(), self.tabs.get(tab)?.clone()))
    }

    #[allow(dead_code)]
    pub fn open_error(
        &mut self,
        key: &'static str,
        path: Option<PathBuf>,
        pane: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.open_error_with_reason(key, path, None, pane, false, cx);
    }

    pub fn open_error_with_reason(
        &mut self,
        key: &'static str,
        path: Option<PathBuf>,
        reason: Option<String>,
        pane: Option<&str>,
        wait_for_active_window: bool,
        cx: &mut Context<Self>,
    ) {
        match path {
            Some(path) if !key.starts_with("errors.recent.") => {
                self.report_open_failure(key, path, reason, wait_for_active_window, cx);
            }
            path => {
                if let Some((_, viewer)) = self.pane_viewer(pane) {
                    viewer.update(cx, |viewer, cx| {
                        viewer.open_error_with_reason(key, path, reason, cx)
                    });
                }
            }
        }
    }

    fn report_open_failure(
        &self,
        key: &'static str,
        path: PathBuf,
        technical: Option<String>,
        wait_for_active_window: bool,
        cx: &mut Context<Self>,
    ) {
        crate::application::update::file_card_shown(key, cx);
        let strings = &cx.global::<Settings>().active.strings;
        let title = strings.text("errors.file.open");
        // Opening the same file again cannot make it smaller.
        let too_large = key == "errors.file.tooLargeToOpen";
        let reason = if too_large {
            strings.size_refusal(technical.as_deref().unwrap_or_default(), key)
        } else {
            strings
                .text(if key == "errors.file.open" {
                    "errors.file.openDescription"
                } else {
                    key
                })
                .to_owned()
        };
        let name = format!(
            "\u{2068}{}\u{2069}",
            shown(
                &path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
            )
        );
        let description = if reason.contains("{name}") {
            reason.replace("{name}", &name)
        } else {
            format!("{name}: {reason}")
        };
        let place = path.to_string_lossy();
        let place = shown(&place);
        let details = match technical.filter(|detail| !detail.trim().is_empty()) {
            Some(detail) => format!("{place}\n{detail}"),
            None => place.into_owned(),
        };
        let mut item = ui::ToastItem::error(
            open_failure_id(&path),
            title.to_owned(),
            Some(description),
            Some(details),
        )
        .lifetime(ui::ToastLifetime::QueuedFailure)
        .wait_for_active_window(wait_for_active_window);
        if path.is_absolute() && !too_large {
            let workspace = cx.weak_entity();
            item = item.action(
                ui::ToastAction::new(
                    "retry-open",
                    strings.text("common.retry").to_owned(),
                    move |window, cx| {
                        if let Some(handle) = WorkspaceHandle::of(window.window_handle())
                            && let Ok(pane) = workspace
                                .read_with(cx, |workspace, _| workspace.model.active_pane.clone())
                        {
                            crate::application::submit_in_pane(
                                vec![path.clone()],
                                crate::application::OpenTarget {
                                    window: handle,
                                    pane,
                                },
                                cx,
                            );
                        }
                    },
                )
                .primary(),
            );
        }
        self.toasts.update(cx, |host, cx| host.push(item, cx));
    }

    pub(super) fn clear_open_failure(&self, path: &Path, cx: &mut Context<Self>) {
        self.toasts
            .update(cx, |host, cx| host.remove(&open_failure_id(path), cx));
    }

    pub fn dirty_split(&self, grant: &crate::application::grant::Grant, cx: &App) -> bool {
        let Some(owner) = self
            .model
            .active_tab()
            .and_then(|id| self.tabs.get(id))
            .and_then(|viewer| viewer.read(cx).shared())
        else {
            return false;
        };
        let document = owner.read(cx);
        document.dirty()
            && document.shows(grant)
            && self.model.panes.iter().any(|pane| {
                pane.id != self.model.active_pane
                    && pane
                        .active
                        .as_ref()
                        .and_then(|id| self.tabs.get(id))
                        .is_some_and(|v| v.read(cx).shared() == Some(owner))
            })
    }

    /// Brings an already open or restoring file to the front, limited to `pane` when specified.
    pub fn reveal_in_pane(
        &mut self,
        pane: &str,
        grant: &crate::application::grant::Grant,
        from_disk: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(found) = self.model.pane(pane) else {
            return false;
        };
        let shows = |tab: &String| {
            let view = self.tabs[tab].read(cx);
            view.shows(grant, cx)
                && (!from_disk || view.shared().is_some_and(|doc| !doc.read(cx).dirty()))
        };
        let tab = found
            .active
            .as_ref()
            .filter(|tab| shows(tab))
            .or_else(|| found.tabs.iter().find(|tab| shows(tab)))
            .cloned();
        let Some(tab) = tab else {
            return false;
        };
        self.activate(&tab, window, cx);
        window.activate_window();
        true
    }

    /// Brings an already open or restoring file to the front.
    pub fn reveal(
        &mut self,
        grant: &crate::application::grant::Grant,
        from_disk: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let active = self.model.active_tab().cloned();
        let shows = |tab: &String| {
            let view = self.tabs[tab].read(cx);
            view.shows(grant, cx)
                && (!from_disk || view.shared().is_some_and(|doc| !doc.read(cx).dirty()))
        };
        let tab = active
            .filter(shows)
            .or_else(|| self.model.tabs().into_iter().find(shows));
        if let Some(tab) = tab {
            self.activate(&tab, window, cx);
        } else if self
            .opening
            .iter()
            .any(|o| o.pending.strong_count() > 0 && shows(&o.id))
        {
            session::call_off_close(Some(window), cx);
        } else {
            return false;
        }
        window.activate_window();
        true
    }

    /// Brings the tab of the open working copy whose destination is `path` to the front (M18).
    pub fn reveal_prepared(
        &mut self,
        path: &std::path::Path,
        grant: &crate::application::grant::Grant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let tab = self.model.tabs().into_iter().find(|tab| {
            self.tabs[tab]
                .read(cx)
                .owner()
                .is_some_and(|owner| owner.read(cx).holds_file(grant))
        });
        let Some(tab) = tab else {
            return false;
        };
        self.clear_open_failure(path, cx);
        self.activate(&tab, window, cx);
        window.activate_window();
        true
    }

    /// An activation of a protected or damaged PDF (M18): the view opens it through its working copy.
    pub fn open_prepared(
        &mut self,
        path: PathBuf,
        new_tab: bool,
        pane: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !new_tab
            && self.opening.is_empty()
            && let Some((tab, viewer)) = self.pane_viewer(pane)
            && viewer.read(cx).can_reuse_for_open()
        {
            viewer.update(cx, |viewer, cx| viewer.open_path(path, cx));
            self.activate(&tab, window, cx);
            return;
        }
        let mut seed = Seed::of(TabSeed {
            path: Some(path),
            ..TabSeed::default()
        });
        seed.pane = pane
            .filter(|id| self.model.pane(id).is_some())
            .map(str::to_owned);
        self.open_tab(seed, None, window, cx);
    }

    /// A document the application made opens in a new tab in front (or inside `pane` when given).
    pub fn open_shared(
        &mut self,
        document: Entity<crate::workspace::document::SharedDocument>,
        pane: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut seed = Seed::of(TabSeed {
            shared: Some(document),
            ..TabSeed::default()
        });
        seed.pane = pane
            .filter(|id| self.model.pane(id).is_some())
            .map(str::to_owned);
        let id = self.add(seed, false, window, cx);
        self.activate(&id, window, cx);
    }

    /// An activation: the tab in front (or the active tab of `pane`) takes it when it is empty and
    /// no new tab was asked for, otherwise a new tab does.
    pub fn open_document(
        &mut self,
        opened: Opened,
        from_disk: bool,
        new_tab: bool,
        pane: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !new_tab
            && self.opening.is_empty()
            && let Some((tab, viewer)) = self.pane_viewer(pane)
            && viewer.read(cx).can_reuse_for_open()
        {
            viewer.update(cx, |viewer, cx| viewer.accept(opened, cx));
            self.activate(&tab, window, cx);
            return;
        }
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.from_disk = from_disk;
        seed.pane = pane
            .filter(|id| self.model.pane(id).is_some())
            .map(str::to_owned);
        self.open_tab(seed, None, window, cx);
    }

    fn on_tab_event(
        &mut self,
        tab: &str,
        event: &TabEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TabEvent::CloseRequested => self.close_tab(tab, window, cx),
            TabEvent::Discarded { scope, changes } => match scope {
                Scope::Tab => {
                    attention::cancel_for(
                        window.window_handle().window_id(),
                        attention::Reason::Close,
                        cx,
                    );
                    if let Some(mut close) = self.closing_side.take_if(|close| close.asking == tab)
                    {
                        close.answers.record(changes);
                        self.finish_side_close(close, window, cx);
                        return;
                    }
                    let mut answers = Confirmations::default();
                    answers.record(changes);
                    if self.try_close_tab(tab, &answers, window, cx) != Decision::Prompted {
                        self.close_answered(tab, window, cx);
                    }
                }
                Scope::Window => {
                    attention::cancel_for(
                        window.window_handle().window_id(),
                        attention::Reason::Close,
                        cx,
                    );
                    session::close_answers(window, cx).record(changes);
                    if self.try_close(window, cx) {
                        window.remove_window();
                    }
                }
                Scope::Quit => session::confirm_quit(changes, cx),
                Scope::UpdateRestart => session::confirm_update_restart(changes, cx),
            },
            TabEvent::Cancelled(scope) => match scope {
                Scope::Quit => session::cancel_quit(cx),
                Scope::UpdateRestart => session::cancel_update_restart(cx),
                Scope::Window => {
                    attention::cancel_for(
                        window.window_handle().window_id(),
                        attention::Reason::Close,
                        cx,
                    );
                    session::take_close_answers(window, cx);
                }
                Scope::Tab => {
                    attention::cancel_for(
                        window.window_handle().window_id(),
                        attention::Reason::Close,
                        cx,
                    );
                    if let Some(close) = self.closing_side.take_if(|close| close.asking == tab) {
                        self.restore_side_focus(&close, window, cx);
                    } else {
                        self.close_answered(tab, window, cx);
                    }
                }
            },
            TabEvent::Ready { ok } => {
                if !self.tabs.contains_key(tab) {
                    return;
                }
                let ok = *ok;
                if ok
                    && self.model.active_tab().is_some_and(|active| active == tab)
                    && self.tabs[tab].read(cx).note_draft(cx).is_some()
                {
                    self.focus_active(window, cx);
                }
                if ok {
                    self.check_kept_notice(tab, cx);
                }
                self.settle_restore(tab, ok, cx);
                self.arrived(tab, ok, window, cx);
                if self.model.active_tab().is_some_and(|active| active == tab) {
                    self.sync_menus(window, cx);
                }
                self.reconcile_tab_lifecycle(cx);
            }
            TabEvent::FileOpenFailed { key, path } => {
                self.report_open_failure(key, path.clone(), None, false, cx);
                if !self.restoring.contains(tab)
                    && !self.moving(tab)
                    && self.tabs.get(tab).is_some_and(|viewer| {
                        let viewer = viewer.read(cx);
                        viewer.can_reuse_for_open() && !viewer.unsaved(cx)
                    })
                {
                    self.remove_tab(tab, window, cx);
                }
            }
            TabEvent::FileOpened(path) => {
                self.clear_open_failure(path, cx);
                // Once the tab in front shows its page, those kept warm behind it draw theirs.
                self.reconcile_tab_lifecycle(cx);
            }
            TabEvent::ZoomedAtPointer => {
                if let Some(pane) = self.model.pane_of(tab)
                    && pane.id != self.model.active_pane
                {
                    let pane = pane.id.clone();
                    self.select_pane(&pane, window, cx);
                    self.focus_active(window, cx);
                }
            }
            TabEvent::Workspace(action) => self.run(*action, window, cx),
            TabEvent::SidebarTurned => {
                // A half beside this one that shows Search goes on or waits with it.
                for viewer in self.tabs.values() {
                    viewer.update(cx, |viewer, cx| viewer.search_visibility_changed(cx));
                }
                self.schedule_checkpoint(cx);
            }
            TabEvent::ToggleSplitMenu => {
                if self.split_menu.read(cx).is_open() {
                    self.split_menu
                        .update(cx, |menu, cx| menu.close(window, cx));
                } else {
                    let active = self.model.active_pane.clone();
                    self.open_split_menu(&active, window, cx);
                }
            }
            TabEvent::OpenSplitMenu => {
                let active = self.model.active_pane.clone();
                self.open_split_menu(&active, window, cx);
            }
            TabEvent::Chosen(index) => {
                let surface = self.tabs.get(tab).map(Entity::entity_id);
                if let Some(menu) = self.tab_menu.take_if(|menu| Some(menu.surface) == surface)
                    && let Some(&command) = menu.commands.get(*index)
                {
                    self.run_tab_command(&menu.tab, command, window, cx);
                }
            }
            TabEvent::Dropped(paths) => {
                if let Some(pane) = self.model.pane_of(tab).map(|pane| pane.id.clone()) {
                    self.open_dropped(paths.clone(), &pane, window, cx);
                }
            }
            TabEvent::Unlock(path) => {
                let path = path.clone();
                if let Some(viewer) = self.tabs.get(tab).cloned() {
                    viewer.update(cx, |viewer, cx| viewer.unlock(path, window, cx));
                }
            }
            // The checkpoint tells the next start whether a document was still opening.
            TabEvent::PasswordQuestion if self.restoring.contains(tab) => {
                self.write_checkpoint_now(cx);
            }
            TabEvent::PasswordQuestion => {}
            TabEvent::ScanOutput {
                document,
                requested_here,
            } => {
                let seed = Seed::of(TabSeed {
                    tab_id: Some(self.model.insert_scan_output(tab, *requested_here)),
                    shared: Some(document.clone()),
                    ..TabSeed::default()
                });
                let id = self.add(seed, true, window, cx);
                if self.model.active_tab() == Some(&id) {
                    self.focus_active(window, cx);
                }
                cx.notify();
            }
            TabEvent::OpenDocument { document, losses } => {
                self.open_shared(document.clone(), None, window, cx);
                self.push_losses("combine-losses", losses, cx);
            }
            TabEvent::InsertLost(lost) => {
                self.push_losses("insert-losses", lost, cx);
            }
            TabEvent::CommandRefused(key) => {
                let reason = cx.global::<Settings>().active.strings.text(key).to_owned();
                self.toasts.update(cx, |host, cx| {
                    host.push(ui::ToastItem::new(*key, ui::ToastTone::Warning, reason), cx)
                });
            }
            TabEvent::DropNotice(text) => {
                let item =
                    ui::ToastItem::new("page-list-drop", ui::ToastTone::Warning, text.clone());
                self.toasts.update(cx, |host, cx| host.push(item, cx));
            }
            TabEvent::OpenView {
                document,
                path,
                view,
            } => {
                let pane = self.model.pane_of(tab).map(|pane| pane.id.clone());
                let seed = Seed {
                    pane,
                    ..Seed::of(TabSeed {
                        shared: document.clone(),
                        path: path.clone(),
                        view: Some((**view).clone()),
                        ..TabSeed::default()
                    })
                };
                let id = self.add(seed, false, window, cx);
                self.activate(&id, window, cx);
            }
            TabEvent::LeaveAbout { to, opened } => {
                let from = tab.to_owned();
                if self.tabs.contains_key(to) {
                    self.activate(to, window, cx);
                } else if let Some((handle, _)) = session::find_tab(to, cx) {
                    let to = to.clone();
                    // Last, so the close of this tab does not take the focus back.
                    cx.defer(move |cx| {
                        let _ = handle.update(cx, |workspace, window, cx| {
                            session::activate_if_inactive(window);
                            workspace.activate_tab(&to, window, cx);
                        });
                    });
                } else {
                    // Closed since: the settings stay.
                    return;
                }
                if *opened {
                    self.close_tab(&from, window, cx);
                }
            }
            TabEvent::PagesExtracted(written) => {
                self.push_losses("extract-losses", &written.losses, cx);
                if let Some(handle) = WorkspaceHandle::of(window.window_handle())
                    && let Some(pane) = self.model.pane_of(tab).map(|pane| pane.id.clone())
                {
                    let target = crate::application::OpenTarget {
                        window: handle,
                        pane,
                    };
                    crate::application::submit_written(target, written.clone(), cx);
                }
            }
            TabEvent::OpenInNewTab(path) => {
                if let Some(pane) = self.model.pane_of(tab).map(|pane| pane.id.clone()) {
                    self.select_pane(&pane, window, cx);
                }
                session::open_recent_in_new_tab(path.clone(), cx);
            }
        }
    }

    /// Shows a page of the app: where it is open, else in an empty tab, the active one first.
    fn show_page(
        &mut self,
        is_open: fn(&Viewer) -> bool,
        open: fn(&mut Viewer, &mut Window, &mut Context<Viewer>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tabs = self.model.tabs();
        let active = self.model.active_tab().into_iter();
        let tab = tabs
            .iter()
            .find(|tab| is_open(self.tabs[*tab].read(cx)))
            .or_else(|| {
                active.chain(&tabs).find(|tab| {
                    self.interactive_viewer(tab)
                        .is_some_and(|viewer| viewer.read(cx).vacant())
                })
            })
            .cloned()
            .unwrap_or_else(|| self.add(Seed::blank(), false, window, cx));
        self.activate(&tab, window, cx);
        if let Some(viewer) = self.tabs.get(&tab).cloned() {
            viewer.update(cx, |viewer, cx| open(viewer, window, cx));
        }
    }

    fn run(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if crate::application::update::sealed(cx) {
            return;
        }
        match action {
            Action::NewTab => {
                let id = self.add(Seed::blank(), false, window, cx);
                self.activate(&id, window, cx);
            }
            Action::ReopenClosedTab => {
                self.reopen_closed_tab(window, cx);
            }
            Action::NewWhiteboard => {
                let has_doc = self.active_viewer().is_some_and(|v| {
                    let v = v.read(cx);
                    !v.vacant() && !v.is_tool_page() && !v.has_combine_list()
                });
                let target = if has_doc {
                    WhiteboardTarget::Split(self.model.active_pane.clone(), Direction::Right)
                } else {
                    WhiteboardTarget::Here
                };
                self.new_whiteboard(target, window, cx);
            }
            Action::TaskManager => self.show_page(
                Viewer::is_task_manager_page,
                Viewer::open_task_manager_page,
                window,
                cx,
            ),
            Action::CombineFiles => {
                self.show_combine_page(false, window, cx);
            }
            Action::Reader(crate::shell::catalog::Command::Settings) => self.show_page(
                Viewer::is_settings_page,
                Viewer::open_settings_page,
                window,
                cx,
            ),
            Action::NextTab | Action::PreviousTab => {
                let delta = if action == Action::NextTab { 1 } else { -1 };
                if let Some(tab) = self.model.cycle(self.chosen_tab(), delta) {
                    self.activate(&tab, window, cx);
                }
            }
            Action::NewPaneRight | Action::NewPaneDown | Action::SplitRight | Action::SplitDown => {
                let direction = match action {
                    Action::NewPaneRight | Action::SplitRight => Direction::Right,
                    _ => Direction::Down,
                };
                let linked = matches!(action, Action::SplitRight | Action::SplitDown);
                self.split(direction, linked, window, cx);
            }
            Action::MoveTabToNewWindow => {
                if let Some(tab) = self.model.active_tab().cloned() {
                    self.transfer(&tab, Target::NewWindow, window, cx);
                }
            }
            Action::MergeWindows => {
                if let Some(target) = session::workspaces(cx)
                    .into_iter()
                    .find(|w| w.window_id() != window.window_handle().window_id())
                {
                    self.merge_into(target, window, cx);
                }
            }
            Action::ToggleAssistant => {
                crate::assistant::panel::toggle(
                    self.model.active_tab().cloned(),
                    self.active_viewer().cloned(),
                    window,
                    cx,
                );
            }
            Action::MaximizePane => {
                self.reconcile_maximized_pane();
                if self.maximized_pane.is_some() {
                    self.maximized_pane = None;
                } else if self.model.panes.len() > 1 {
                    self.maximized_pane = Some(self.model.active_pane.clone());
                }
                self.sync_context(cx);
                cx.notify();
            }
            Action::CloseWindow => {
                if self.try_close(window, cx) {
                    window.remove_window();
                }
            }
            Action::Quit => session::quit(cx),
            _ => {}
        }
    }

    /// Makes a whiteboard and opens it in the tab in front, in a new split pane, or in an
    /// existing sibling pane. The new pane waits until the file is open, so it never shows an
    /// empty page first.
    fn new_whiteboard(
        &mut self,
        target: WhiteboardTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = session::whiteboard_root(cx);
        let path = match crate::whiteboard::create_whiteboard_file(&root) {
            Ok(path) => path,
            Err(error) => {
                stderr_line!("evb-viewer-next: cannot create whiteboard: {error}");
                let message = cx
                    .global::<Settings>()
                    .active
                    .strings
                    .text("errors.file.open")
                    .to_owned();
                self.add_error_notice(message, Some(error.to_string()), cx);
                return;
            }
        };
        session::log(
            json!({"event": "whiteboard-created", "path": path.to_string_lossy()}),
            cx,
        );
        if matches!(target, WhiteboardTarget::Here) {
            self.open_prepared(path, false, None, window, cx);
            return;
        }
        let readers = cx.global::<session::Session>().readers.clone();
        let file = path.clone();
        let opening = files::run(file.clone(), cx.background_executor(), move || {
            Opened::open(file, None, readers, None)
        });
        cx.spawn_in(window, async move |this, cx| {
            let opened = opening.await;
            let _ = this.update_in(cx, |workspace, window, cx| {
                let mut seed = match opened {
                    Ok(opened) => Seed::opened(Ok(opened)),
                    // The tab opens it again and reports the error itself.
                    Err(_) => Seed::of(TabSeed {
                        path: Some(path),
                        ..TabSeed::default()
                    }),
                };
                seed.pane = match target {
                    WhiteboardTarget::Here => None,
                    WhiteboardTarget::Split(pane, direction) => {
                        workspace.model.split_pane(&pane, direction)
                    }
                    WhiteboardTarget::Pane(pane) => {
                        workspace.maximized_pane = None;
                        workspace.model.pane(&pane).map(|_| pane)
                    }
                };
                let id = workspace.add(seed, false, window, cx);
                workspace.activate(&id, window, cx);
            });
        })
        .detach();
    }

    fn split(
        &mut self,
        direction: Direction,
        linked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.model.active_pane.clone();
        self.split_pane(&active, direction, linked, window, cx);
    }

    /// Opens the shared-toolbar split-view menu for `pane_id` anchored below the toolbar's
    /// Split view button via C3 `ui::Menu`.
    pub(crate) fn open_split_menu(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.model.pane(pane_id).cloned() else {
            return;
        };
        if !self.outgoing.is_empty() || !self.incoming.is_empty() {
            return;
        }
        let can_split = self.model.can_split_pane(pane_id);
        let is_split = self.model.panes.len() > 1;
        if !can_split && !is_split {
            return;
        }
        let strings = cx.global::<Settings>().active.strings.clone();
        let mut entries: Vec<ui::MenuEntry<SplitChoice>> = Vec::new();
        if !is_split {
            entries.push(
                ui::MenuItem::new(
                    SplitChoice::Split(Direction::Right),
                    strings.text("tabs.splitSideBySide").to_owned(),
                )
                .icon("ph:square-split-horizontal")
                .into(),
            );
            entries.push(
                ui::MenuItem::new(
                    SplitChoice::Split(Direction::Down),
                    strings.text("tabs.splitOneAboveAnother").to_owned(),
                )
                .icon("ph:square-split-vertical")
                .into(),
            );
        } else if let Some((split_id, orientation)) = self.model.layout.parent_split(pane_id) {
            let (next_orientation, key, icon) = match orientation {
                Orientation::Horizontal => (
                    Orientation::Vertical,
                    "tabs.switchToOneAboveAnother",
                    "ph:square-split-vertical",
                ),
                Orientation::Vertical => (
                    Orientation::Horizontal,
                    "tabs.switchToSideBySide",
                    "ph:square-split-horizontal",
                ),
            };
            entries.push(
                ui::MenuItem::new(
                    SplitChoice::SwitchOrientation {
                        split_id,
                        orientation: next_orientation,
                    },
                    strings.text(key).to_owned(),
                )
                .icon(icon)
                .into(),
            );
        }

        entries.push(ui::MenuEntry::Separator);
        entries.push(ui::MenuEntry::Label(
            strings.text("tabs.openOnOtherSide").to_owned().into(),
        ));
        entries.push(
            ui::MenuItem::new(
                SplitChoice::OpenFile,
                strings.text("menu.openFile").to_owned(),
            )
            .icon("ph:folder-open")
            .into(),
        );
        entries.push(
            ui::MenuItem::new(
                SplitChoice::NewWhiteboard,
                strings.text("menu.newWhiteboard").to_owned(),
            )
            .icon("ph:chalkboard-simple")
            .into(),
        );
        let other_tabs: Vec<ui::MenuItem<SplitChoice>> = pane
            .tabs
            .iter()
            .filter(|tab| pane.active.as_deref() != Some(tab.as_str()) && !self.moving(tab))
            .filter_map(|tab| {
                let viewer = self.tabs.get(tab)?;
                let mut title = viewer.read(cx).shown_title(cx);
                if title.is_empty() {
                    title = strings.text("emptyState.start").to_owned();
                }
                Some(
                    ui::MenuItem::new(SplitChoice::MoveTab(tab.clone()), title)
                        .icon("ph:file-text"),
                )
            })
            .collect();
        if !other_tabs.is_empty() {
            entries.push(ui::MenuEntry::ScrollList {
                max_rows: 6,
                items: other_tabs,
            });
        }
        if is_split {
            entries.push(ui::MenuEntry::Separator);
            entries.push(
                ui::MenuItem::new(
                    SplitChoice::CloseSide,
                    strings.text("tabs.closeThisSide").to_owned(),
                )
                .description(strings.text("tabs.closeThisSideNote").to_owned())
                .icon("ph:x")
                .into(),
            );
            entries.push(
                ui::MenuItem::new(
                    SplitChoice::JoinPanes,
                    strings.text("tabs.joinPanes").to_owned(),
                )
                .icon("ph:stack-plus")
                .into(),
            );
        }

        let scale = Look::of(cx).scale(window);
        let anchor = self
            .active_viewer()
            .and_then(|viewer| viewer.read(cx).split_menu_anchor_bounds(window, cx))
            .map(ui::MenuAnchor::BelowEnd)
            .unwrap_or_else(|| {
                ui::MenuAnchor::Point(point(
                    (ui::content_size(window).width - px(tokens::SPACE_7XL * scale)).max(px(0.)),
                    px((chrome::ROW + tokens::TOOLBAR_ROW_HEIGHT) * scale),
                ))
            });
        let label = strings.text("tabs.splitView").to_owned();
        self.split_menu_pane = Some(pane_id.to_owned());
        self.split_menu.update(cx, |menu, cx| {
            menu.open(label, entries, anchor, tokens::CONTENT_WIDTH_XS, window, cx);
        });
        self.sync_context(cx);
        cx.notify();
    }

    fn run_split_choice(
        &mut self,
        choice: SplitChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self
            .split_menu_pane
            .clone()
            .unwrap_or_else(|| self.model.active_pane.clone());
        if self.model.pane(&pane_id).is_none() {
            return;
        }
        match choice {
            SplitChoice::Split(direction) => {
                // Without a document to show twice, the new pane starts empty.
                let linked = self
                    .model
                    .pane(&pane_id)
                    .and_then(|pane| pane.active.as_deref())
                    .and_then(|tab| self.tabs.get(tab))
                    .is_some_and(|viewer| viewer.read(cx).shared().is_some());
                self.split_pane(&pane_id, direction, linked, window, cx);
            }
            SplitChoice::SwitchOrientation {
                split_id,
                orientation,
            } => {
                if self.model.layout.set_orientation(&split_id, orientation) {
                    self.maximized_pane = None;
                    self.sync_chrome(window, cx);
                    self.sync_context(cx);
                    self.sync_menus(window, cx);
                    self.schedule_checkpoint(cx);
                    cx.notify();
                }
            }
            SplitChoice::OpenFile => {
                let Some(handle) = WorkspaceHandle::of(window.window_handle()) else {
                    return;
                };
                let response = crate::shell::picker::Files::Open.pick(cx);
                cx.spawn_in(window, async move |this, cx| {
                    let outcome = response.await;
                    let _ = this.update_in(cx, |workspace, window, cx| {
                        workspace.open_picked_in_split(
                            &pane_id,
                            outcome.unwrap_or_else(|error| Err(error.into())),
                            handle,
                            window,
                            cx,
                        );
                    });
                })
                .detach();
            }
            SplitChoice::NewWhiteboard => {
                let target = if let Some(other) = self.model.other_pane(&pane_id) {
                    WhiteboardTarget::Pane(other)
                } else {
                    WhiteboardTarget::Split(pane_id, NEW_PANE_SIDE)
                };
                self.new_whiteboard(target, window, cx);
            }
            SplitChoice::MoveTab(tab_id) => {
                if !self.tabs.contains_key(&tab_id) || self.moving(&tab_id) {
                    return;
                }
                let target_pane = if let Some(other) = self.model.other_pane(&pane_id) {
                    self.maximized_pane = None;
                    other
                } else if let Some(new_pane) = self.model.split_pane(&pane_id, NEW_PANE_SIDE) {
                    new_pane
                } else {
                    return;
                };
                if self.model.move_to(&tab_id, &target_pane, None) {
                    self.record_activation(&tab_id, cx);
                    self.focus_active(window, cx);
                    self.sync_chrome(window, cx);
                    self.sync_context(cx);
                    self.sync_menus(window, cx);
                    self.reconcile_tab_lifecycle(cx);
                    self.schedule_checkpoint(cx);
                    cx.notify();
                }
            }
            SplitChoice::CloseSide => self.close_side(&pane_id, window, cx),
            SplitChoice::JoinPanes => self.begin_side_close(&pane_id, true, window, cx),
        }
    }

    pub(super) fn split_menu_open(&self, cx: &App) -> bool {
        self.split_menu.read(cx).is_open()
    }

    #[cfg(test)]
    pub(super) fn split_menu_labels_for_test(&self, cx: &App) -> Vec<String> {
        self.split_menu.read(cx).active_row_labels(cx)
    }

    #[cfg(test)]
    pub(crate) fn choose_split_for_test(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_split_choice(SplitChoice::Split(direction), window, cx);
        self.split_menu
            .update(cx, |menu, cx| menu.close(window, cx));
    }

    #[cfg(test)]
    pub(crate) fn split_ids_for_test(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.split_bounds.keys().cloned().collect();
        ids.sort();
        ids
    }

    #[cfg(test)]
    pub(crate) fn split_ratio_for_test(&self, split_id: &str) -> Option<f64> {
        self.model.layout.ratio(split_id)
    }

    #[cfg(test)]
    pub(crate) fn split_available_for_test(&self, split_id: &str) -> Option<f32> {
        let (orientation, bounds, strips) = self.split_bounds.get(split_id)?;
        let len = match orientation {
            Orientation::Horizontal => f32::from(bounds.size.width),
            Orientation::Vertical => f32::from(bounds.size.height),
        };
        Some((len - ui::Sash::GAP - f32::from(strips[0] + strips[1])).max(0.0))
    }

    #[cfg(test)]
    pub(super) fn set_split_ratio_for_test(&mut self, split_id: &str, ratio: f64) {
        self.model.layout.set_ratio(split_id, ratio);
    }

    #[cfg(test)]
    pub(super) fn split_divider_center_for_test(
        &self,
        split_id: &str,
        window: &Window,
    ) -> Option<Point<Pixels>> {
        let (orientation, bounds, strips) = self.split_bounds.get(split_id)?;
        let ratio = self.model.layout.ratio(split_id)?;
        let horizontal = matches!(orientation, Orientation::Horizontal);
        let axis = if horizontal {
            bounds.size.width
        } else {
            bounds.size.height
        };
        let (_, first, _) = split_lengths(ratio, axis, *strips, window);
        let half_sash = window.pixel_snap(px(ui::Sash::GAP)) * 0.5;
        let center = if horizontal {
            point(bounds.origin.x + first + half_sash, bounds.center().y)
        } else {
            point(bounds.center().x, bounds.origin.y + first + half_sash)
        };
        Some(center)
    }

    #[cfg(test)]
    pub(super) fn is_split_dragging_for_test(&self, cx: &App) -> bool {
        ui::Sash::is_any_dragging(cx)
    }

    #[cfg(test)]
    pub(super) fn choose_split_move_tab_for_test(
        &mut self,
        tab: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_split_choice(SplitChoice::MoveTab(tab.to_owned()), window, cx);
        self.split_menu
            .update(cx, |menu, cx| menu.close(window, cx));
    }

    /// Closes only `pane_id`, keeping its unique tabs open in a surviving side while
    /// closing redundant linked views of documents already open in another pane.
    pub(super) fn close_side(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_side_close(pane_id, false, window, cx);
    }

    fn begin_side_close(
        &mut self,
        pane_id: &str,
        join_all: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing_side.is_some()
            || !self.closing_tabs.is_empty()
            || self
                .tabs
                .values()
                .any(|viewer| viewer.read(cx).deciding_close().is_some())
        {
            return;
        }
        self.finish_side_close(
            SideClose {
                pane: pane_id.to_owned(),
                join_all,
                before: self.model.clone(),
                asking: String::new(),
                answers: Confirmations::default(),
            },
            window,
            cx,
        );
    }

    fn restore_side_focus(
        &mut self,
        close: &SideClose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = close
            .before
            .pane(&close.pane)
            .and_then(|pane| pane.active.as_ref())
        {
            self.model.activate(tab);
        }
        if let Some(tab) = close.before.active_tab() {
            self.activate(tab, window, cx);
        }
    }

    fn finish_side_close(
        &mut self,
        mut close: SideClose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = close.pane.as_str();
        // A response applies only to the original set of tabs. Recheck drafts and
        // job generations on every pass, including those already answered.
        if !self.outgoing.is_empty()
            || !self.incoming.is_empty()
            || self.model.layout != close.before.layout
            || self.model.panes.iter().any(|pane| {
                close
                    .before
                    .pane(&pane.id)
                    .is_none_or(|old| old.tabs != pane.tabs)
            })
        {
            return;
        }
        let (target, closing_panes): (String, Vec<_>) = if close.join_all {
            if self.model.panes.len() <= 1 || close.before.pane(pane_id).is_none() {
                return;
            }
            let others = close
                .before
                .panes
                .iter()
                .filter(|pane| pane.id != pane_id)
                .cloned()
                .collect();
            (pane_id.to_owned(), others)
        } else {
            let Some(target) = self.model.other_pane(pane_id) else {
                return;
            };
            let Some(pane) = close.before.pane(pane_id).cloned() else {
                return;
            };
            (target, vec![pane])
        };
        let target_active = self.model.pane(&target).and_then(|p| p.active.clone());
        let mut surviving_keys = BTreeSet::new();
        for other in &self.model.panes {
            if closing_panes.iter().any(|pane| pane.id == other.id) {
                continue;
            }
            for id in &other.tabs {
                if let Some(shared) = self.tabs.get(id).and_then(|v| v.read(cx).shared()) {
                    surviving_keys.insert(shared.read(cx).key);
                }
            }
        }
        let mut redundant = Vec::new();
        let mut keep = Vec::new();
        for pane in &closing_panes {
            for id in &pane.tabs {
                let dup = self
                    .tabs
                    .get(id)
                    .and_then(|v| v.read(cx).shared())
                    .is_some_and(|shared| {
                        let shared = shared.read(cx);
                        shared.views() > 1
                            && if close.join_all {
                                !surviving_keys.insert(shared.key)
                            } else {
                                surviving_keys.contains(&shared.key)
                            }
                    });
                if dup {
                    redundant.push(id.clone());
                } else {
                    keep.push(id.clone());
                }
            }
        }
        for id in &redundant {
            let viewer = self.tabs[id].clone();
            match viewer.update(cx, |viewer, cx| {
                viewer.may_close(Scope::Tab, true, &close.answers, window, cx)
            }) {
                Decision::Ready => {}
                Decision::Blocked => {
                    self.restore_side_focus(&close, window, cx);
                    return;
                }
                Decision::Prompted => {
                    close.asking = id.clone();
                    self.closing_side = Some(close);
                    self.model.activate(id);
                    self.sync_chrome(window, cx);
                    self.reconcile_tab_lifecycle(cx);
                    cx.notify();
                    return;
                }
            }
        }
        for id in redundant {
            self.retire_tab(&id, window, cx);
        }
        // When closing one side, move inactive unique tabs first and the side's active tab last so
        // it stays in front; when joining all panes, keep `target`'s active tab in front.
        let active_from_side = (!close.join_all)
            .then(|| {
                closing_panes[0]
                    .active
                    .as_ref()
                    .filter(|id| keep.contains(id))
                    .cloned()
            })
            .flatten();
        let ordered_keep = keep
            .iter()
            .filter(|id| active_from_side.as_ref() != Some(*id))
            .chain(active_from_side.iter());
        for id in ordered_keep {
            self.model.move_to(id, &target, None);
        }
        if self.split_menu.read(cx).is_open() {
            self.split_menu
                .update(cx, |menu, cx| menu.close(window, cx));
            self.split_menu_pane = None;
        }
        if let Some(viewer) = self.active_viewer().cloned() {
            viewer.update(cx, |viewer, cx| viewer.leave_toolbar_transients(window, cx));
        }
        if self.maximized_pane.as_deref() == Some(pane_id) || self.model.panes.len() <= 1 {
            self.maximized_pane = None;
        }
        let next_active = active_from_side
            .filter(|id| self.tabs.contains_key(id))
            .or_else(|| target_active.filter(|id| self.tabs.contains_key(id)));
        if let Some(tab) = next_active {
            self.activate(&tab, window, cx);
        } else {
            self.focus_active(window, cx);
            self.sync_chrome(window, cx);
            self.sync_context(cx);
            self.sync_menus(window, cx);
            self.reconcile_tab_lifecycle(cx);
            self.schedule_checkpoint(cx);
            cx.notify();
        }
    }

    pub(super) fn open_picked_in_split(
        &mut self,
        target: &str,
        picked: gpui::Result<Option<Vec<PathBuf>>>,
        handle: WorkspaceHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match picked {
            Ok(Some(paths)) if !paths.is_empty() => {
                if let Some(other) = self.model.other_pane(target) {
                    self.maximized_pane = None;
                    crate::application::submit_in_pane(
                        paths,
                        crate::application::OpenTarget {
                            window: handle,
                            pane: other,
                        },
                        cx,
                    );
                    self.sync_context(cx);
                    cx.notify();
                } else {
                    self.split_and_open_files(target, NEW_PANE_SIDE, paths, handle, window, cx);
                }
            }
            Ok(_) => {}
            Err(_) => {
                let strings = &cx.global::<Settings>().active.strings;
                self.add_notices(vec![strings.text("errors.file.open").to_owned()], cx);
            }
        }
    }

    fn split_and_open_files(
        &mut self,
        target: &str,
        direction: Direction,
        paths: Vec<PathBuf>,
        handle: WorkspaceHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let Some(pane) = self.split_pane(target, direction, false, window, cx) else {
            crate::application::submit(paths, cx);
            return None;
        };
        crate::application::submit_in_pane(
            paths,
            crate::application::OpenTarget {
                window: handle,
                pane: pane.clone(),
            },
            cx,
        );
        Some(pane)
    }

    #[cfg(test)]
    pub(super) fn split_open_files_for_test(
        &mut self,
        target: &str,
        direction: Direction,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let handle = WorkspaceHandle::of(window.window_handle())?;
        self.split_and_open_files(target, direction, paths, handle, window, cx)
    }

    /// A new pane on the `direction` side of `target`: a second view of `target`'s shown tab when
    /// `linked`, otherwise an empty tab.
    fn split_pane(
        &mut self,
        target: &str,
        direction: Direction,
        linked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let seed = if linked {
            self.model
                .pane(target)
                .and_then(|pane| pane.active.as_deref())
                .and_then(|tab| self.tabs.get(tab))
                .and_then(|viewer| viewer.read(cx).linked_seed(cx))?
        } else {
            TabSeed::default()
        };
        let pane = self.model.split_pane(target, direction)?;
        let id = self.add(
            Seed {
                pane: Some(pane.clone()),
                ..Seed::of(seed)
            },
            false,
            window,
            cx,
        );
        self.activate(&id, window, cx);
        session::log(json!({"event": "split", "linked": linked, "tab": id}), cx);
        Some(pane)
    }

    /// Looks for the newest closed file away from the UI thread: its drive may not answer.
    pub(super) fn reopen_closed_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lookup = crate::application::pending_view(cx);
        // Arm the existing delay without repainting the old page for a fast lookup.
        if let Some(viewer) = self.active_viewer() {
            viewer.update(cx, Viewer::sync_loading_delays);
        }
        cx.spawn_in(window, async move |this, cx| {
            let mut missing = Vec::new();
            let mut found = None;
            while let Ok(Some(entry)) = this.update(cx, |_, cx| session::pop_closed_tab(cx)) {
                let path = entry.path.clone();
                let mut asked = files::run(
                    entry.path.clone(),
                    cx.background_executor(),
                    move || match path.metadata() {
                        Ok(meta) => Some(meta.is_file()),
                        Err(error) if super::recent::missing_on_disk(&path, &error) => Some(false),
                        Err(_) => None,
                    },
                )
                .fuse();
                let mut limit = cx.background_executor().timer(REOPEN_LIMIT).fuse();
                let metadata = futures::select_biased! {
                    found = asked => found,
                    () = limit => None,
                };
                if lookup.upgrade().is_none() {
                    let app: &gpui::AsyncApp = cx;
                    app.update(|cx| session::push_closed_tab(entry, cx));
                    return;
                }
                if metadata == Some(false) {
                    missing.push(entry.title);
                } else {
                    found = Some((entry, metadata.is_some()));
                    break;
                }
            }
            drop(lookup);
            let shown = this.update_in(cx, |workspace, window, cx| {
                if !matches!(found, Some((_, true))) {
                    cx.refresh_windows();
                }
                workspace.show_reopened(&missing, found.take(), window, cx);
            });
            // The window closed meanwhile. Another one can still reopen the tab.
            if shown.is_err()
                && let Some((entry, _)) = found
            {
                let app: &gpui::AsyncApp = cx;
                app.update(|cx| session::push_closed_tab(entry, cx));
            }
        })
        .detach();
    }

    /// `found` is the closed tab whose file answered, and whether it can be read.
    fn show_reopened(
        &mut self,
        missing: &[String],
        found: Option<(session::ClosedTab, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !missing.is_empty() {
            let strings = &cx.global::<Settings>().active.strings;
            let notice = if missing.len() == 1 {
                strings
                    .text("tabs.reopenMissingFile")
                    .replace("{name}", &missing[0])
            } else {
                strings
                    .text("tabs.reopenMissingFiles")
                    .replace("{names}", &missing.join(", "))
            };
            self.add_notices(vec![notice], cx);
        }
        if let Some((entry, false)) = found {
            let strings = &cx.global::<Settings>().active.strings;
            let notice = format!("{}: {}", strings.text("errors.file.open"), entry.title);
            self.add_notices(vec![notice], cx);
            session::defer_closed_tab(entry, cx);
        } else if let Some((entry, true)) = found {
            let reopen_path = entry.path.clone();
            let reuse_vacant = self.opening.is_empty()
                && self.active_viewer().is_some_and(|v| v.read(cx).vacant());
            if reuse_vacant && let Some(viewer) = self.active_viewer().cloned() {
                viewer.update(cx, |viewer, cx| {
                    viewer.open_path_with_view(entry.path, entry.view, cx);
                });
            } else {
                let seed = Seed::of(TabSeed {
                    path: Some(entry.path.clone()),
                    view: Some(entry.view.clone()),
                    ..TabSeed::default()
                });
                self.open_tab(seed, Some(entry), window, cx);
            }
            session::log(
                json!({"event": "tab-reopened", "path": reopen_path.to_string_lossy()}),
                cx,
            );
        }
        self.sync_menus(window, cx);
        crate::shell::menus(cx);
    }

    pub(super) fn close_tab(&mut self, tab: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.try_close_tab(tab, &Confirmations::default(), window, cx);
    }

    /// Closes `tab` if it is still empty and unused.
    pub(super) fn close_vacant_tab(
        &mut self,
        tab: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .tabs
            .get(tab)
            .is_some_and(|viewer| viewer.read(cx).can_reuse_for_open())
        {
            self.close_tab(tab, window, cx);
        }
    }

    fn try_close_tab(
        &mut self,
        tab: &str,
        answers: &Confirmations,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Decision {
        let Some(viewer) = self.interactive_viewer(tab).cloned() else {
            return Decision::Blocked;
        };
        // The only tab, empty: Close closes the window, as before tabs.
        if self.tabs.len() == 1 && viewer.read(cx).can_reuse_for_open() {
            if self.try_close(window, cx) {
                window.remove_window();
                return Decision::Ready;
            }
            return Decision::Blocked;
        }
        let survives = viewer
            .read(cx)
            .shared()
            .is_some_and(|shared| shared.read(cx).views() > 1);
        let decision = viewer.update(cx, |viewer, cx| {
            viewer.may_close(Scope::Tab, survives, answers, window, cx)
        });
        match decision {
            Decision::Ready => {
                self.retire_tab(tab, window, cx);
            }
            Decision::Prompted => {
                self.model.activate(tab);
                self.sync_chrome(window, cx);
                self.reconcile_tab_lifecycle(cx);
                cx.notify();
            }
            Decision::Blocked => {}
        }
        decision
    }

    fn retire_tab(&mut self, tab: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(closed) = self.tabs[tab].read(cx).closed_tab_record(cx) {
            session::push_closed_tab(closed, cx);
        }
        self.remove_tab(tab, window, cx);
    }

    fn settle_restore(&mut self, tab: &str, ok: bool, cx: &mut Context<Self>) {
        if self.restoring.remove(tab) {
            session::restored_tab(tab, ok, cx);
            if self.restoring.is_empty() {
                session::log(json!({"event": "restored", "window": self.id}), cx);
            }
            if !self.restore_pending(cx) {
                self.write_checkpoint_now(cx);
            }
        }
    }

    /// Whether a restored document is still opening. One that waits for its password is not: it
    /// did not stop the app, and the reader may leave the question open for days.
    fn restore_pending(&self, cx: &App) -> bool {
        self.restore_that_blocks_close(Scope::UpdateRestart, cx)
            .is_some()
    }

    /// The restored tab, still opening, that holds the close. A tab that only waits for its
    /// file has nothing to lose, and that file may never answer. The work of one that recovers work
    /// stays in the store for the next start, so it only holds a window that closes while the app goes
    /// on. An update restart brings every tab back and waits for all.
    fn restore_that_blocks_close(&self, scope: Scope, cx: &App) -> Option<&String> {
        self.restoring.iter().find(|tab| {
            self.tabs.get(*tab).is_some_and(|viewer| {
                let viewer = viewer.read(cx);
                !viewer.waiting_for_password()
                    && (scope == Scope::UpdateRestart
                        || viewer.owner().is_some() && !session::ends_app(scope, cx))
            })
        })
    }

    /// Forgets `tab`, which closes or goes to another window. The layout still names it.
    fn detach(&mut self, tab: &str) -> Option<Entity<Viewer>> {
        let viewer = self.tabs.remove(tab)?;
        self.opening.retain(|o| o.id != tab);
        self.activation_order.retain(|id| id != tab);
        self.subscriptions.remove(tab);
        self.checked_kept_notices.remove(tab);
        self.tab_bounds.remove(tab);
        self.shortened_tabs.borrow_mut().remove(tab);
        self.tab_focuses.remove(tab);
        self.middle_press.take_if(|(pressed, _)| pressed == tab);
        Some(viewer)
    }

    /// Takes a tab out; its view closes and lets its document go.
    fn remove_tab(&mut self, tab: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(viewer) = self.detach(tab) else {
            return;
        };
        let was_settings = viewer.read(cx).is_settings_page();
        let had_modal = viewer.read(cx).modal_open(cx);
        let removed = self.model.remove(tab);
        viewer.update(cx, |viewer, cx| viewer.close_confirmed(cx));
        if had_modal {
            cx.defer(crate::default_app::maybe_show_offer);
        }
        if let Some(Removed::NeedsPlaceholder(pane)) = removed {
            self.add(
                Seed {
                    pane: Some(pane),
                    ..Seed::blank()
                },
                false,
                window,
                cx,
            );
        }
        if self
            .split_menu_pane
            .as_deref()
            .is_some_and(|pane| self.model.pane(pane).is_none())
        {
            self.split_menu
                .update(cx, |menu, cx| menu.close(window, cx));
            self.split_menu_pane = None;
        }
        self.focus_active(window, cx);
        self.sync_chrome(window, cx);
        self.sync_context(cx);
        self.sync_menus(window, cx);
        self.reconcile_tab_lifecycle(cx);
        self.settle_restore(tab, false, cx);
        if was_settings {
            crate::assistant::runtime::recheck_on_return(cx);
        }
        crate::assistant::runtime::schedule_retire_documents(cx);
        self.schedule_checkpoint(cx);
        cx.notify();
    }

    pub(crate) fn restart_state(&self, cx: &App) -> crate::viewport::RestartState {
        if self
            .restore_that_blocks_close(Scope::UpdateRestart, cx)
            .is_some()
            || !self.incoming.is_empty()
            || !self.outgoing.is_empty()
        {
            return crate::viewport::RestartState::Busy;
        }
        self.tab_restart_state(cx)
    }

    pub(super) fn tab_restart_state(&self, cx: &App) -> crate::viewport::RestartState {
        self.tabs
            .values()
            .fold(crate::viewport::RestartState::Ready, |state, viewer| {
                state.max(viewer.read(cx).restart_state(cx))
            })
    }

    pub(super) fn work_snapshot(
        &self,
        cx: &App,
        record: &mut impl FnMut(&super::document::SharedDocument),
        tabs: &mut std::collections::BTreeMap<String, Vec<crate::pilot_edit::NoteDraft>>,
    ) {
        for (id, viewer) in &self.tabs {
            let viewer = viewer.read(cx);
            if let Some(shared) = viewer.shared() {
                record(shared.read(cx));
            }
            tabs.insert(id.clone(), viewer.unsaved_notes(cx));
        }
    }

    /// `here`: the reader works in this very window, not in another one.
    pub(super) fn call_off_close(
        &mut self,
        here: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for viewer in self.tabs.values() {
            viewer.update(cx, |viewer, cx| match viewer.deciding_close() {
                Some(Scope::Quit | Scope::UpdateRestart) => viewer.call_off_close(window, cx),
                Some(Scope::Window) if here => viewer.call_off_close(window, cx),
                Some(Scope::Window | Scope::Tab) | None => {}
            });
        }
    }

    /// Whether a close goes on once a Save has ended that hangs in its drive.
    pub(super) fn waits_for_a_hanging_save(&self, cx: &App) -> bool {
        let mut viewers = self.tabs.values().map(|viewer| viewer.read(cx));
        viewers.any(|viewer| {
            viewer.deciding_close().is_some()
                && viewer.dialog_kind() != Some("confirm-close")
                && viewer.save_hangs(cx)
        })
    }

    pub(super) fn commit_inline_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for viewer in self.tabs.values().cloned().collect::<Vec<_>>() {
            viewer.update(cx, |viewer, cx| {
                viewer.commit_inline_editors_for_restart(window, cx)
            });
        }
    }

    pub(super) fn is_changing(&self, cx: &App) -> bool {
        self.tabs
            .values()
            .any(|viewer| viewer.read(cx).is_changing())
    }

    pub(super) fn seal_for_update_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.middle_press = None;
        for viewer in self.tabs.values() {
            viewer.update(cx, |viewer, _| viewer.cancel_rail_drag());
        }
        cx.stop_active_drag(window);
        if self.seal_return.is_none() {
            self.seal_return = Some(window.focused(cx).filter(|h| h != &self.seal_focus));
        }
        window.focus(&self.seal_focus, cx);
        cx.notify();
    }

    pub(super) fn dismiss_update_restart_prompt(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for viewer in self.tabs.values().cloned().collect::<Vec<_>>() {
            viewer.update(cx, |viewer, cx| {
                viewer.dismiss_update_restart_prompt(window, cx)
            });
        }
    }

    pub(super) fn discard_for_update_restart(
        &mut self,
        answers: &Confirmations,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut to_remove = Vec::new();
        for tab in self.model.tabs() {
            let Some(viewer) = self.tabs.get(&tab) else {
                continue;
            };
            let Some(shared) = viewer.read(cx).shared().cloned() else {
                continue;
            };
            let (confirmed, requires_save_as) = {
                let doc = shared.read(cx);
                let confirmed = doc.discard_confirmed(answers);
                (confirmed, doc.requires_save_as)
            };
            if !confirmed {
                continue;
            }
            if requires_save_as {
                to_remove.push(tab);
            } else {
                shared.update(cx, |doc, cx| doc.discard_for_restart(cx));
            }
        }
        for tab in to_remove {
            self.remove_tab(&tab, window, cx);
        }
    }

    /// Retires only the unsaved edits and note drafts that `answers` explicitly confirmed
    /// discarding, leaving unrefused work and window checkpoints on disk for recovery.
    pub(super) fn discard_confirmed_for_quit(
        &mut self,
        answers: &Confirmations,
        cx: &mut Context<Self>,
    ) {
        for tab in self.model.tabs() {
            let Some(viewer) = self.tabs.get(&tab).cloned() else {
                continue;
            };
            let notes = viewer.read(cx).unsaved_notes(cx);
            let note_confirmed =
                !notes.is_empty() && notes.iter().all(|n| answers.covers_note(&tab, n));
            if note_confirmed {
                viewer.update(cx, |viewer, cx| viewer.discard_open_note(cx));
            }
            let Some(shared) = viewer.read(cx).shared().cloned() else {
                continue;
            };
            let should_retire = {
                let doc = shared.read(cx);
                let doc_confirmed = doc.discard_confirmed(answers);
                // The directory holds the edits and the notes together: a note nobody was asked
                // about keeps it.
                let kept_note = (!notes.is_empty() && !note_confirmed) || doc.has_open_note();
                !kept_note
                    && (doc_confirmed
                        || (note_confirmed && !doc.dirty() && doc.review.pending().is_none()))
            };
            if should_retire {
                shared.update(cx, |doc, cx| doc.discard_for_restart(cx));
            }
        }
    }

    fn try_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if session::is_quitting(cx) {
            cx.defer(session::re_present_quit);
            return false;
        }
        // Closing the last window is a quit too, and only a quit asks about a lost refusal and goes on
        // without a Save that hangs.
        if session::ends_app(Scope::Window, cx)
            && (cx.global::<Settings>().refusal_unsaved()
                || self
                    .tabs
                    .values()
                    .any(|viewer| viewer.read(cx).save_hangs(cx)))
        {
            cx.defer(session::quit);
            return false;
        }
        let answers = session::take_close_answers(window, cx);
        match self.prepare_close(Scope::Window, &answers, window, cx) {
            Decision::Ready => {
                self.finish_close(cx);
                true
            }
            Decision::Prompted => {
                *session::close_answers(window, cx) = answers;
                self.present_close_prompt(Scope::Window, window, cx);
                false
            }
            Decision::Blocked => {
                // Closing again while a question is open changes nothing: its answer still counts.
                let asking = self
                    .tabs
                    .values()
                    .any(|viewer| viewer.read(cx).deciding_close() == Some(Scope::Window));
                if asking {
                    *session::close_answers(window, cx) = answers;
                }
                self.present_blocked_close(Scope::Window, window, cx);
                false
            }
        }
    }

    /// Focuses the active tab's question and brings this window to the front.
    pub(super) fn present_close_prompt(
        &self,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_active(window, cx);
        attention::present(window, attention::Reason::from_scope(scope), cx);
    }

    /// Switches to `tab` for a close prompt or blocking reason without calling
    /// off the in-flight close (unlike `activate`).
    fn activate_tab_for_prompt(&mut self, tab: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.model.activate(tab);
        self.bind_chrome(window, cx);
        self.reconcile_tab_lifecycle(cx);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Brings an already-open close question for `scope` back to the front with
    /// keyboard focus.
    pub(super) fn present_close_question(
        &mut self,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let tab = self
            .model
            .tabs()
            .into_iter()
            .find(|tab| self.tabs[tab].read(cx).deciding_close() == Some(scope));
        let Some(tab) = tab else {
            return false;
        };
        self.activate_tab_for_prompt(&tab, window, cx);
        attention::present(window, attention::Reason::from_scope(scope), cx);
        true
    }

    fn push_close_blocked_toast(
        &mut self,
        scope: Scope,
        title_key: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let window_id = window.window_handle().window_id();
        let reason = attention::Reason::from_scope(scope);
        let (title, description) = {
            let strings = &cx.global::<Settings>().active.strings;
            (
                strings.text(title_key).to_owned(),
                strings.text("errors.annotation.historyBusy").to_owned(),
            )
        };
        self.toasts.update(cx, |host, cx| {
            host.push(
                ui::ToastItem::new("close-blocked", ui::ToastTone::Warning, title)
                    .description(description)
                    .lifetime(ui::ToastLifetime::Persistent)
                    .on_dismiss(move |_, cx| attention::cancel_for(window_id, reason, cx)),
                cx,
            );
        });
    }

    /// Brings the window and blocking tab to the front when closing is blocked,
    /// explaining why when no modal dialog, native picker, or conversion banner
    /// is already visible.
    pub(super) fn present_blocked_close(
        &mut self,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reason = attention::Reason::from_scope(scope);
        if let Some(tab) = self.model.tabs().into_iter().find(|tab| {
            let viewer = self.tabs[tab].read(cx);
            viewer.deciding_close().is_some() && viewer.dialog_kind() == Some("confirm-close")
        }) {
            let existing_reason = self.tabs[&tab]
                .read(cx)
                .deciding_close()
                .map(attention::Reason::from_scope)
                .unwrap_or(reason);
            self.activate_tab_for_prompt(&tab, window, cx);
            attention::present(window, existing_reason, cx);
            return;
        }
        if let Some(tab) = self
            .model
            .tabs()
            .into_iter()
            .find(|tab| self.tabs[tab].read(cx).holds_close_visibly())
        {
            self.activate_tab_for_prompt(&tab, window, cx);
            attention::present(window, reason, cx);
            return;
        }
        if crate::application::update::exiting(cx) {
            return;
        }
        if crate::application::update::held(cx) {
            attention::present(window, attention::Reason::UpdateRestart, cx);
            return;
        }
        if !self.outgoing.is_empty() || !self.incoming.is_empty() {
            self.push_close_blocked_toast(scope, "tabs.moving", window, cx);
            attention::present(window, reason, cx);
            return;
        }
        let blocking = self
            .restore_that_blocks_close(scope, cx)
            .cloned()
            .or_else(|| {
                let here = self.views_here(cx);
                self.model.tabs().into_iter().find(|tab| {
                    let viewer = self.tabs[tab].read(cx);
                    viewer.is_close_blocked(scope, survives(viewer, scope, &here, cx), cx)
                })
            });
        if let Some(tab) = blocking {
            self.activate_tab_for_prompt(&tab, window, cx);
        }
        self.push_close_blocked_toast(scope, "notifications.documentBusyTitle", window, cx);
        attention::present(window, reason, cx);
    }

    /// How many tabs of this window show each document.
    fn views_here(&self, cx: &App) -> HashMap<u64, usize> {
        let mut here = HashMap::new();
        for viewer in self.tabs.values() {
            if let Some(shared) = viewer.read(cx).shared() {
                *here.entry(shared.read(cx).key).or_default() += 1;
            }
        }
        here
    }

    pub(super) fn prepare_close(
        &mut self,
        scope: Scope,
        answers: &Confirmations,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Decision {
        if !self.outgoing.is_empty()
            || !self.incoming.is_empty()
            || self.restore_that_blocks_close(scope, cx).is_some()
        {
            return Decision::Blocked;
        }
        let here = self.views_here(cx);
        for tab in self.model.tabs() {
            let viewer = self.tabs[&tab].clone();
            let survives = survives(viewer.read(cx), scope, &here, cx);
            let decision = viewer.update(cx, |viewer, cx| {
                viewer.may_close(scope, survives, answers, window, cx)
            });
            if decision != Decision::Ready {
                if decision == Decision::Prompted {
                    self.model.activate(&tab);
                    // Closing asks about each note itself. A note the reader just chose to discard
                    // must not reach another view because the next question is shown.
                    self.bind_chrome(window, cx);
                    self.reconcile_tab_lifecycle(cx);
                    cx.notify();
                }
                return decision;
            }
        }
        Decision::Ready
    }

    pub(super) fn finish_close(&mut self, cx: &mut Context<Self>) {
        attention::window_closed(self.window, cx);
        self.subscriptions.clear();
        // A tab still opening goes with its window. The start must not wait for it.
        for tab in std::mem::take(&mut self.restoring) {
            session::restored_tab(&tab, false, cx);
        }
        for (_, viewer) in self.tabs.drain() {
            viewer.update(cx, |viewer, cx| viewer.close_confirmed(cx));
        }
        session::retire_checkpoint(&self.id, cx);
        session::log(json!({"event": "window-closed", "window": self.id}), cx);
        cx.defer(shell::menus);
    }

    /// Moves `tab` to another window (`windowTabTransfer.ts`).
    pub fn transfer(
        &mut self,
        tab: &str,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(viewer) = self.interactive_viewer(tab).cloned() else {
            return;
        };
        if let Some(focus) = viewer.read(cx).composing_card(cx) {
            if self.model.active_tab().is_none_or(|id| id != tab) {
                self.activate(tab, window, cx);
            }
            window.focus(&focus, cx);
            viewer.update(cx, |v, cx| v.target_focused_note(window, cx));
            self.notice("errors.annotation.finishNote", "", cx);
            return;
        }
        // The document carries the picture to the other window.
        let applied = viewer.update(cx, |viewer, cx| viewer.finish_image(true, cx));
        let snapshot = viewer.read(cx).snapshot(cx).filter(|_| applied);
        let Some(snapshot) = snapshot else {
            let strings = &cx.global::<Settings>().active.strings;
            let mut message = strings.text("tabs.transferErrors.rolledBack").to_owned();
            if let Some((key, _)) = viewer.read(cx).view_jobs().next() {
                message = format!("{} · {message}", strings.text(key));
            }
            self.add_notices(vec![message], cx);
            return;
        };
        let Some(source) = WorkspaceHandle::of(window.window_handle()) else {
            return;
        };
        if matches!(target, Target::Window(handle) if handle.window_id() == source.window_id()) {
            return;
        }
        session::call_off_close(Some(window), cx);
        let attempt = Rc::new(());
        let pending = Rc::downgrade(&attempt);
        self.outgoing.insert(tab.to_owned(), attempt);
        self.sync_chrome(window, cx);
        self.sync_context(cx);
        if self.model.active_tab().is_some_and(|id| id == tab) {
            window.blur(cx);
        }
        cx.notify();
        session::log(
            json!({"event": "transfer-requested", "tab": tab, "from": self.id}),
            cx,
        );
        let mut toast_ids: std::collections::HashSet<gpui::SharedString> = viewer
            .read(cx)
            .collect_toasts(tab, &viewer, cx)
            .into_iter()
            .map(|item| item.id)
            .collect();
        if let Some(doc) = viewer.read(cx).shared() {
            toast_ids.insert(format!("ocr-{}", doc.entity_id()).into());
            toast_ids.insert(format!("scan-summary-{}", doc.entity_id()).into());
            toast_ids.insert(format!("viewer-recovery-{}", doc.entity_id()).into());
        }
        let carryover = self
            .toasts
            .read(cx)
            .snapshot_group_state("viewer", &toast_ids);
        let seed = Seed {
            tab: snapshot,
            pane: None,
            notice: None,
            from: Some(self.id.clone()),
            toasts: Some(carryover),
        };
        let tab = tab.to_owned();
        let placement = Some(self.placement.clone().cascade());
        cx.spawn(async move |_, cx| {
            let destination = match target {
                Target::NewWindow => {
                    let task = cx.update(|cx| {
                        let options = cx.global::<session::Session>().options.clone();
                        open_window(placement, false, cx, move |initial, window, cx| {
                            let mut workspace = WorkspaceWindow::new(
                                options,
                                Model::new(),
                                Vec::new(),
                                initial,
                                None,
                                window,
                                cx,
                            );
                            workspace.receive(seed, source, true, window, cx);
                            workspace
                        })
                    });
                    task.await.ok().map(WorkspaceHandle)
                }
                Target::Window(handle) => handle
                    .update(cx, |workspace, window, cx| {
                        workspace.receive(seed, source, false, window, cx)
                    })
                    .ok()
                    .map(|()| handle),
            };
            let Some(destination) = destination else {
                let _ = source.update(cx, |workspace, window, cx| {
                    workspace.decide(&tab, None, window, cx)
                });
                return;
            };
            // A destination that never answers rolls the move back.
            cx.background_executor().timer(TRANSFER_TIMEOUT).await;
            // A returned tab can move again within the previous timeout.
            // Only this attempt can time out its destination.
            if pending.upgrade().is_some() {
                let _ = destination.update(cx, |workspace, window, cx| {
                    workspace.abandon_incoming(&tab, window, cx)
                });
                let _ = source.update(cx, |workspace, window, cx| {
                    workspace.decide(&tab, None, window, cx)
                });
            }
        })
        .detach();
    }

    /// The destination's half: a provisional tab, checkpointed with the window it comes from.
    fn receive(
        &mut self,
        mut seed: Seed,
        source: WorkspaceHandle,
        created_for_transfer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let from = seed.from.take().unwrap_or_default();
        if created_for_transfer {
            let from = &seed.tab.sides;
            self.sides.start(from.sidebar_open(), from.assistant_open());
        }
        seed.tab.holders += 1;
        if let Some(carryover) = seed.toasts.take() {
            self.toasts.update(cx, |host, _| {
                host.import_group_state("viewer", carryover);
            });
        }
        // A new window starts with a blank tab; the arriving one replaces it.
        let alone = if self.tabs.len() == 1 {
            self.model.tabs()
        } else {
            Vec::new()
        };
        let blank: Vec<String> = alone
            .into_iter()
            .filter(|tab| self.tabs[tab].read(cx).vacant())
            .collect();
        let id = self.add(seed, false, window, cx);
        let (written, receipt) = oneshot::channel();
        self.incoming.insert(
            id.clone(),
            Incoming {
                written: Some(receipt),
                source,
                from: from.clone(),
                created_for_transfer,
            },
        );
        for tab in blank {
            self.remove_tab(&tab, window, cx);
        }
        self.activate(&id, window, cx);
        session::log(
            json!({"event": "transfer-received", "tab": id, "window": self.id, "from": from}),
            cx,
        );
        self.checkpoint_due = true;
        self.write_checkpoint(Some("transfer-destination-written"), Some(written), cx);
        // A tab whose view is already open (a blank one) answers at once.
        let viewer = self.tabs[&id].read(cx);
        if viewer.settled() {
            let ok = viewer.opened_ok()
                || viewer.vacant()
                || viewer.is_tool_page()
                || viewer.silent().is_some();
            self.arrived(&id, ok, window, cx);
        }
    }

    /// Keep the source and the provisional marker until the destination
    /// both opens the view and durably records the handover. A late reply
    /// may refer to an earlier attempt to move the same tab.
    fn arrived(&mut self, tab: &str, ok: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(incoming) = self.incoming.get_mut(tab) else {
            return;
        };
        let Some(receipt) = incoming.written.take() else {
            return;
        };
        let Some(me) = WorkspaceHandle::of(window.window_handle()) else {
            return;
        };
        let viewer = self.tabs[tab].entity_id();
        let tab = tab.to_owned();
        let source = incoming.source;
        cx.spawn(async move |_, cx| {
            let ok = ok && receipt.await.unwrap_or(false);
            cx.update(|cx| {
                if !me.read(cx).is_ok_and(|workspace| {
                    workspace.incoming.contains_key(&tab)
                        && workspace
                            .tabs
                            .get(&tab)
                            .is_some_and(|v| v.entity_id() == viewer)
                }) {
                    return;
                }
                let heir = me.read(cx).ok().filter(|_| ok).map(|me| me.id.clone());
                let committed = source
                    .update(cx, |workspace, window, cx| {
                        workspace.decide(&tab, heir, window, cx)
                    })
                    .unwrap_or(false);
                let _ = me.update(cx, |workspace, window, cx| {
                    if committed {
                        workspace.incoming.remove(&tab);
                        workspace.sync_chrome(window, cx);
                        workspace.sync_context(cx);
                        if workspace.model.active_tab() == Some(&tab) {
                            workspace.focus_active(window, cx);
                        }
                        cx.notify();
                        workspace.checkpoint_due = true;
                        workspace.write_tagged(Some("transfer-committed"), cx);
                        session::log(json!({"event": "transfer-committed", "tab": tab}), cx);
                    } else {
                        workspace.abandon_incoming(&tab, window, cx);
                    }
                });
            });
        })
        .detach();
    }

    /// The source's decision: commit drops the tab here, for the window `heir` has it on disk;
    /// otherwise it stays, with a notice.
    fn decide(
        &mut self,
        tab: &str,
        heir: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.outgoing.remove(tab).is_none() {
            return false;
        }
        session::add_held_to_combine(tab, cx);
        let Some(heir) = heir else {
            self.merge = None;
            self.sync_chrome(window, cx);
            self.sync_context(cx);
            if self.model.active_tab().is_some_and(|id| id == tab) {
                self.focus_active(window, cx);
            }
            session::log(json!({"event": "transfer-rolled-back", "tab": tab}), cx);
            self.notice("tabs.transferErrors.rolledBack", "", cx);
            return false;
        };
        let last = self.tabs.len() <= 1;
        if let Some(viewer) = self.detach(tab) {
            viewer.update(cx, |viewer, cx| viewer.release(cx));
            self.model.remove(tab);
            crate::assistant::runtime::schedule_retire_documents(cx);
        }
        if last {
            session::retire_checkpoint_tagged(&self.id, heir, "transfer-source-written", cx);
            window.remove_window();
        } else {
            if self.model.tabs().is_empty() {
                self.add(Seed::blank(), false, window, cx);
            }
            self.checkpoint_due = true;
            self.write_tagged(Some("transfer-source-written"), cx);
            self.sync_chrome(window, cx);
            self.sync_context(cx);
            self.focus_active(window, cx);
            self.merge_next(window, cx);
        }
        cx.notify();
        true
    }

    fn abandon_incoming(&mut self, tab: &str, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.model.active_tab().is_some_and(|id| id == tab);
        let Some(incoming) = self.incoming.remove(tab) else {
            return;
        };
        session::add_held_to_combine(tab, cx);
        if let Some(viewer) = self.detach(tab) {
            viewer.update(cx, |viewer, cx| viewer.release(cx));
            self.model.remove(tab);
            crate::assistant::runtime::schedule_retire_documents(cx);
        }
        if self.tabs.is_empty() {
            if incoming.created_for_transfer {
                session::retire_checkpoint(&self.id, cx);
                window.remove_window();
                return;
            }
            self.add(Seed::blank(), false, window, cx);
        }
        self.sync_chrome(window, cx);
        self.sync_context(cx);
        if active {
            self.focus_active(window, cx);
        }
        self.schedule_checkpoint(cx);
        cx.notify();
    }

    /// Moves every tab here into `target`, in layout order; this window closes after the last.
    fn merge_into(&mut self, target: WorkspaceHandle, window: &mut Window, cx: &mut Context<Self>) {
        if !self.outgoing.is_empty()
            || !self.incoming.is_empty()
            || target.window_id() == window.window_handle().window_id()
        {
            return;
        }
        // Only move the tabs the reader asked to merge. Later activations
        // stay here, and a refusal ends the request rather than retrying it.
        let mut tabs = self.model.tabs();
        if tabs.iter().any(|tab| !self.tabs[tab].read(cx).vacant()) {
            tabs.retain(|tab| {
                if self.tabs[tab].read(cx).vacant() {
                    self.remove_tab(tab, window, cx);
                    false
                } else {
                    true
                }
            });
        }
        self.merge = Some((target, tabs.into()));
        self.merge_next(window, cx);
    }

    fn merge_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((target, mut remaining)) = self.merge.take() else {
            return;
        };
        // A tab closed while it waited is no longer part of the merge.
        remaining.retain(|tab| self.tabs.contains_key(tab));
        if let Some(tab) = remaining.pop_front() {
            self.transfer(&tab, Target::Window(target), window, cx);
            if self.outgoing.contains_key(&tab) && !remaining.is_empty() {
                self.merge = Some((target, remaining));
            }
        }
    }

    pub(super) fn record_placement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(placement) = Placement::capture(window, &self.placement, cx) else {
            return;
        };
        if window.is_window_active()
            || session::front(cx)
                .is_some_and(|w| w.window_id() == window.window_handle().window_id())
        {
            Settings::remember_placement(&placement, cx);
        }
        if self.placement != placement {
            self.placement = placement;
            self.schedule_checkpoint(cx);
        }
    }

    fn schedule_checkpoint(&mut self, cx: &mut Context<Self>) {
        self.checkpoint_due = true;
        if self.checkpoint_scheduled {
            return;
        }
        self.checkpoint_scheduled = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECKPOINT_DELAY).await;
            let _ = this.update(cx, |workspace, cx| {
                workspace.checkpoint_scheduled = false;
                workspace.write_tagged(None, cx);
            });
        })
        .detach();
    }

    /// The next checkpoint is written even if only its time is new.
    pub(super) fn forget_written(&mut self) {
        self.last_written = None;
    }

    /// Writes the checkpoint at once, unless it is unchanged since the last write.
    pub(super) fn write_checkpoint_now(&mut self, cx: &mut Context<Self>) {
        self.checkpoint_due = true;
        self.write_tagged(None, cx);
    }

    /// The window graph as a checkpoint: tabs in layout order, each naming its document's directory.
    /// Settings, Combine and the Task Manager show nothing to restore: their tabs are left out,
    /// as if closed, or each start would bring them back as one more Start tab.
    pub(super) fn capture(&self, cx: &mut Context<Self>) -> Stored {
        let mut model = self.model.clone();
        // A restart restores accepted readers, including those still waiting for pixels.
        for reader in self.opening.iter().filter(|o| o.pending.strong_count() > 0) {
            let Some(source) = &reader.source else {
                continue;
            };
            let target = self.model.pane_of(source).map(|p| p.id.as_str());
            model.insert(reader.id.clone(), target, !reader.background);
        }
        for tab in self.model.tabs() {
            if self
                .tabs
                .get(&tab)
                .is_some_and(|viewer| viewer.read(cx).is_tool_page())
            {
                model.remove(&tab);
            }
        }
        let restoring = self.restore_pending(cx) && !session::ends_in_order(cx);
        let mut opening = HashMap::new();
        for (pane, new_tab, state) in session::unpresented(self.window, cx) {
            let known = |tab: &String| {
                let shown = self.tabs.get(tab).map(|viewer| viewer.read(cx));
                shown.is_some_and(|viewer| {
                    viewer.checkpoint_tab(tab, "", cx).source_ref == state.source_ref
                })
            };
            if model.tabs().iter().any(known) {
                continue;
            }
            // As when it opens: in the tab in front if that is empty, else in one of its own.
            let pane = pane.filter(|pane| model.pane(pane).is_some());
            let front = model.pane(pane.as_ref().unwrap_or(&model.active_pane));
            let front = front.and_then(|pane| pane.active.clone()).filter(|tab| {
                let viewer = self.tabs.get(tab).map(|viewer| viewer.read(cx));
                !new_tab
                    && !opening.contains_key(tab)
                    && viewer.is_some_and(Viewer::can_reuse_for_open)
            });
            let tab = front.unwrap_or_else(|| {
                let tab = new_id("tab");
                model.insert(tab.clone(), pane.as_deref(), false);
                tab
            });
            model.activate(&tab);
            opening.insert(tab, state);
        }
        let mut directories = BTreeMap::new();
        let mut tabs = Vec::new();
        for pane in &model.panes {
            for tab in &pane.tabs {
                if let Some(state) = opening.remove(tab) {
                    let viewer = self.tabs.get(tab).map(|viewer| viewer.read(cx));
                    tabs.push(TabState {
                        tab_id: tab.clone(),
                        pane_id: Some(pane.id.clone()),
                        holders: viewer.map_or(0, |v| v.checkpoint_tab(tab, &pane.id, cx).holders),
                        ..state
                    });
                    continue;
                }
                let Some(viewer) = self.tabs.get(tab) else {
                    continue;
                };
                let mut state = viewer.read(cx).checkpoint_tab(tab, &pane.id, cx);
                if session::restarting_for_update(cx) {
                    let owner =
                        crate::assistant::chat::DocumentTab::of(tab.clone(), viewer.read(cx), cx);
                    state.chats = crate::assistant::runtime::kept_chats(&owner, cx).or(state.chats);
                }
                if let Some(shared) = viewer.read(cx).owner() {
                    let shared = shared.read(cx);
                    if let Some(directory) = shared.directory() {
                        directories.insert(tab.clone(), directory);
                    }
                    state.linked_to_tab_id = shared
                        .first_tab()
                        .filter(|first| *first != tab)
                        .map(str::to_owned);
                }
                if let Some(incoming) = self.incoming.get(tab) {
                    state.transfer_from = Some(incoming.from.clone());
                }
                if restoring && self.restoring.contains(tab) {
                    state.asks_password = viewer.read(cx).waiting_for_password();
                    state.opening = !state.asks_password;
                }
                tabs.push(state);
            }
        }
        let mut placement = self.placement.clone();
        placement.below = (self.below).filter(|_| session::restarting_for_update(cx));
        Stored {
            partial: false,
            directories,
            workspace: Workspace {
                native_placement: Some(placement),
                version: 1,
                captured_at: session::capture_time(cx),
                active_pane_id: Some(model.active_pane.clone()),
                active_tab_id: model.active_tab().cloned(),
                layout: Some(model.layout.clone()),
                sidebar_open: Some(self.sides.sidebar_open()),
                assistant_open: Some(self.sides.assistant_open()),
                panes: model
                    .panes
                    .iter()
                    .map(|pane| PaneState {
                        pane_id: pane.id.clone(),
                        tab_ids: pane.tabs.clone(),
                        active_tab_id: pane.active.clone(),
                    })
                    .collect(),
                tabs,
                not_reopened: None,
                restoring,
            },
        }
    }

    fn write_tagged(&mut self, tag: Option<&'static str>, cx: &mut Context<Self>) {
        self.write_checkpoint(tag, None, cx);
    }

    fn write_checkpoint(
        &mut self,
        tag: Option<&'static str>,
        written: Option<oneshot::Sender<bool>>,
        cx: &mut Context<Self>,
    ) {
        if !session::persists(cx) {
            // A session without a store (a diagnostic run) keeps no checkpoint, so a receipt has
            // nothing to wait for, as `checkpoints_written` answers. A tab move completes instead
            // of rolling back on a write that never happens.
            if let Some(written) = written {
                let _ = written.send(true);
            }
            return;
        }
        if !self.checkpoint_due {
            return;
        }
        self.checkpoint_due = false;
        let stored = self.capture(cx);
        // Unchanged apart from its time, and on disk: nothing to write.
        let mut key = stored.clone();
        key.workspace.captured_at = 0;
        let bytes = key.encode();
        if tag.is_none()
            && self.last_written.as_deref() == Some(&bytes)
            && !session::checkpoint_failed(&self.id, cx)
        {
            return;
        }
        self.last_written = Some(bytes);
        if session::logging(cx) {
            key.workspace.captured_at = stored.workspace.captured_at;
            for tab in &mut key.workspace.tabs {
                tab.chats = None;
            }
            session::log(
                json!({"event": "checkpoint", "window": self.id, "tag": tag,
                "checkpoint": serde_json::from_slice::<serde_json::Value>(&key.encode()).unwrap_or_default()}),
                cx,
            );
        }
        session::checkpoint(&self.id, stored, tag, written, cx);
    }

    pub(super) fn select_pane(&mut self, pane: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.active_pane != pane {
            self.model.activate_pane(pane);
            self.sync_chrome(window, cx);
            self.sync_menus(window, cx);
            self.schedule_checkpoint(cx);
            cx.notify();
        }
    }

    /// The leftmost strip starts at the window's edge: it also covers the `sidebar` below it.
    fn top_strips_element(
        &self,
        node: &Node,
        width: Pixels,
        sidebar: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            Node::Leaf { pane_id } => match self.model.pane(pane_id) {
                Some(pane) => self.pane_strip(&pane.clone(), width + sidebar, window, cx),
                None => div().into_any_element(),
            },
            Node::Split {
                orientation: Orientation::Vertical,
                first,
                ..
            } => self.top_strips_element(first, width, sidebar, window, cx),
            Node::Split {
                orientation: Orientation::Horizontal,
                ratio,
                first,
                second,
                ..
            } => {
                let theme = Theme::new(cx.global::<Settings>().active.dark);
                let (_, first_width, second_width) =
                    split_lengths(*ratio, width, [px(0.); 2], window);
                div()
                    .flex()
                    .flex_row()
                    .w_full()
                    .min_w_0()
                    .child(
                        div().flex_none().w(first_width + sidebar).min_w_0().child(
                            self.top_strips_element(first, first_width, sidebar, window, cx),
                        ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(window.pixel_snap(px(ui::Sash::GAP)))
                            .bg(theme.border),
                    )
                    .child(div().flex_1().min_w_0().child(self.top_strips_element(
                        second,
                        second_width,
                        px(0.),
                        window,
                        cx,
                    )))
                    .into_any_element()
            }
        }
    }

    fn pane_strip(
        &self,
        pane: &Pane,
        width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active_pane = pane.id == self.model.active_pane;
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let strings = settings.active.strings.clone();
        let scale = Look::of(cx).scale(window);
        // The top panes' strips are the title row of a drawn frame (`--pane-tab-start/end`).
        let (top, left_edge, right_edge) = self.shown_layout(window).edges(&pane.id);
        let strip_scope = top.then(|| {
            let workspace = cx.weak_entity();
            let pane_id = pane.id.clone();
            window.use_keyed_state(
                gpui::SharedString::from(format!("pane-strip-focus-{pane_id}")),
                cx,
                |window, cx| {
                    let handle = cx.focus_handle();
                    let subscription = window.on_focus_in(&handle, cx, move |window, cx| {
                        let _ = workspace.update(cx, |workspace, cx| {
                            workspace.select_pane(&pane_id, window, cx)
                        });
                    });
                    (handle, subscription)
                },
            )
        });
        let title_row = top && self.frame.drawn(window);
        let (reserve_start, reserve_end) = if title_row {
            self.frame.reserve(window)
        } else {
            (px(0.), px(0.))
        };
        let reserve_start = if left_edge { reserve_start } else { px(0.) };
        let reserve_end =
            pane_title_row_reserve_end(right_edge, reserve_end, self.assistant_reserve);
        // A narrow strip gives its free drag space, then width of the new-tab button, to its
        // controls, so they never lie over each other.
        let new_tab_width = px(tokens::TAB_NEW_WIDTH * scale);
        let beside_new_tab = px((2. * tokens::SPACE_SM + tokens::SPACE_3XL) * scale);
        let free = width - reserve_start - reserve_end - beside_new_tab;
        let given = (new_tab_width - free).clamp(px(0.), reserve_end.min(px(chrome::DRAG_SPACE)));
        let reserve_end = reserve_end - given;
        let new_tab_width = new_tab_width.min((free + given).max(px(tokens::TAB_CLOSE_SIZE)));
        let row = (chrome::ROW * scale).max(if title_row { chrome::ROW } else { 0. });
        // Every pane's shown tab looks shown. Only the front pane's joins the toolbar.
        let quiet = self.model.panes.len() > 1 && !active_pane;
        let only = pane.tabs.len() == 1;
        let pane_scroll = self.tab_scrolls.get(&pane.id).cloned();
        #[expect(clippy::disallowed_methods, reason = "to move: scroll")]
        let mut list = div()
            .id(gpui::SharedString::from(format!("tab-list-{}", pane.id)))
            .debug_selector(|| format!("tab-list-{}", pane.id))
            .role(Role::TabList)
            .aria_label(strings.text("tabs.tabListLabel").to_owned())
            .flex()
            .flex_shrink(1.)
            .min_w_0()
            .items_stretch()
            .overflow_x_scroll()
            .when_some(pane_scroll.as_ref(), |el, scroll| el.track_scroll(scroll))
            .pl(px(tokens::SPACE_3XL * scale))
            .pt(px(tokens::SPACE_3XS * scale));
        let mut previous_shown = true;
        let mut labels = Vec::with_capacity(pane.tabs.len());
        for tab in &pane.tabs {
            let Some(viewer) = self.tabs.get(tab) else {
                continue;
            };
            let shown = pane.active.as_deref() == Some(tab.as_str());
            let divider = !shown && !previous_shown;
            previous_shown = shown;
            let reader = viewer.read(cx);
            let mut title = reader.shown_title(cx);
            if title.is_empty() {
                title = strings.text("emptyState.start").to_owned();
            }
            let moving = self.moving(tab);
            let unsaved = reader.shows_unsaved(cx);
            // Stable's busy mark: another tab's document is being written or read as a whole (after 300 ms).
            let busy = !shown && reader.tab_busy_shown(cx);
            let working = crate::assistant::runtime::working(tab, reader, cx);
            let mut label = if moving {
                format!("{title} · {}", strings.text("tabs.moving"))
            } else {
                title.clone()
            };
            if working {
                label.push_str(&format!(
                    ", {}: {}",
                    strings.text("assistant.title"),
                    strings.text("assistant.working")
                ));
            }
            labels.push(label.clone());
            let id = tab.clone();
            let menu_id = tab.clone();
            let keyboard_id = tab.clone();
            let middle_down_id = tab.clone();
            let middle_up_id = tab.clone();
            let close_id = tab.clone();
            let drop_target = tab.clone();
            let tab_focus = self.tab_focuses.get(tab).cloned();
            let tab_scroll = pane_scroll.clone();
            let dragged = DraggedTab {
                tab: tab.clone(),
                title: title.clone(),
                view_on_own_edge: shown && (reader.shared().is_some() || pane.tabs.len() == 1),
            };
            let lifted = tab.clone();
            let workspace = cx.weak_entity();
            let group = gpui::SharedString::from(format!("tab-{tab}"));
            let close_size = px(tokens::TAB_CLOSE_SIZE * scale);
            // The close button's place: an unsaved tab shows a dot centered in
            // the exact same slot as the close icon so turning the dot into `×`
            // on save or hover never shifts either glyph.
            #[expect(clippy::disallowed_methods, reason = "to move: state")]
            let mark = if unsaved || busy {
                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .group_hover(group.clone(), |style| style.invisible())
                        .child(if busy {
                            ui::motion::icon("ph:circle-notch", px(14. * scale), theme.muted)
                                .into_any_element()
                        } else {
                            div()
                                .size(px(7. * scale))
                                .rounded_full()
                                .bg(theme.muted)
                                .into_any_element()
                        })
                        .into_any_element(),
                )
            } else {
                None
            };
            #[expect(clippy::disallowed_methods, reason = "to move: state")]
            let close_icon = div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path("ph:x")
                        .size(px(14. * scale))
                        .text_color(theme.dimmed)
                        .when(unsaved || busy, |icon| {
                            icon.invisible()
                                .group_hover(group.clone(), |style| style.visible())
                        }),
                );
            #[expect(clippy::disallowed_methods, reason = "to move: state")]
            let child = div()
                .id(group.clone())
                .group(group.clone())
                .debug_selector(|| format!("tab-{tab}"))
                .when_some(tab_focus.as_ref(), |el, handle| el.track_focus(handle))
                .keyboard_control(Role::Tab, theme)
                .aria_label(if unsaved {
                    format!("{label}, {}", strings.text("tabs.unsavedChanges"))
                } else {
                    label.clone()
                })
                .aria_selected(shown)
                // Its presses are its own, not the title row's.
                .occlude()
                .relative()
                .flex()
                .flex_shrink(1.)
                .items_center()
                .gap(px(tokens::SPACE_SM * scale))
                .min_w(px((tokens::TAB_CLOSE_SIZE
                    + tokens::SPACE_3XL
                    + tokens::SPACE_SM)
                    * 2.
                    * scale))
                .when(only, |tab| {
                    tab.max_w(px(if title_row { 608. } else { 288. } * scale))
                })
                .pl(px(tokens::SPACE_9XL * scale))
                .pr(px((tokens::TAB_CLOSE_SIZE
                    + tokens::SPACE_3XL
                    + tokens::SPACE_SM)
                    * scale))
                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                .text_color(theme.dimmed)
                .when(shown, |tab| {
                    tab.bg(theme.tab_shown)
                        .text_color(theme.text)
                        .rounded_t(px(tokens::CONTROL_RADIUS))
                })
                .when(shown && quiet, |tab| {
                    // The padding keeps the title on its line.
                    let gap = px(tokens::SPACE_SM * scale);
                    tab.rounded_b(px(tokens::CONTROL_RADIUS)).mb(gap).pt(gap)
                })
                .when(!shown, |button| {
                    button.control_states(
                        theme.strip.lifting(theme.text),
                        self.switching() == Some(tab),
                    )
                })
                .when(moving, |tab| tab.opacity(0.6))
                .when(divider, |tab| {
                    tab.child(
                        div()
                            .absolute()
                            .left_0()
                            .top(relative(0.28))
                            .bottom(relative(0.28))
                            .w(px(1.))
                            .bg(theme.tab_divider),
                    )
                })
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |workspace, event: &MouseDownEvent, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        workspace.middle_press = Some((middle_down_id.clone(), event.position));
                    }),
                )
                .on_mouse_up(
                    MouseButton::Middle,
                    cx.listener(move |workspace, event: &MouseUpEvent, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        if workspace.take_middle_click(&middle_up_id, event.position) {
                            workspace.close_tab(&middle_up_id, window, cx);
                        }
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |workspace, event: &MouseDownEvent, window, cx| {
                        window.prevent_default();
                        workspace.tab_menu(&menu_id, Some(event.position), window, cx);
                    }),
                )
                .when_some(tab_scroll, |el, scroll| {
                    el.on_scroll(cx.listener(move |_, event: &ScrollEvent, window, cx| {
                        if scroll_tab_strip(&scroll, event, window.line_height()) {
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
                })
                .on_key_down(
                    cx.listener(move |workspace, event: &KeyDownEvent, window, cx| {
                        let key = &event.keystroke;
                        let trigger = !event.is_held
                            && ((key.key == "f10"
                                && key.modifiers.shift
                                && !key.modifiers.control
                                && !key.modifiers.alt
                                && !key.modifiers.platform
                                && !key.modifiers.function)
                                || ((key.key == "menu" || key.key == "contextmenu")
                                    && !key.modifiers.modified()));
                        if trigger {
                            cx.stop_propagation();
                            workspace.tab_menu(&keyboard_id, None, window, cx);
                            return;
                        }
                        if key.modifiers.modified() {
                            return;
                        }
                        match key.key.as_str() {
                            "left" | "right" | "up" | "down" | "home" | "end" => {
                                if workspace.move_tab_focus(
                                    &keyboard_id,
                                    key.key.as_str(),
                                    window,
                                    cx,
                                ) {
                                    cx.stop_propagation();
                                }
                            }
                            "enter" | "space" if !event.is_held => {
                                cx.stop_propagation();
                                workspace.activate(&keyboard_id, window, cx);
                            }
                            _ => {}
                        }
                    }),
                )
                .on_click(
                    cx.listener(move |workspace, event: &ClickEvent, window, cx| {
                        workspace.activate(&id, window, cx);
                        if event.click_count() == 2
                            && event.standard_click()
                            && !cx.has_active_drag()
                            && workspace.model.panes.len() > 1
                        {
                            workspace.run(Action::MaximizePane, window, cx);
                        }
                    }),
                )
                // Lifting a tab brings it to the front (`useTabDragReorder` onDragStart).
                .on_drag(dragged, move |dragged, _, window, cx| {
                    let _ = workspace
                        .update(cx, |workspace, cx| workspace.activate(&lifted, window, cx));
                    cx.new(|cx| {
                        // Only the lifted tab's view owns this subscription.
                        // An external file drag has no such view.
                        let activation = cx.observe_window_activation(window, |_, window, cx| {
                            if !window.is_window_active() {
                                cx.stop_active_drag(window);
                            }
                        });
                        cx.on_release(move |_, _| drop(activation)).detach();
                        dragged.clone()
                    })
                })
                .drag_over::<DraggedTab>(move |style, _, _, _| style.bg(theme.strip.on))
                .on_drop(cx.listener({
                    let pane = pane.id.clone();
                    move |workspace, paths: &gpui::ExternalPaths, window, cx| {
                        workspace.open_dropped(paths.paths().to_vec(), &pane, window, cx)
                    }
                }))
                .on_drop(
                    cx.listener(move |workspace, dragged: &DraggedTab, window, cx| {
                        workspace.drop_on_tab(
                            &dragged.tab,
                            &drop_target,
                            window.mouse_position(),
                            window,
                            cx,
                        )
                    }),
                )
                .child({
                    let text = gpui::SharedString::from(format!("\u{2068}{title}\u{2069}"));
                    let (names, tab) = (self.shortened_tabs.clone(), tab.clone());
                    let measured = text.clone();
                    div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(text)
                        .child(
                            canvas(
                                move |bounds, window, _| {
                                    let style = window.text_style();
                                    let size = style.font_size.to_pixels(window.rem_size());
                                    let run = style.to_run(measured.len());
                                    let width = window
                                        .text_system()
                                        .shape_line(measured, size, &[run], None)
                                        .width;
                                    let shortened = width > bounds.size.width + px(0.5);
                                    if shortened {
                                        names.borrow_mut().insert(tab);
                                    } else {
                                        names.borrow_mut().remove(&tab);
                                    }
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        )
                })
                .app_tooltip_when(title.clone(), "", "", Duration::from_millis(800), {
                    // Read after the title above is measured.
                    let (names, tab) = (self.shortened_tabs.clone(), tab.clone());
                    move || names.borrow().contains(&tab)
                })
                .when(working, |tab| {
                    tab.child(div().text_color(theme.primary).child("…"))
                })
                .child(
                    div()
                        .absolute()
                        .right(px(tokens::SPACE_3XL * scale))
                        .top(px((row
                            - tokens::SPACE_3XS * scale
                            - tokens::TAB_CLOSE_SIZE * scale)
                            / 2.))
                        .when(!shown && !unsaved && !busy, |close| {
                            close
                                .invisible()
                                .group_hover(group.clone(), |s| s.visible())
                        })
                        .child(
                            ui::IconButton::custom(
                                gpui::SharedString::from(format!("close-{close_id}")),
                                strings.text("tabs.closeTab").to_owned(),
                                div()
                                    .relative()
                                    .size_full()
                                    .children(mark)
                                    .child(close_icon),
                            )
                            .size(close_size)
                            .radius(px(tokens::RADIUS_XS))
                            .states(theme.row)
                            .on_click(cx.listener(
                                move |workspace, _: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    workspace.close_tab(&close_id, window, cx)
                                },
                            )),
                        ),
                )
                .relative()
                .child({
                    let (workspace, tab) = (cx.entity(), tab.clone());
                    canvas(
                        move |bounds, _, cx| {
                            workspace.update(cx, |workspace, _| {
                                workspace.tab_bounds.insert(tab.clone(), bounds);
                            });
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                });
            list = list.child(child);
        }
        if let Some(shown) = pane.active.clone() {
            let room = [width, reserve_start, reserve_end, px(scale)];
            let place = TabPlace {
                shown,
                room,
                labels,
            };
            self.follow_shown_tab(pane, place, cx);
        }
        let pane_id = pane.id.clone();
        let new_tab = div()
            .debug_selector(|| format!("new-tab-{}", pane.id))
            .occlude()
            .flex_none()
            .self_center()
            .mx(px(tokens::SPACE_SM * scale))
            .child(
                ui::IconButton::new(
                    gpui::SharedString::from(format!("new-tab-{}", pane.id)),
                    "ph:plus",
                    strings.text("tabs.newTab").to_owned(),
                )
                .shortcut(Action::NewTab.hint())
                .width(new_tab_width)
                .height(px(row - 2. * tokens::TAB_NEW_BLOCK_INSET * scale))
                .icon_size(px(14. * scale))
                .radius(px(tokens::CONTROL_RADIUS))
                .icon_color(theme.dimmed)
                .states(theme.strip)
                .hover_fg(theme.text)
                .on_click(cx.listener(
                    move |workspace, _: &ClickEvent, window, cx| {
                        workspace.model.activate_pane(&pane_id);
                        workspace.run(Action::NewTab, window, cx)
                    },
                )),
            );

        let mut strip = div()
            .id(gpui::SharedString::from(format!("tabs-{}", pane.id)))
            .debug_selector(|| format!("tabs-{}", pane.id))
            .when_some(strip_scope.as_ref(), |el, scope| {
                el.track_focus(&scope.read(cx).0)
            })
            .flex()
            .flex_none()
            .items_stretch()
            .w_full()
            .min_w_0()
            .h(px(row.round()))
            .pl(reserve_start)
            .pr(reserve_end)
            .bg(theme.tab_bar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_stretch()
                    .child(list)
                    .child(new_tab),
            );
        if title_row {
            strip = chrome::drag_area(strip, &self.title_drag);
        } else {
            let down_pane = pane.id.clone();
            let click_pane = pane.id.clone();
            strip = strip
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |workspace, _, window, _| {
                        workspace.empty_strip_down =
                            (!window.default_prevented()).then(|| down_pane.clone());
                    }),
                )
                .on_click(
                    cx.listener(move |workspace, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2
                            && event.standard_click()
                            && workspace.empty_strip_down.take().as_deref()
                                == Some(click_pane.as_str())
                        {
                            workspace.model.activate_pane(&click_pane);
                            workspace.run(Action::NewTab, window, cx);
                        }
                    }),
                );
        }
        let drop_pane = pane.id.clone();
        strip = strip.on_drop(cx.listener(
            move |workspace, paths: &gpui::ExternalPaths, window, cx| {
                workspace.open_dropped(paths.paths().to_vec(), &drop_pane, window, cx)
            },
        ));
        let strip_pane = pane.id.clone();
        strip = strip.on_drop(
            cx.listener(move |workspace, dragged: &DraggedTab, window, cx| {
                workspace.drop_on_strip(&dragged.tab, &strip_pane, window, cx)
            }),
        );
        strip.into_any_element()
    }

    fn pane_element(
        &self,
        pane: &Pane,
        mut size: gpui::Size<Pixels>,
        strip: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Focus can enter the reader without a mouse event. Keep the focused
        // control in place while changing panes.
        let workspace = cx.weak_entity();
        let pane_id = pane.id.clone();
        let scope = window.use_keyed_state(
            gpui::SharedString::from(format!("pane-focus-{pane_id}")),
            cx,
            |window, cx| {
                let handle = cx.focus_handle();
                let subscription = window.on_focus_in(&handle, cx, move |window, cx| {
                    let _ = workspace.update(cx, |workspace, cx| {
                        workspace.select_pane(&pane_id, window, cx)
                    });
                });
                (handle, subscription)
            },
        );
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let strings = settings.active.strings.clone();
        // Top-edge panes render their tab strips above the shared toolbar (Row 0);
        // lower panes in vertical splits keep their own strip above their content.
        let lower_strip = (strip > px(0.)).then(|| self.pane_strip(pane, size.width, window, cx));
        let pane_id = pane.id.clone();
        let capture_pane_id = pane.id.clone();
        size.height -= strip;
        let content = pane.active.as_ref().and_then(|tab| {
            if !self.moving(tab) {
                return self.tabs.get(tab).map(|viewer| {
                    viewer.update(cx, |viewer, _| viewer.set_pane(size));
                    // GPUI rebuilds accessibility nodes during prepaint only.
                    if window.is_a11y_active() {
                        viewer.clone().into_any_element()
                    } else {
                        viewer
                            .clone()
                            .cached(gpui::StyleRefinement::default().size_full())
                            .into_any_element()
                    }
                });
            }
            let message = strings.text("tabs.moving").to_owned();
            Some(
                div()
                    .id("moving-tab")
                    .message(Voice::Status, message.clone())
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.muted)
                    .child(message)
                    .into_any_element(),
            )
        });
        div()
            .id(gpui::SharedString::from(format!("pane-{}", pane.id)))
            .role(Role::Group)
            .track_focus(&scope.read(cx).0)
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .capture_any_mouse_down(cx.listener(
                move |workspace, event: &MouseDownEvent, window, cx| {
                    if matches!(event.button, MouseButton::Left | MouseButton::Right) {
                        workspace.select_pane(&capture_pane_id, window, cx);
                    }
                },
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |workspace, _: &MouseDownEvent, window, cx| {
                    workspace.select_pane(&pane_id, window, cx);
                    window.prevent_default();
                }),
            )
            // Fullscreen is Stable's Zen mode: the page without its chrome.
            .children(lower_strip)
            .child(
                div()
                    .debug_selector(|| format!("content-{}", pane.id))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .children(content)
                    .children(self.drop_zone(&pane.id, theme, cx))
                    .when(pane.id == self.model.active_pane, |content| {
                        content.children(crate::assistant::panel::guide_dialog(window, cx))
                    }),
            )
            .into_any_element()
    }

    /// While a tab is dragged, a pane's content takes it: an outer quarter previews and makes a split.
    fn drop_zone(&self, pane: &str, theme: Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !cx.has_active_drag() || !self.model.can_split_pane(pane) {
            return None;
        }
        let (hover, drop) = (pane.to_owned(), pane.to_owned());
        let preview = self
            .split_preview
            .as_ref()
            .filter(|(target, _)| target == pane)
            .map(|(_, direction)| {
                let preview_pane = pane.to_owned();
                let half = div()
                    .debug_selector(move || format!("drop-preview-{preview_pane}"))
                    .absolute()
                    .bg(theme.primary.opacity(0.14))
                    .border_2()
                    .border_color(theme.primary)
                    .rounded(px(tokens::RADIUS_MD));
                match direction {
                    Direction::Left => half.left_0().top_0().bottom_0().w(relative(0.5)),
                    Direction::Right => half.right_0().top_0().bottom_0().w(relative(0.5)),
                    Direction::Up => half.left_0().right_0().top_0().h(relative(0.5)),
                    Direction::Down => half.left_0().right_0().bottom_0().h(relative(0.5)),
                }
            });
        Some(
            div()
                .id(gpui::SharedString::from(format!("drop-{pane}")))
                .absolute()
                .inset_0()
                .on_drag_move::<DraggedTab>(cx.listener(
                    move |workspace, event: &gpui::DragMoveEvent<DraggedTab>, _, cx| {
                        let point = event.event.position;
                        let edge = event
                            .bounds
                            .contains(&point)
                            .then(|| edge_at(event.bounds, point))
                            .flatten();
                        let next = match (edge, &workspace.split_preview) {
                            (Some(direction), _) => Some((hover.clone(), direction)),
                            (None, Some((target, _))) if *target == hover => None,
                            (None, current) => current.clone(),
                        };
                        if next != workspace.split_preview {
                            workspace.split_preview = next;
                            cx.notify();
                        }
                    },
                ))
                .on_drop(
                    cx.listener(move |workspace, dragged: &DraggedTab, window, cx| {
                        if let Some((target, direction)) = workspace.split_preview.take()
                            && target == drop
                        {
                            workspace.drop_on_edge(dragged, &target, direction, window, cx);
                        }
                        cx.notify();
                    }),
                )
                .children(preview)
                .into_any_element(),
        )
    }

    /// A tab dropped on another tab takes its place: within its pane as a reorder, in another pane
    /// before it when dropped on its left half and after it on its right half (W16).
    pub(super) fn drop_on_tab(
        &mut self,
        moved: &str,
        onto: &str,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(from), Some(to)) = (self.model.pane_of(moved), self.model.pane_of(onto)) else {
            return;
        };
        if moved == onto || self.moving(moved) {
            return;
        }
        if from.id == to.id {
            let tabs = &from.tabs;
            let a = tabs.iter().position(|t| t == moved).unwrap() as isize;
            let b = tabs.iter().position(|t| t == onto).unwrap() as isize;
            self.model.move_within(moved, b - a);
        } else {
            let after = self
                .tab_bounds
                .get(onto)
                .is_some_and(|bounds| position.x >= bounds.center().x);
            let pane = to.id.clone();
            let index = to
                .tabs
                .iter()
                .position(|t| t == onto)
                .map(|pos| pos + usize::from(after));
            self.model.move_to(moved, &pane, index);
        }
        self.moved(moved, window, cx);
    }

    /// Files dropped on a pane's strip or on its page open in that pane.
    fn open_dropped(
        &mut self,
        paths: Vec<PathBuf>,
        pane: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if crate::application::update::sealed(cx) {
            return;
        }
        if self
            .model
            .pane(pane)
            .and_then(|pane| pane.active.as_deref())
            .and_then(|tab| self.tabs.get(tab))
            .is_some_and(|viewer| !viewer.read(cx).accepts_input())
        {
            return;
        }
        cx.stop_propagation();
        self.select_pane(pane, window, cx);
        window.activate_window();
        if let Some(handle) = WorkspaceHandle::of(window.window_handle()) {
            crate::application::submit_in_pane(
                paths,
                crate::application::OpenTarget {
                    window: handle,
                    pane: pane.to_owned(),
                },
                cx,
            );
        } else {
            crate::application::submit(paths, cx);
        }
    }

    /// A tab dropped on a strip's free space goes to the end of that pane.
    fn drop_on_strip(
        &mut self,
        moved: &str,
        pane: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.moving(moved) || self.model.pane_of(moved).is_some_and(|p| p.id == pane) {
            return;
        }
        if self.model.move_to(moved, pane, None) {
            self.moved(moved, window, cx);
        }
    }

    /// A tab dropped on a pane's edge splits that pane. On its own pane's edge, a shown linkable
    /// PDF (or a pane's only tab) opens a second view there; any other tab moves into the new pane.
    fn drop_on_edge(
        &mut self,
        dragged: &DraggedTab,
        pane: &str,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.model.pane_of(&dragged.tab).map(|p| p.id.clone()) else {
            return;
        };
        if self.moving(&dragged.tab) {
            return;
        }
        if source == pane && dragged.view_on_own_edge {
            self.model.activate(&dragged.tab);
            let linked = self
                .tabs
                .get(&dragged.tab)
                .is_some_and(|viewer| viewer.read(cx).shared().is_some());
            self.split_pane(pane, direction, linked, window, cx);
            return;
        }
        let Some(target) = self.model.split_pane(pane, direction) else {
            return;
        };
        self.model.move_to(&dragged.tab, &target, None);
        self.moved(&dragged.tab, window, cx);
    }

    fn moved(&mut self, tab: &str, window: &mut Window, cx: &mut Context<Self>) {
        session::log(
            json!({"event": "tab-moved", "tab": tab,
            "panes": self.model.panes.iter().map(|p| &p.tabs).collect::<Vec<_>>()}),
            cx,
        );
        self.activate(tab, window, cx);
        self.sync_context(cx);
    }

    /// `size` is what `node` fills: every split and view is laid out for the frame it is in.
    /// `strip` is the height of the tab strip above its top panes, zero in the title row's.
    fn node_element(
        &self,
        node: &Node,
        size: gpui::Size<Pixels>,
        strip: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            Node::Leaf { pane_id } => match self.model.pane(pane_id) {
                Some(pane) => self.pane_element(&pane.clone(), size, strip, window, cx),
                None => div().into_any_element(),
            },
            Node::Split {
                id,
                orientation,
                ratio,
                first,
                second,
            } => {
                let horizontal = *orientation == Orientation::Horizontal;
                let axis = if horizontal { size.width } else { size.height };
                let strips = if horizontal {
                    [px(0.); 2]
                } else {
                    [strip, lower_strip_height(window, cx)]
                };
                let second_strip = if horizontal { strip } else { strips[1] };
                let (available_size, first_length, second_length) =
                    split_lengths(*ratio, axis, strips, window);
                let (mut first_size, mut second_size) = (size, size);
                if horizontal {
                    first_size.width = first_length;
                    second_size.width = second_length;
                } else {
                    first_size.height = first_length;
                    second_size.height = second_length;
                }
                // The divider reaches further over a page, but never over the thumb of its bar.
                let bar_above = !horizontal
                    && first.panes_at_foot().iter().any(|pane| {
                        let active = self.model.pane(pane).and_then(|pane| pane.active.as_ref());
                        active
                            .and_then(|tab| self.tabs.get(tab))
                            .is_some_and(|viewer| viewer.read(cx).has_bar_at_foot())
                    });
                let above = if bar_above {
                    ui::SashAdjacent::Scrollbar
                } else {
                    ui::SashAdjacent::Page
                };
                let entity = cx.entity();
                let split = id.clone();
                let orientation = *orientation;
                let bounds = canvas(
                    move |bounds, _, cx| {
                        entity.update(cx, |workspace, _| {
                            workspace
                                .split_bounds
                                .insert(split.clone(), (orientation, bounds, strips));
                        })
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full();
                let first = div()
                    .flex_none()
                    .when(horizontal, |d| d.w(first_length).h_full())
                    .when(!horizontal, |d| d.h(first_length).w_full())
                    .min_w_0()
                    .min_h_0()
                    .child(self.node_element(first, first_size, strip, window, cx));
                let second = div().flex_1().min_w_0().min_h_0().child(self.node_element(
                    second,
                    second_size,
                    second_strip,
                    window,
                    cx,
                ));
                let sash_axis = if horizontal {
                    gpui::Axis::Horizontal
                } else {
                    gpui::Axis::Vertical
                };
                let (min_ratio, max_ratio) = Node::split_ratio_bounds(available_size);
                let strip_px = f32::from(strips[0]);
                let min_px = strip_px + (min_ratio * available_size) as f32;
                let max_px = strip_px + (max_ratio * available_size) as f32;
                let default_px = strip_px + (0.5 * available_size) as f32;
                let split_id = id.clone();
                let workspace = cx.entity();
                let divider = ui::Sash::new(
                    gpui::SharedString::from(format!("divider-{id}")),
                    cx.global::<Settings>()
                        .active
                        .strings
                        .text("menu.resizeEditorPanes")
                        .to_owned(),
                    sash_axis,
                    f32::from(first_length),
                    ui::SashPanel::Before,
                    if horizontal {
                        [ui::SashAdjacent::Scrollbar, ui::SashAdjacent::Panel]
                    } else {
                        [above, ui::SashAdjacent::Tabs]
                    },
                    f32::from(first_length),
                    min_px..=max_px,
                    default_px,
                    move |next_px, change, _, cx| {
                        workspace.update(cx, |workspace, cx| {
                            if available_size <= 0.0 {
                                return;
                            }
                            let next_ratio = if (next_px - default_px).abs() < 0.01
                                && change == ui::SashChange::Finished
                            {
                                0.5
                            } else {
                                Node::clamp_ratio_for_size(
                                    f64::from(next_px - strip_px) / available_size,
                                    available_size,
                                )
                            };
                            workspace.model.layout.set_ratio(&split_id, next_ratio);
                            if change == ui::SashChange::Finished {
                                workspace.schedule_checkpoint(cx);
                            }
                            cx.notify();
                        });
                    },
                );
                div()
                    .relative()
                    .flex()
                    .when(horizontal, |d| d.flex_row())
                    .when(!horizontal, |d| d.flex_col())
                    .size_full()
                    .child(bounds)
                    .child(first)
                    .child({
                        // The same whole device pixels `split_lengths` leaves free.
                        let gap = window.pixel_snap(px(ui::Sash::GAP));
                        let placeholder = ui::Sash::placeholder(sash_axis);
                        if horizontal {
                            placeholder.w(gap)
                        } else {
                            placeholder.h(gap)
                        }
                    })
                    .child(second)
                    .child(divider)
                    .into_any_element()
            }
        }
    }
}

/// Keeps each scroll with what it began on.
fn scroll_keeper() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_, (), window, _| {
            window.on_mouse_event(|_: &gpui::MouseDownEvent, _, _, _| {
                evb_pointer::SCROLL_ENDED.set(true);
            });
            window.on_mouse_event(|event: &gpui::ScrollEvent, phase, window, cx| {
                if phase.capture() {
                    crate::viewport::wheel::route(event, window, cx);
                }
            });
        },
    )
    .absolute()
    .size_0()
}

pub(crate) fn navigate_tab(event: &KeyDownEvent, window: &mut Window, cx: &mut App) {
    let m = event.keystroke.modifiers;
    if event.keystroke.key == "tab" && !m.control && !m.platform && !m.alt && !m.function {
        crate::ui::WindowOverlays::arm_tooltips(window, cx);
        if m.shift {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        cx.stop_propagation();
    }
}

impl Render for WorkspaceWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        first_frame::record(&cx.entity(), window, cx);
        self.redraw_after_focus(window, cx);
        while let Some(opening) = self.opening.pop_front_if(|o| o.pending.strong_count() == 0) {
            if let Some(entry) = opening.closed {
                session::push_closed_tab(entry, cx);
            }
            if opening.source.is_some() {
                self.remove_tab(&opening.id, window, cx);
            } else {
                self.focus_active(window, cx);
                self.sync_context(cx);
                self.reconcile_tab_lifecycle(cx);
            }
        }
        // Before the chrome is built, so it names a document on the frame it appears.
        let mut cache_chrome = !window.is_a11y_active();
        for viewer in self.tabs.values() {
            cache_chrome &= !viewer.update(cx, |viewer, cx| viewer.commit_open_if_ready(cx));
        }
        while let Some(opening) = self.opening.front() {
            let target = self
                .model
                .pane_of(opening.source.as_ref().unwrap_or(&opening.id))
                .map(|p| p.id.clone());
            let Some((previous, _)) = self.pane_viewer(target.as_deref()) else {
                break;
            };
            if (opening.hold.is_some() || opening.source.is_none())
                && !self.prepare_opening(&opening.id, opening.source.as_deref(), window, cx)
            {
                break;
            }
            let opening = self.opening.pop_front().unwrap();
            let id = opening.id;
            cache_chrome = false;
            cx.refresh_windows();
            let show = !opening.background
                && !self.active_viewer().is_some_and(|v| {
                    let v = v.read(cx);
                    v.deciding_close().is_some() || v.modal_open(cx)
                });
            if opening.source.is_some() {
                self.model.insert(id.clone(), target.as_deref(), show);
                if show && target.is_none() {
                    self.close_vacant_tab(&previous, window, cx);
                }
            }
            if !show {
                self.sync_context(cx);
                self.reconcile_tab_lifecycle(cx);
                self.schedule_checkpoint(cx);
                continue;
            }
            self.show_tab(&id, window, cx);
            if let Some(command) = opening.command {
                self.run_tab_command(&id, command, window, cx);
            }
        }
        self.sync_title(window, cx);
        self.reconcile_maximized_pane();
        self.tab_focuses.retain(|id, _| self.tabs.contains_key(id));
        for tab in self.tabs.keys() {
            self.tab_focuses
                .entry(tab.clone())
                .or_insert_with(|| cx.focus_handle().tab_stop(true));
        }
        self.tab_scrolls
            .retain(|pane_id, _| self.model.pane(pane_id).is_some());
        self.tab_shown
            .get_mut()
            .retain(|pane_id, _| self.model.pane(pane_id).is_some());
        for pane in &self.model.panes {
            self.tab_scrolls.entry(pane.id.clone()).or_default();
        }
        if !cx.has_active_drag() {
            self.split_preview = None;
        }
        self.sync_chrome(window, cx);
        self.sync_menus(window, cx);
        self.sync_toasts(window, cx);
        let sealed = crate::application::update::sealed(cx);
        let can_cancel_seal = sealed && crate::application::update::Command::Cancel.enabled(cx);
        if sealed {
            if self.seal_return.is_none() {
                self.seal_return = Some(window.focused(cx).filter(|h| h != &self.seal_focus));
            }
            if !self.seal_focus.is_focused(window) {
                window.focus(&self.seal_focus, cx);
            }
        } else if let Some(prior) = self.seal_return.take()
            && (self.seal_focus.is_focused(window) || window.focused(cx).is_none())
        {
            match prior {
                Some(handle) => window.focus(&handle, cx),
                None => self.focus_active(window, cx),
            }
        }
        let active_settings = &cx.global::<Settings>().active;
        let theme = Theme::new(active_settings.dark);
        let scale = Look::of(cx).scale(window);
        let zen = shell::fullscreen(window);
        let layout = self.shown_layout(window);
        // The assistant sits beside the panes below the shared toolbar; Row 0
        // reserves the matching right-end width so top tab strips align with
        // the panes underneath and clear drawn caption controls.
        let assistant = (!zen
            && self
                .active_viewer()
                .is_some_and(|viewer| viewer.read(cx).assistant_shown(cx)))
        .then(|| {
            crate::assistant::panel::mount(
                self.model.active_tab().cloned(),
                self.active_viewer().cloned(),
                window,
                cx,
            )
        })
        .flatten();
        self.assistant_reserve = assistant.as_ref().map_or(px(0.), |(_, width)| *width);
        let assistant = assistant.map(|(panel, _)| {
            div()
                .flex()
                .flex_col()
                .h_full()
                .child(div().flex_1().min_h_0().child(panel))
                .into_any_element()
        });
        let mut body = ui::content_size(window);
        body.width -= self.assistant_reserve;
        if !zen {
            let strip = (chrome::ROW * scale).max(if self.frame.drawn(window) {
                chrome::ROW
            } else {
                0.
            });
            for bar in [
                strip,
                tokens::TOOLBAR_ROW_HEIGHT * scale,
                tokens::STATUSBAR_HEIGHT * scale,
            ] {
                body.height -= window.pixel_snap(px(bar.round()));
            }
        }
        let sidebar = self
            .chrome
            .place_sidebar(body, layout.columns(), window, cx);
        body.width -= sidebar;
        let top_strip = (!zen).then(|| {
            let drawn = self.frame.drawn(window);
            let row = (chrome::ROW * scale).max(if drawn { chrome::ROW } else { 0. });
            let (_, end) = self.frame.reserve(window);
            let assistant_stub = (self.assistant_reserve > px(0.)).then(|| {
                let stub = div()
                    .id("assistant-title-row")
                    .flex_none()
                    .w(self.assistant_reserve)
                    .h(px(row.round()))
                    .bg(theme.tab_bar);
                if drawn && end > px(0.) {
                    chrome::drag_area(stub, &self.title_drag).into_any_element()
                } else {
                    stub.into_any_element()
                }
            });
            div()
                .id("workspace-top-strip")
                .debug_selector(|| "workspace-top-strip".to_owned())
                .flex()
                .flex_none()
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(self.top_strips_element(&layout, body.width, sidebar, window, cx)),
                )
                .children(assistant_stub)
        });
        let shown_pane = |cx: &App| self.active_viewer().map(|viewer| viewer.read(cx).pane());
        let old_pane = shown_pane(cx);
        let panes = self.node_element(&layout, body, px(0.), window, cx);
        let (mut node, mut first) = (&layout, body.width);
        while let Node::Split {
            orientation: Orientation::Horizontal,
            ratio,
            first: left,
            ..
        } = node
        {
            first = split_lengths(*ratio, first, [px(0.); 2], window).1;
            node = left;
        }
        let panes = self.chrome.with_sidebar(panes, first, window, cx);
        // The bars name the active document and show the zoom, which follows pane size.
        cache_chrome &= shown_pane(cx) == old_pane;
        let shared_toolbar = if zen {
            // In fullscreen `SharedToolbar::render` yields only the active viewer's
            // deferred menu overlay (or `Empty`) with zero layout height, keeping its
            // viewer subscription live so command search paints immediately.
            self.chrome.toolbar().clone().into_any_element()
        } else {
            let cacheable = self
                .active_viewer()
                .is_none_or(|viewer| viewer.read(cx).toolbar_cacheable(cx));
            if cache_chrome && cacheable {
                self.chrome
                    .toolbar()
                    .clone()
                    .cached(
                        gpui::StyleRefinement::default()
                            .flex_none()
                            .w_full()
                            .h(px((tokens::TOOLBAR_ROW_HEIGHT * scale).round())),
                    )
                    .into_any_element()
            } else {
                self.chrome.toolbar().clone().into_any_element()
            }
        };
        let shared_status_bar = (!zen).then(|| {
            let status_bar = self.chrome.status_bar().clone();
            if cache_chrome {
                status_bar
                    .cached(
                        gpui::StyleRefinement::default()
                            .flex_none()
                            .w_full()
                            .h(px((tokens::STATUSBAR_HEIGHT * scale).round())),
                    )
                    .into_any_element()
            } else {
                status_bar.into_any_element()
            }
        });
        let overlays = self.caption_overlays(theme, window, cx);
        let workspace_body = ui::dialog::modal_host(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(div().flex_1().min_w_0().size_full().child(panes))
                .children(assistant),
            window,
            cx,
        );
        let root = div()
            .id("workspace")
            .relative()
            .when(crate::application::update::start_is_open(cx), |root| {
                root.child(
                    canvas(
                        |_, _, _| (),
                        |_, (), _, cx| crate::application::update::window_painted(cx),
                    )
                    .absolute()
                    .size_0(),
                )
            })
            .key_context("Workspace")
            .capture_key_up(
                cx.listener(|workspace, event, _, cx| workspace.chrome.scan_key_up(event, cx)),
            )
            .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, window, cx| {
                if crate::application::update::sealed(cx) {
                    cx.stop_propagation();
                    return;
                }
                let stroke = &event.keystroke;
                let m = stroke.modifiers;
                if stroke.key == "tab" {
                    navigate_tab(event, window, cx);
                } else if stroke.key == "f8"
                    && !m.modified()
                    && workspace
                        .toasts
                        .update(cx, |toasts, cx| toasts.focus(window, cx))
                {
                    cx.stop_propagation();
                }
            }))
            // GPUI 0.3 hovers nothing after a key press until the mouse moves, and does not count a
            // file drag as a move, so the drop would find no target. Remove with a GPUI release
            // that contains https://github.com/zed-industries/gpui/pull/323.
            .on_drag_move::<gpui::ExternalPaths>(
                |drag: &gpui::DragMoveEvent<gpui::ExternalPaths>, window, cx| {
                    if window.last_input_was_keyboard() {
                        let event = gpui::PlatformInput::MouseMove(drag.event.clone());
                        window.defer(cx, |window, cx| {
                            window.dispatch_event(event, cx);
                        });
                    }
                },
            )
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.chrome)
            .text_color(theme.text);

        macro_rules! on_viewer_actions {
            ($el:expr, $( $act:ty => $cmd:expr ),* $(,)?) => {{
                let mut el = $el;
                $(
                    el = el.on_action(cx.listener(|w, _: &$act, window, cx| {
                        w.dispatch_viewer_action($cmd, Origin::Platform, window, cx);
                    }));
                )*
                el
            }};
        }

        let root = on_viewer_actions!(
            root,
            commands::Open => Action::Reader(Command::OpenFile),
            commands::Preferences => Action::Reader(Command::Settings),
            commands::Fullscreen => Action::Reader(Command::Fullscreen),
            commands::Close => Action::Close,
            commands::ClearRecent => Action::ClearRecent,
            commands::Save => Action::Reader(Command::Save),
            commands::SaveAs => Action::Reader(Command::SaveAs),
            commands::Print => Action::Reader(Command::Print),
            commands::PrintCurrentPage => Action::Reader(Command::PrintCurrentPage),
            commands::ExportDocx => Action::Reader(Command::ExportDocx),
            commands::ExportPdf => Action::ExportPdf,
            commands::ExportImages => Action::ExportImages,
            commands::ExportTiff => Action::ExportTiff,
            commands::ConvertDjvu => Action::ConvertDjvu,
            commands::RepairAndSave => Action::RepairAndSave,
            commands::OptimizePdf => Action::Reader(Command::OptimizePdfForInteraction),
            commands::CombineFiles => Action::CombineFiles,
            commands::TaskManager => Action::TaskManager,
            commands::Find => Action::Find,
            commands::PageNavigation => Action::Reader(Command::PageNavigation),
            commands::FirstPage => Action::FirstPage,
            commands::LastPage => Action::LastPage,
            commands::PreviousPage => Action::PreviousPage,
            commands::NextPage => Action::NextPage,
            commands::ZoomIn => Action::Reader(Command::Zoom),
            commands::ZoomOut => Action::ZoomOut,
            commands::ActualSize => Action::Reader(Command::ActualSize),
            commands::FitWidth => Action::Reader(Command::FitWidth),
            commands::FitHeight => Action::Reader(Command::FitHeight),
            commands::RightToLeftPages => Action::RightToLeftPages,
            commands::EqualizePageWidths => Action::EqualizePageWidths,
            commands::HideMargins => Action::HideMargins,
            commands::ZoomToArea => Action::ZoomToArea,
            commands::SelectDrawings => Action::SelectDrawings,
            commands::ContinuousScroll => Action::Reader(Command::ContinuousScroll),
            commands::CycleViewMode => Action::Reader(Command::ViewMode),
            commands::ViewModeSingle => Action::ViewModeSingle,
            commands::ViewModeFacing => Action::ViewModeFacing,
            commands::ViewModeFacingFirstSingle => Action::ViewModeFacingFirstSingle,
            commands::RotateViewClockwise => Action::RotateRight,
            commands::RotateViewCounterclockwise => Action::RotateLeft,
            commands::DragMode => Action::Reader(Command::DragMode),
            commands::TextSelect => Action::Reader(Command::TextSelect),
            commands::CaptureRegion => Action::Reader(Command::CaptureRegion),
            commands::ToggleAnnotations => Action::Edit,
            commands::QuickNote => Action::Reader(Command::QuickNote),
            commands::Highlight => Action::Highlight,
            commands::Underline => Action::Underline,
            commands::StrikeOut => Action::StrikeOut,
            commands::Squiggly => Action::Squiggly,
            commands::TextBox => Action::TextBox,
            commands::Draw => Action::Draw,
            commands::Rectangle => Action::Rectangle,
            commands::Circle => Action::Circle,
            commands::Line => Action::Line,
            commands::Arrow => Action::Arrow,
            commands::InsertImage => Action::Image,
            commands::PasteImage => Action::PasteImage,
            commands::DeleteAnnotation => Action::DeleteAnnotation,
            commands::InsertPagesBefore => Action::InsertPagesBefore,
            commands::InsertPagesAfter => Action::InsertPagesAfter,
            commands::InsertBlankPage => Action::InsertBlankPage,
            commands::AddWhiteboardPage => Action::AddWhiteboardPage,
            commands::RotatePagesClockwise => Action::RotatePagesClockwise,
            commands::RotatePagesCounterclockwise => Action::RotatePagesCounterclockwise,
            commands::Crop => Action::Reader(Command::Crop),
            commands::EqualizePageSizes => Action::EqualizePageSizes,
            commands::SplitPages => Action::SplitPages,
            commands::CombinePages => Action::CombinePages,
            commands::NumberPages => Action::NumberPages,
            commands::ExtractPages => Action::ExtractPages,
            commands::DeletePages => Action::DeletePages,
            commands::SetOpeningPage => Action::SetOpeningPage,
            commands::ResetOpeningPage => Action::ResetOpeningPage,
            commands::ScanCleanup => Action::Reader(Command::ScanCleanup),
            commands::Ocr => Action::Reader(Command::Ocr),
            commands::ToggleTextReview => Action::Reader(Command::ToggleTextReview),
            commands::AppMenu => Action::Menu,
            commands::SearchCommands => Action::SearchCommands,
            commands::NavigateBack => Action::Reader(Command::NavigateBack),
            commands::NavigateForward => Action::Reader(Command::NavigateForward),
            commands::ToggleSidebar => Action::Reader(Command::ToggleSidebar),
            commands::PenTabletMode => Action::PenTabletMode,
            commands::NewWhiteboard => Action::NewWhiteboard,
            commands::CopyPath => Action::CopyPath,
            commands::CopyAsParagraphs => Action::CopyAsParagraphs,
            // Focused `Field` elements consume these before they reach `Workspace`.
            field::SelectAll => Action::SelectAll,
            field::Copy => Action::Copy,
        );

        root.on_action(
            cx.listener(|w, _: &NewTab, window, cx| w.run_guarded(Action::NewTab, window, cx)),
        )
        .on_action(cx.listener(|w, _: &ReopenClosedTab, window, cx| {
            w.run_guarded(Action::ReopenClosedTab, window, cx)
        }))
        .on_action(
            cx.listener(|w, _: &NextTab, window, cx| w.run_guarded(Action::NextTab, window, cx)),
        )
        .on_action(cx.listener(|w, _: &PreviousTab, window, cx| {
            w.run_guarded(Action::PreviousTab, window, cx)
        }))
        .on_action(cx.listener(|w, _: &NewPaneRight, window, cx| {
            w.run_guarded(Action::NewPaneRight, window, cx)
        }))
        .on_action(cx.listener(|w, _: &NewPaneDown, window, cx| {
            w.run_guarded(Action::NewPaneDown, window, cx)
        }))
        .on_action(cx.listener(|w, _: &MoveTabToNewWindow, window, cx| {
            w.run_guarded(Action::MoveTabToNewWindow, window, cx)
        }))
        .on_action(cx.listener(|w, _: &MergeWindows, window, cx| {
            w.run_guarded(Action::MergeWindows, window, cx)
        }))
        .on_action(cx.listener(|w, _: &commands::ToggleAssistant, window, cx| {
            w.run_guarded(Action::ToggleAssistant, window, cx)
        }))
        .on_action(cx.listener(|w, _: &commands::MaximizePane, window, cx| {
            w.run_guarded(Action::MaximizePane, window, cx)
        }))
        .on_action(cx.listener(|w, _: &commands::CloseWindow, window, cx| {
            w.run_guarded(Action::CloseWindow, window, cx)
        }))
        .on_action(cx.listener(|_, _: &commands::Minimize, window, _| {
            window.minimize_window();
        }))
        // GPUI 0.3 dispatches actions per concrete TypeId with no untyped window
        // interceptor; window-only actions with no global fallback are unbound while sealed.
        .when(!sealed, |root| {
            root.on_action(cx.listener(|w, _: &field::Undo, window, cx| {
                if let Some(viewer) = w.active_viewer().cloned() {
                    viewer.update(cx, |viewer, cx| viewer.handle_undo_redo(false, window, cx));
                }
            }))
            .on_action(cx.listener(|w, _: &field::Redo, window, cx| {
                if let Some(viewer) = w.active_viewer().cloned() {
                    viewer.update(cx, |viewer, cx| viewer.handle_undo_redo(true, window, cx));
                }
            }))
            .on_action(cx.listener(|w, _: &field::Paste, window, cx| {
                if let Some(viewer) = w.active_viewer().cloned() {
                    viewer.update(cx, |viewer, cx| viewer.handle_paste(window, cx));
                }
            }))
            .on_action(cx.listener(|w, _: &field::NextMatch, _, cx| {
                if let Some(viewer) = w.active_viewer().cloned() {
                    viewer.update(cx, |viewer, cx| viewer.step_match(true, cx));
                }
            }))
            .on_action(cx.listener(|w, _: &field::PreviousMatch, _, cx| {
                if let Some(viewer) = w.active_viewer().cloned() {
                    viewer.update(cx, |viewer, cx| viewer.step_match(false, cx));
                }
            }))
            .on_action(cx.listener(|w, _: &commands::CloseOtherTabs, window, cx| {
                if let Some(tab) = w.chosen_tab().cloned() {
                    w.close_relative_tabs(&tab, true, window, cx);
                }
            }))
            .on_action(
                cx.listener(|w, _: &commands::CloseTabsToRight, window, cx| {
                    if let Some(tab) = w.chosen_tab().cloned() {
                        w.close_relative_tabs(&tab, false, window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|w, _: &commands::RevealInFolder, _, cx| {
                if let Some(tab) = w.chosen_tab() {
                    w.reveal_in_folder(tab, cx);
                }
            }))
            .on_action(cx.listener(|w, _: &SplitRight, window, cx| {
                w.split_linked_or_blank(Direction::Right, window, cx);
            }))
            .on_action(cx.listener(|w, _: &SplitDown, window, cx| {
                w.split_linked_or_blank(Direction::Down, window, cx);
            }))
            .on_action(cx.listener(|_, _: &commands::ZoomWindow, window, _| {
                window.zoom_window();
            }))
            .on_action(cx.listener(|w, action: &MoveTabToWindow, window, cx| {
                w.move_active_tab_to_window(action.window, window, cx);
            }))
            .on_action(cx.listener(|w, action: &MergeWindowInto, window, cx| {
                let target = session::workspaces(cx)
                    .into_iter()
                    .find(|h| h.window_id().as_u64() == action.window);
                if let Some(target) = target {
                    w.merge_into(target, window, cx);
                }
            }))
        })
        .on_mouse_up(
            MouseButton::Middle,
            cx.listener(|workspace, _, _, _| {
                workspace.middle_press = None;
            }),
        )
        .capture_key_down(cx.listener(|w, _, window, cx| {
            if !w.opening.is_empty()
                && field::focused_edit_state(window, cx).is_some_and(|f| f.can_paste)
            {
                for opening in &mut w.opening {
                    opening.background = opening.source.is_some();
                }
            }
        }))
        .child(scroll_keeper())
        .children(top_strip)
        .child(shared_toolbar)
        .child(workspace_body)
        .children(shared_status_bar)
        .children(overlays)
        .children(ui::menu_layer(&self.split_menu, window, cx))
        .child(ui::toast_layer(&self.toasts, cx))
        .when(sealed, |root| {
            let can_cancel = can_cancel_seal;
            root.child(
                gpui::deferred(
                    div()
                        .id("update-restart-cover")
                        .debug_selector(|| "update-restart-cover".to_owned())
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_any_mouse_down(|_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_mouse_up(MouseButton::Right, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_mouse_up(MouseButton::Middle, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_mouse_move(|_, _, cx| cx.stop_propagation())
                        .on_scroll(|_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_pinch(|_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_drop(|_: &gpui::ExternalPaths, _, cx| cx.stop_propagation())
                        .on_drop(|_: &DraggedTab, _, cx| cx.stop_propagation())
                        .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
                            if can_cancel && !event.is_held {
                                let key = event.keystroke.key.as_str();
                                let m = event.keystroke.modifiers;
                                if !m.modified() && key == "escape" {
                                    crate::application::update::perform(
                                        crate::application::update::Command::Cancel,
                                        cx,
                                    );
                                }
                            }
                            window.prevent_default();
                            cx.stop_propagation();
                        }))
                        .track_focus(&self.seal_focus),
                )
                .with_priority(300),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{pane_title_row_reserve_end, window_title};
    use gpui::px;

    #[cfg(windows)]
    #[test]
    #[cfg_attr(
        target_arch = "aarch64",
        ignore = "system windows take the front on the hosted ARM desktop; x64 asks the same code"
    )]
    fn restart_keeps_the_foreground_window() {
        for behind in ["0", "1"] {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "restart_focus_child", "--nocapture"])
                .env("EVB_RESTORE_BACKGROUND", behind)
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(42), "background={behind}");
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs its own native event loop"]
    fn restart_focus_child() {
        use super::*;
        use gpui::Empty;
        use gpui::WindowBounds::{Maximized, Windowed};
        use gpui_platform_windows::is_window_in_front;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow};
        let behind = std::env::var("EVB_RESTORE_BACKGROUND").unwrap() == "1";
        gpui_platform::application().run(move |cx| {
            cx.spawn(async move |cx| {
                let b = Bounds::new(point(px(60.), px(60.)), size(px(700.), px(480.)));
                let empty = |_: &mut Window, cx: &mut App| cx.new(|_| Empty);
                let front = cx.open_window(Default::default(), empty).await.unwrap();
                let cases = [Windowed(b), Maximized(b)];
                for &bounds in &cases[..if behind { 2 } else { 1 }] {
                    let opts = window_options(Frame::System, None, bounds, true);
                    let restored = cx.open_window(opts, empty).await.unwrap();
                    let inspect = |_: &mut Empty, w: &mut Window, _: &mut Context<Empty>| {
                        (w.is_visible(), w.is_maximized(), is_window_in_front(w))
                    };
                    let state = restored.update(cx, inspect).unwrap();
                    let mut class = [0; 128];
                    // SAFETY: the buffer is as long as said. Without a window the name is empty.
                    let length =
                        unsafe { GetClassNameW(GetForegroundWindow(), &mut class[0], 128) };
                    let owner = String::from_utf16_lossy(&class[..length as usize]);
                    let expected = (true, matches!(bounds, Maximized(_)), !behind);
                    assert_eq!(state, expected, "in front: {owner}");
                    let first = front.update(cx, inspect).unwrap().2;
                    assert_eq!(first, behind, "in front: {owner}");
                }
                std::process::exit(42);
            })
            .detach();
        });
    }

    #[gpui::test]
    fn closing_an_opening_restored_tab_settles_the_checkpoint(cx: &mut gpui::TestAppContext) {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opening.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let options = crate::viewport::Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: Duration::ZERO,
            edits: None,
            memory: None,
        };
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            crate::field::install(cx);
            crate::application::install_test_workspace(cx);
            crate::assistant::runtime::install_with(None, true, vec![], cx);
            session::install(
                Some(dir.path().to_owned()),
                Some(crate::store::Store::open(dir.path()).unwrap()),
                super::super::recent::Recent::load(None, false).unwrap(),
                options.clone(),
                (900., 672.),
                cx,
            );
        });
        cx.add_window_view(|window, cx| {
            let mut model = Model::new();
            model.insert("opening".into(), None, true);
            let seed = Seed::of(TabSeed {
                tab_id: Some("opening".into()),
                path: Some(path.clone()),
                ..TabSeed::default()
            });
            let mut workspace = WorkspaceWindow::new(
                options,
                model,
                vec![seed],
                Placement::initial(window.window_bounds(), None, cx),
                Some(new_id("window")),
                window,
                cx,
            );
            workspace.write_checkpoint_now(cx);
            assert!(
                Stored::decode(workspace.last_written.as_ref().unwrap())
                    .unwrap()
                    .unwrap()
                    .workspace
                    .restoring
            );
            assert_eq!(
                workspace.restart_state(cx),
                crate::viewport::RestartState::Busy
            );
            // Its file may never answer, and the tab has nothing to lose.
            for (scope, decision) in [
                (Scope::Window, Decision::Ready),
                (Scope::Quit, Decision::Ready),
                (Scope::UpdateRestart, Decision::Blocked),
            ] {
                assert_eq!(
                    workspace.prepare_close(scope, &Confirmations::default(), window, cx),
                    decision
                );
            }

            // Recovered work has not reached its view yet, so the view cannot ask about it. It stays in
            // the store for the next start, so only a close that leaves the app running waits for it.
            let edits = crate::pilot_edit::PilotEdit::new(path.clone(), None);
            edits.set_unplaced();
            let recovered =
                super::super::document::recovered(path.clone(), edits, Default::default(), cx);
            assert!(recovered.read(cx).dirty());
            let seed = Seed::of(TabSeed {
                path: Some(path.clone()),
                shared: Some(recovered),
                view: Some(crate::viewport::ViewState::from_checkpoint(
                    &crate::workspace::checkpoint::TabState::default(),
                )),
                ..TabSeed::default()
            });
            let unsaved = workspace.add(seed, false, window, cx);
            workspace.restoring.insert(unsaved.clone());
            let of_window = match cfg!(target_os = "macos") {
                true => Decision::Blocked,
                false => Decision::Ready,
            };
            for (scope, decision) in [
                (Scope::Window, of_window),
                (Scope::Quit, Decision::Ready),
                (Scope::UpdateRestart, Decision::Blocked),
            ] {
                assert_eq!(
                    workspace.prepare_close(scope, &Confirmations::default(), window, cx),
                    decision
                );
            }
            // So the message about a stopped quit names the tab that does hold it.
            let busy = workspace.add(Seed::blank(), false, window, cx);
            workspace.tabs[&busy].update(cx, |viewer, _| viewer.set_editor_busy_for_test(true));
            assert_eq!(
                workspace.prepare_close(Scope::Quit, &Confirmations::default(), window, cx),
                Decision::Blocked
            );
            workspace.present_blocked_close(Scope::Quit, window, cx);
            assert_eq!(workspace.model.active_tab(), Some(&busy));
            workspace.remove_tab(&busy, window, cx);
            workspace.remove_tab(&unsaved, window, cx);

            workspace.close_tab("opening", window, cx);
            assert_eq!(
                workspace.restart_state(cx),
                crate::viewport::RestartState::Ready
            );
            let checkpoint = workspace.last_written.clone().unwrap();
            let stored = Stored::decode(&checkpoint).unwrap().unwrap();
            assert!(!stored.workspace.restoring);
            assert!(
                stored
                    .workspace
                    .tabs
                    .iter()
                    .all(|tab| tab.tab_id != "opening")
            );
            workspace.on_tab_event("opening", &TabEvent::Ready { ok: true }, window, cx);
            assert_eq!(workspace.last_written.as_ref(), Some(&checkpoint));
            for scope in [Scope::Window, Scope::Quit, Scope::UpdateRestart] {
                assert_eq!(
                    workspace.prepare_close(scope, &Confirmations::default(), window, cx),
                    Decision::Ready
                );
            }
            let locked = workspace.add(Seed::blank(), false, window, cx);
            workspace.restoring.insert(locked.clone());
            let viewer = workspace.tabs[&locked].clone();
            viewer.update(cx, |viewer, cx| {
                viewer.show_password_for_test(path.clone(), true, window, cx)
            });
            assert_eq!(
                workspace.restart_state(cx),
                crate::viewport::RestartState::Busy
            );
            assert_eq!(
                workspace.prepare_close(Scope::Window, &Confirmations::default(), window, cx),
                Decision::Blocked
            );

            viewer.update(cx, |viewer, cx| {
                viewer.show_password_for_test(path.clone(), false, window, cx)
            });
            assert_eq!(
                workspace.restart_state(cx),
                crate::viewport::RestartState::Ready
            );
            for scope in [Scope::Window, Scope::Quit, Scope::UpdateRestart] {
                assert_eq!(
                    workspace.prepare_close(scope, &Confirmations::default(), window, cx),
                    Decision::Ready
                );
            }

            let page = crate::layout::PageBox {
                view_box: [0., 0., 612., 792.],
                rotation: 0,
                user_unit: 1.,
            };
            let opened = cx
                .global::<session::Session>()
                .readers
                .inert_pdf(path.clone(), page);
            let dirty = workspace.add(Seed::opened(Ok(opened)), false, window, cx);
            let mut draft =
                crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
            draft.text = "Recovered text".into();
            workspace.tabs[&dirty].update(cx, |viewer, cx| viewer.restore_note_for_test(draft, cx));
            assert_eq!(
                workspace.prepare_close(Scope::Window, &Confirmations::default(), window, cx),
                Decision::Prompted
            );
            assert!(viewer.read(cx).waiting_for_password());
            assert!(!workspace.capture(cx).workspace.restoring);
            // A typed password can open a document that stops the app.
            viewer.update(cx, |viewer, cx| {
                viewer.show_password_for_test(path.clone(), true, window, cx)
            });
            workspace.on_tab_event(&locked, &TabEvent::PasswordQuestion, window, cx);
            let written = |workspace: &WorkspaceWindow| {
                Stored::decode(workspace.last_written.as_ref().unwrap())
                    .unwrap()
                    .unwrap()
                    .workspace
                    .restoring
            };
            assert!(written(&workspace));
            viewer.update(cx, |viewer, cx| {
                viewer.show_password_for_test(path.clone(), false, window, cx)
            });
            workspace.on_tab_event(&locked, &TabEvent::PasswordQuestion, window, cx);
            assert!(!written(&workspace));
            workspace
        });
    }

    /// `appWindowTitle.test.ts`: the file name alone, trimmed, cut at whole
    /// characters to 60 UTF-16 units with an ellipsis; the product without one.
    #[test]
    fn the_title_is_the_file_name_cut_at_whole_characters() {
        let product = crate::version::product_name();
        assert_eq!(window_title(""), product);
        assert_eq!(window_title("  \t"), product);
        assert_eq!(window_title(" Book.pdf "), "Book.pdf");
        let exact = "a".repeat(60);
        assert_eq!(window_title(&exact), exact);
        let long = format!("{}.pdf", "b".repeat(70));
        assert_eq!(window_title(&long), format!("{}…", "b".repeat(59)));
        // A family emoji is 8 UTF-16 units: it is kept whole or left out.
        let family = "👨‍👩‍👧";
        let name = format!("{}{family}{family}.pdf", "c".repeat(52));
        assert_eq!(window_title(&name), format!("{}…", "c".repeat(52)));
        // Space before the cut is not kept before the ellipsis.
        let spaced = format!("{} {}", "d".repeat(58), "e".repeat(10));
        assert_eq!(window_title(&spaced), format!("{}…", "d".repeat(58)));
    }

    #[test]
    fn pane_title_row_reserve_end_accounts_for_assistant_column_width() {
        // Without the assistant (disabled or closed), the right-edge pane reserves full end space.
        assert_eq!(pane_title_row_reserve_end(true, px(680.), px(0.)), px(680.));
        // With the assistant open at its minimum width (324 px with sash), the pane still clears the menu bar.
        assert_eq!(
            pane_title_row_reserve_end(true, px(680.), px(324.)),
            px(356.)
        );
        // With the assistant expanded (388 px) under a wide DE/FR/RU menu bar (680 px),
        // the pane reserves the remaining 292 px so split buttons never cover the bar.
        assert_eq!(
            pane_title_row_reserve_end(true, px(680.), px(388.)),
            px(292.)
        );
        // On macOS (48 px end drag space < 388 px assistant), reservation clamps at 0.
        assert_eq!(pane_title_row_reserve_end(true, px(48.), px(388.)), px(0.));
        // Non-right-edge panes never reserve end space.
        assert_eq!(pane_title_row_reserve_end(false, px(680.), px(0.)), px(0.));
    }
}
