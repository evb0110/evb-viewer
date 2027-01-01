//! One shared toolbar, one status bar and one sidebar for a window (R17.1).
//!
//! All three entities observe only the active `Viewer` and rebind that single
//! subscription on pane or tab switch, so scrolling or changing a tool in one
//! pane never notifies `WorkspaceWindow` or re-renders inactive panes. Controls
//! bind directly to the active `Entity<Viewer>` through its own
//! `Context<Viewer>`, with no proxy or second command router.
use super::{
    PilotEdit, Source, Status, Viewer, Zoom,
    controls::status_bar::{SaveStatus, revision_file_bytes},
};
use crate::{
    field,
    shell::{commands::Focus, settings::Settings, theme::Theme},
    ui::tokens,
    workspace::navigation::Step,
};
use gpui::{
    AnyElement, App, AppContext, Context, Div, Entity, EntityId, IntoElement, ParentElement,
    Render, Size, Styled, Subscription, Window, div, prelude::*, px,
};
use std::path::PathBuf;
#[cfg(test)]
use std::{cell::Cell, rc::Rc};

/// Window-owned handle to the shared toolbar, status bar and sidebar entities.
#[derive(Clone)]
pub(crate) struct SharedChrome {
    toolbar: Entity<SharedToolbar>,
    status_bar: Entity<SharedStatusBar>,
    sidebar: Entity<SharedSidebar>,
}

impl SharedChrome {
    pub(crate) fn new(cx: &mut App) -> Self {
        let toolbar = cx.new(SharedToolbar::new);
        let status_bar = cx.new(SharedStatusBar::new);
        let sidebar = cx.new(|_| SharedSidebar::default());
        Self {
            toolbar,
            status_bar,
            sidebar,
        }
    }

    pub(crate) fn toolbar(&self) -> &Entity<SharedToolbar> {
        &self.toolbar
    }

    pub(crate) fn status_bar(&self) -> &Entity<SharedStatusBar> {
        &self.status_bar
    }

    pub(crate) fn viewer(&self, cx: &App) -> Option<Entity<Viewer>> {
        self.toolbar.read(cx).viewer.clone()
    }

    // The toolbar and reader are siblings. Capture release above both, even after a focus change.
    pub(crate) fn scan_key_up(&self, event: &gpui::KeyUpEvent, cx: &mut App) {
        if event.keystroke.key.as_str() == "c"
            && let Some(viewer) = self.viewer(cx)
        {
            viewer.update(cx, Viewer::scan_release_compare_original);
        }
    }

    /// Rebinds the bars and the sidebar to `next`. Switching away from a previous
    /// viewer commits its active inline editors on that viewer (never on `next`)
    /// and closes any open anchored menu.
    pub(crate) fn bind(&self, next: Option<Entity<Viewer>>, window: &mut Window, cx: &mut App) {
        let prev = self.toolbar.read(cx).viewer.clone();
        let same = match (&prev, &next) {
            (Some(a), Some(b)) => a.entity_id() == b.entity_id(),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        if let Some(prev) = prev {
            prev.update(cx, |viewer, cx| {
                viewer.leave_toolbar_transients(window, cx);
                viewer.leave_sidebar();
            });
        }
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_viewer(next.clone(), cx));
        self.toolbar
            .update(cx, |bar, cx| bar.set_viewer(next.clone(), cx));
        self.status_bar
            .update(cx, |bar, cx| bar.set_viewer(next, cx));
    }

    /// Places the sidebar in a window body of this size with `columns` of halves side by side, and
    /// returns the width it takes from them.
    pub(crate) fn place_sidebar(
        &self,
        body: Size<gpui::Pixels>,
        columns: usize,
        window: &Window,
        cx: &mut App,
    ) -> gpui::Pixels {
        self.sidebar.update(cx, |sidebar, cx| {
            // A tab on its way to another window leaves the sidebar as it is.
            if let Some(viewer) = &sidebar.viewer {
                let (shown, live, place) = {
                    let viewer = viewer.read(cx);
                    (
                        viewer.sidebar_shown(cx),
                        !viewer.without_sidebar(cx),
                        viewer.sidebar_place(body, columns, window, cx),
                    )
                };
                // Over a half without a document it would only be in the way.
                sidebar.place = Some(place).filter(|place| shown && (live || !place.overlay));
                if sidebar.place.is_none() || !live {
                    viewer.update(cx, |viewer, _| viewer.leave_sidebar());
                }
            }
            sidebar.place.map_or(px(0.0), |place| place.taken(window))
        })
    }

    /// The width the sidebar would take from one document in a window body of this size.
    pub(crate) fn sidebar_width(
        &self,
        body: Size<gpui::Pixels>,
        window: &Window,
        cx: &App,
    ) -> gpui::Pixels {
        let viewer = self.sidebar.read(cx).viewer.as_ref();
        viewer.map_or(px(0.0), |viewer| {
            let place = viewer.read(cx).sidebar_place(body, 1, window, cx);
            place.taken(window)
        })
    }

    /// The window body: the sidebar in its place and the halves beside or under it.
    pub(crate) fn with_sidebar(&self, halves: AnyElement, window: &Window, cx: &mut App) -> Div {
        let row = div().relative().flex().flex_row().size_full();
        let halves = div().flex_1().min_w_0().h_full().child(halves);
        let (place, viewer) = {
            let sidebar = self.sidebar.read(cx);
            (sidebar.place, sidebar.viewer.clone())
        };
        let Some(place) = place else {
            return row.child(halves);
        };
        let size = gpui::StyleRefinement::default()
            .flex_none()
            .h_full()
            .w(place.width);
        // GPUI rebuilds accessibility nodes during prepaint only.
        let column = if window.is_a11y_active() {
            div()
                .flex_none()
                .h_full()
                .w(place.width)
                .child(self.sidebar.clone())
                .into_any_element()
        } else {
            self.sidebar.clone().cached(size).into_any_element()
        };
        if !place.overlay {
            let edge = crate::ui::Sash::placeholder(gpui::Axis::Horizontal)
                .w(window.pixel_snap(px(crate::ui::Sash::GAP)));
            let grip =
                viewer.map(|viewer| viewer.update(cx, |viewer, cx| viewer.sidebar_grip(place, cx)));
            return row.child(column).child(edge).child(halves).children(grip);
        }
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        row.child(halves).child(
            div()
                .id("sidebar-overlay")
                .absolute()
                .inset_0()
                .flex()
                .flex_row()
                .occlude()
                .child(
                    div()
                        .flex_none()
                        .h_full()
                        .border_r_1()
                        .border_color(theme.border)
                        .shadow_lg()
                        .child(column),
                )
                .child(
                    div()
                        .id("sidebar-scrim")
                        .flex_1()
                        .h_full()
                        .bg(theme.scrim)
                        .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            if let Some(viewer) = &viewer {
                                viewer.update(cx, |viewer, cx| viewer.toggle_sidebar(window, cx));
                            }
                        }),
                ),
        )
    }

    #[cfg(test)]
    pub(crate) fn toolbar_renders(&self, cx: &App) -> usize {
        self.toolbar.read(cx).renders.get()
    }

    #[cfg(test)]
    pub(crate) fn status_bar_renders(&self, cx: &App) -> usize {
        self.status_bar.read(cx).renders.get()
    }

    #[cfg(test)]
    pub(crate) fn bound_viewer(&self, cx: &App) -> Option<Entity<Viewer>> {
        self.toolbar.read(cx).viewer.clone()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ZoomKey {
    FitWidth,
    FitHeight,
    Manual(u64),
}

impl From<Zoom> for ZoomKey {
    fn from(zoom: Zoom) -> Self {
        match zoom {
            Zoom::FitWidth => Self::FitWidth,
            Zoom::FitHeight => Self::FitHeight,
            Zoom::Manual(scale) => Self::Manual(scale.to_bits()),
        }
    }
}

/// Visual inputs last painted by `SharedToolbar`.
/// Owner: `SharedToolbar`; limit: 1 entry per window, cleared on viewer switch, settings change,
/// fullscreen, or whenever an overlay/editor/composition makes the toolbar uncacheable.
#[derive(PartialEq, Eq)]
struct ToolbarKey {
    pane: Size<gpui::Pixels>,
    viewport: (u64, u64),
    page: usize,
    total_pages: usize,
    widest_label: usize,
    page_label: Option<String>,
    zoom: ZoomKey,
    zoom_percent: i64,
    rotation: u16,
    status_opening: bool,
    keeping_start: bool,
    start_tool: bool,
    dialog_more_tools: bool,
    workspace_context: super::tab::WorkspaceContext,
    focus: Focus,
}

/// Visual inputs last painted by `SharedStatusBar`.
/// Owner: `SharedStatusBar`; limit: 1 entry per window, cleared on viewer switch, settings change,
/// fullscreen, or whenever review mode / missing revision size requires a fresh render.
#[derive(PartialEq, Eq)]
struct StatusBarKey {
    pane: Size<gpui::Pixels>,
    viewport: (u64, u64),
    is_start_tool: bool,
    has_document: bool,
    visual_pending: bool,
    file_path: Option<PathBuf>,
    title: Option<String>,
    revision_bytes: Option<u64>,
    zoom_percent: i64,
    save: SaveStatus,
}

impl Viewer {
    pub(super) fn pending_toolbar_page(&self) -> usize {
        if self.continuous
            && let Some(geometry) = &self.geometry
        {
            self.indicated_page(geometry, geometry.settled(self.scroll))
        } else {
            self.page
        }
    }

    fn pending_zoom_percent(&self, page: usize) -> i64 {
        if self.document.is_none() || matches!(self.status, Status::Opening) {
            return 0;
        }
        if !matches!(self.zoom, Zoom::Manual(_))
            && (self.viewport.0 <= 0.0 || self.viewport.1 <= 0.0)
        {
            return 0;
        }
        if let Some(shown) = self.margins.zoom_before {
            return shown;
        }
        (self.scale_for_target(page, self.viewport) * 100.0).round() as i64
    }

    pub(super) fn visual_chrome_focus(&self, page: usize, cx: &App) -> Focus {
        let kept = self.keeping_start_while_opening(cx);
        let document = self.document.as_ref().filter(|_| !kept);
        let edits = document.and_then(|doc| doc.edits.as_ref());
        let total_pages = self.pages().len();
        let (previous, next) = self.view_mode.turn_targets(page, total_pages);
        let visual_busy = self.visual_busy_shown(cx);
        let opening_now = !kept && matches!(self.status, Status::Opening);
        Focus {
            document: document.map(|doc| doc.id),
            pdf: document.is_some_and(|doc| matches!(doc.source, Source::Pdf(_))),
            whiteboard: document.is_some() && self.is_whiteboard(cx),
            editable: !kept
                && if visual_busy {
                    self.editable()
                } else {
                    self.can_edit_after_paging(cx)
                },
            can_annotate: !kept && self.can_annotate(),
            has_path: !kept && self.saved_path(cx).is_some(),
            tool: self.tool_in_hand(cx).map(super::editor::Tool::action),
            dirty: self.unsaved(cx),
            undo: self.editor.image.is_some() || edits.is_some_and(PilotEdit::can_undo),
            redo: edits.is_some_and(PilotEdit::can_redo),
            busy: if visual_busy {
                self.editor.busy_non_save() || self.controls.picking() || opening_now
            } else {
                opening_now
            },
            modal: self.modal_open(cx),
            loading: opening_now
                || (self.tab.context.switching && self.opening_indicator_shown(cx)),
            continuous: self.continuous,
            blocked_zoom_step: document.and_then(|_| self.blocked_zoom_step(page)),
            actual_size: self.at_actual_size(),
            fit_width: self.zoom == Zoom::FitWidth,
            fit_height: self.zoom == Zoom::FitHeight,
            equalize_widths: self.equalize_widths,
            view_mode: self.view_mode,
            hand: self.hand,
            facing: self.view_mode != crate::layout::ViewMode::Single,
            has_previous_page: previous.is_some(),
            has_next_page: next.is_some(),
            area: self.area,
            assistant_enabled: crate::assistant::runtime::enabled(cx),
            assistant_open: crate::assistant::panel::is_open(&self.tab.id, self, cx),
            pen_tablet_mode: cx.global::<Settings>().active.pen_tablet_mode,
            back: self.can_navigate(Step::Back, cx),
            forward: self.can_navigate(Step::Forward, cx),
            sidebar: self.sidebar_shown(cx),
            annotations_open: self.sidebar_shown(cx)
                && self.sidebar_panel() == super::tab::Panel::Annotations,
            saving: visual_busy && self.raw_saving(cx),
            working: self.working(cx).filter(|_| !kept),
            save_failed: self
                .shared()
                .is_some_and(|shared| shared.read(cx).save_failed()),
            recognizing: self.shared().is_some_and(|s| s.read(cx).ocr.active()),
            save_needs_name: !kept && self.save_picks_a_file(cx),
            review: self.review_open(),
            scan: self.scan_open(),
            exporting: self.exporting() || matches!(self.capture, super::capture::Capture::Copying),
            exporting_docx: self.exporting_docx(),
            here: page.saturating_sub(1) as u32,
            total_pages,
            ..Focus::default()
        }
    }

    fn toolbar_uncacheable(&self, cx: &App) -> bool {
        !self.toolbar_cacheable(cx)
            || self.controls.menu_stale()
            || self.controls.page_editor_field().is_some()
            || self.changed_places_ready()
            || self.review_open()
            || self.editor.composing()
    }

    fn toolbar_matches(&self, key: &ToolbarKey, cx: &App) -> bool {
        if self.toolbar_uncacheable(cx) {
            return false;
        }
        let page = self.pending_toolbar_page();
        let viewport = (self.viewport.0.to_bits(), self.viewport.1.to_bits());
        let widest_label = self
            .document
            .as_ref()
            .map_or(0, |doc| doc.labels.widest_label());
        let start_tool = self.is_tool_page();
        if key.pane != self.pane
            || key.viewport != viewport
            || key.page != page
            || key.total_pages != self.pages().len()
            || key.widest_label != widest_label
            || key.zoom != ZoomKey::from(self.zoom)
            || key.zoom_percent != self.pending_zoom_percent(page)
            || key.rotation != self.rotation
            || key.status_opening != matches!(self.status, Status::Opening)
            || key.keeping_start != self.keeping_start_while_opening(cx)
            || key.start_tool != start_tool
            || key.dialog_more_tools != (self.controls.dialog_kind() == Some("more-tools"))
            || key.workspace_context != self.tab.context
            || key.focus != self.visual_chrome_focus(page, cx)
        {
            return false;
        }
        let has_labels = self
            .document
            .as_ref()
            .is_some_and(|doc| doc.labels.present());
        if has_labels {
            let label = self
                .document
                .as_ref()
                .and_then(|doc| doc.labels.label(page));
            key.page_label == label
        } else {
            key.page_label.is_none()
        }
    }

    fn capture_toolbar_key(&self, cx: &App) -> Option<ToolbarKey> {
        if self.toolbar_uncacheable(cx) {
            return None;
        }
        let page = self.page;
        let widest_label = self
            .document
            .as_ref()
            .map_or(0, |doc| doc.labels.widest_label());
        let page_label = self
            .document
            .as_ref()
            .filter(|doc| doc.labels.present())
            .and_then(|doc| doc.labels.label(page));
        Some(ToolbarKey {
            pane: self.pane,
            viewport: (self.viewport.0.to_bits(), self.viewport.1.to_bits()),
            page,
            total_pages: self.pages().len(),
            widest_label,
            page_label,
            zoom: ZoomKey::from(self.zoom),
            zoom_percent: self.pending_zoom_percent(page),
            rotation: self.rotation,
            status_opening: matches!(self.status, Status::Opening),
            keeping_start: self.keeping_start_while_opening(cx),
            start_tool: self.is_tool_page(),
            dialog_more_tools: self.controls.dialog_kind() == Some("more-tools"),
            workspace_context: self.tab.context,
            focus: self.visual_chrome_focus(page, cx),
        })
    }

    fn status_bar_matches(&self, viewer_id: EntityId, key: &StatusBarKey, cx: &App) -> bool {
        if self.review_open() {
            return false;
        }
        let is_start_tool = self.is_tool_page() || self.keeping_start_while_opening(cx);
        let has_document = !is_start_tool && self.document.is_some();
        let visual_pending = matches!(self.status, Status::Opening | Status::Presenting);
        let revision_bytes = self
            .document
            .as_ref()
            .and_then(|doc| revision_file_bytes(&doc.revision));
        if has_document && !visual_pending && revision_bytes.is_none() {
            return false;
        }
        let page = self.pending_toolbar_page();
        let viewport = (self.viewport.0.to_bits(), self.viewport.1.to_bits());
        let zoom_percent = self.pending_zoom_percent(page);
        if key.pane != self.pane
            || key.viewport != viewport
            || key.is_start_tool != is_start_tool
            || key.has_document != has_document
            || key.visual_pending != visual_pending
            || key.revision_bytes != revision_bytes
            || key.zoom_percent != zoom_percent
            || key.save != self.status_save(viewer_id, visual_pending, cx)
        {
            return false;
        }
        let file_path = (!is_start_tool).then(|| self.saved_path(cx)).flatten();
        if key.file_path.as_deref() != file_path {
            return false;
        }
        if !is_start_tool && file_path.is_none() {
            key.title.as_deref() == Some(self.title(cx).as_str())
        } else {
            key.title.is_none()
        }
    }

    fn capture_status_bar_key(&self, save: SaveStatus, cx: &App) -> Option<StatusBarKey> {
        if self.review_open() {
            return None;
        }
        let is_start_tool = self.is_tool_page() || self.keeping_start_while_opening(cx);
        let has_document = !is_start_tool && self.document.is_some();
        let visual_pending = matches!(self.status, Status::Opening | Status::Presenting);
        let revision_bytes = self
            .document
            .as_ref()
            .and_then(|doc| revision_file_bytes(&doc.revision));
        if has_document && !visual_pending && revision_bytes.is_none() {
            return None;
        }
        let page = self.page;
        let file_path = (!is_start_tool)
            .then(|| self.saved_path(cx))
            .flatten()
            .map(std::path::Path::to_path_buf);
        let title = (!is_start_tool && file_path.is_none()).then(|| self.title(cx));
        Some(StatusBarKey {
            pane: self.pane,
            viewport: (self.viewport.0.to_bits(), self.viewport.1.to_bits()),
            is_start_tool,
            has_document,
            visual_pending,
            file_path,
            title,
            revision_bytes,
            zoom_percent: self.pending_zoom_percent(page),
            save,
        })
    }
}

pub(crate) struct SharedToolbar {
    viewer: Option<Entity<Viewer>>,
    _viewer_sub: Option<Subscription>,
    _settings_sub: Subscription,
    last_key: Option<ToolbarKey>,
    #[cfg(test)]
    renders: Rc<Cell<usize>>,
}

impl SharedToolbar {
    fn new(cx: &mut Context<Self>) -> Self {
        let _settings_sub = cx.observe_global::<Settings>(|bar, cx| {
            bar.last_key = None;
            cx.notify();
        });
        Self {
            viewer: None,
            _viewer_sub: None,
            _settings_sub,
            last_key: None,
            #[cfg(test)]
            renders: Rc::new(Cell::new(0)),
        }
    }

    fn set_viewer(&mut self, next: Option<Entity<Viewer>>, cx: &mut Context<Self>) {
        self.last_key = None;
        self._viewer_sub = next.as_ref().map(|viewer| {
            cx.observe(viewer, |bar, viewer, cx| {
                if !bar
                    .last_key
                    .as_ref()
                    .is_some_and(|key| viewer.read(cx).toolbar_matches(key, cx))
                {
                    cx.notify();
                }
            })
        });
        self.viewer = next;
        cx.notify();
    }
}

impl Render for SharedToolbar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        self.renders.set(self.renders.get() + 1);
        if crate::shell::fullscreen(window) {
            self.last_key = None;
            return self
                .viewer
                .as_ref()
                .and_then(|viewer| viewer.read(cx).controls.menu_layer(cx))
                .unwrap_or_else(|| gpui::Empty.into_any_element());
        }
        let Some(viewer) = self.viewer.clone() else {
            self.last_key = None;
            return empty_toolbar(cx);
        };
        let (bar, zoom_popover, menu_layer) = viewer.update(cx, |viewer, cx| {
            viewer.render_shared_toolbar(crate::ui::content_size(window).width, window, cx)
        });
        self.last_key = viewer.read(cx).capture_toolbar_key(cx);
        let commit_page = viewer.clone();
        let cancel_page = viewer.clone();
        let commit_zoom = viewer.clone();
        let cancel_zoom = viewer.clone();
        let key_viewer = viewer.clone();
        div()
            .id("shared-toolbar-host")
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .on_key_down(move |event, window, cx| {
                match event.keystroke.key.as_str() {
                    "tab" => crate::ui::arm_tooltips(cx),
                    "escape" => window.refresh(),
                    _ => {}
                }
                key_viewer.update(cx, |v, cx| v.on_key(event, window, cx));
            })
            .on_action(move |_: &field::CommitPage, window, cx| {
                commit_page.update(cx, |v, cx| {
                    v.commit_page_editor(super::controls::FocusReturn::Page, window, cx)
                });
            })
            .on_action(move |_: &field::CancelPage, window, cx| {
                cancel_page.update(cx, |v, cx| {
                    v.cancel_page_editor(super::controls::FocusReturn::Button, window, cx)
                });
            })
            .on_action(move |_: &field::CommitZoom, window, cx| {
                commit_zoom.update(cx, |v, cx| v.commit_zoom_custom(window, cx));
            })
            .on_action(move |_: &field::CancelZoom, window, cx| {
                cancel_zoom.update(cx, |v, cx| {
                    v.close_zoom_popover(super::controls::FocusReturn::Button, window, cx)
                });
            })
            .child(bar)
            .children(zoom_popover)
            .children(menu_layer)
            .into_any_element()
    }
}

pub(crate) struct SharedStatusBar {
    viewer: Option<Entity<Viewer>>,
    _viewer_sub: Option<Subscription>,
    _settings_sub: Subscription,
    last_key: Option<StatusBarKey>,
    #[cfg(test)]
    renders: Rc<Cell<usize>>,
}

impl SharedStatusBar {
    fn new(cx: &mut Context<Self>) -> Self {
        let _settings_sub = cx.observe_global::<Settings>(|bar, cx| {
            bar.last_key = None;
            cx.notify();
        });
        Self {
            viewer: None,
            _viewer_sub: None,
            _settings_sub,
            last_key: None,
            #[cfg(test)]
            renders: Rc::new(Cell::new(0)),
        }
    }

    fn set_viewer(&mut self, next: Option<Entity<Viewer>>, cx: &mut Context<Self>) {
        self.last_key = None;
        self._viewer_sub = next.as_ref().map(|viewer| {
            cx.observe(viewer, |bar, viewer, cx| {
                if !bar.last_key.as_ref().is_some_and(|key| {
                    viewer
                        .read(cx)
                        .status_bar_matches(viewer.entity_id(), key, cx)
                }) {
                    cx.notify();
                }
            })
        });
        self.viewer = next;
        cx.notify();
    }
}

impl Render for SharedStatusBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        self.renders.set(self.renders.get() + 1);
        if crate::shell::fullscreen(window) {
            self.last_key = None;
            return gpui::Empty.into_any_element();
        }
        let Some(viewer) = self.viewer.clone() else {
            self.last_key = None;
            return empty_status_bar(cx);
        };
        let (element, save) = viewer.update(cx, |viewer, cx| viewer.status_bar(window, cx));
        self.last_key = viewer.read(cx).capture_status_bar_key(save, cx);
        element
    }
}

/// The window's one sidebar, showing the half in use.
#[derive(Default)]
pub(crate) struct SharedSidebar {
    viewer: Option<Entity<Viewer>>,
    _viewer_sub: Option<Subscription>,
    /// `None` while it is closed or the page in use takes the whole window.
    place: Option<super::tab::SidebarPlace>,
}

impl SharedSidebar {
    fn set_viewer(&mut self, next: Option<Entity<Viewer>>, cx: &mut Context<Self>) {
        self._viewer_sub = next
            .as_ref()
            .map(|viewer| cx.observe(viewer, |_, _, cx| cx.notify()));
        self.viewer = next;
        cx.notify();
    }
}

impl Render for SharedSidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (Some(viewer), Some(place)) = (&self.viewer, self.place) else {
            return gpui::Empty.into_any_element();
        };
        viewer.update(cx, |viewer, cx| viewer.sidebar_element(place, window, cx))
    }
}

fn empty_toolbar(cx: &App) -> AnyElement {
    let active = &cx.global::<Settings>().active;
    let theme = Theme::new(active.dark);
    let scale = active.scale();
    div()
        .id("reader-toolbar")
        .w_full()
        .flex()
        .flex_none()
        .items_center()
        .px(px(10.0 * scale))
        .bg(theme.chrome)
        .border_b_1()
        .border_color(theme.border)
        .h(px((super::TOOLBAR * scale).round()))
        .child(
            div()
                .id("title")
                .flex_1()
                .min_w_0()
                .truncate()
                .pl(px(tokens::SPACE_SM * scale))
                .font_family(crate::ui::display_font(cx))
                .text_size(px(tokens::TEXT_SIZE_TITLE_LG * scale))
                .text_color(theme.text)
                .child(active.strings.text("app.title").to_owned()),
        )
        .into_any_element()
}

fn empty_status_bar(cx: &App) -> AnyElement {
    let active = &cx.global::<Settings>().active;
    let theme = Theme::new(active.dark);
    let scale = active.scale();
    div()
        .id("status-bar")
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .h(px((tokens::STATUSBAR_HEIGHT * scale).round()))
        .px(px(12.0 * scale))
        .bg(theme.chrome)
        .border_t_1()
        .border_color(theme.border)
        .text_color(theme.muted)
        .text_size(px(tokens::STATUSBAR_FONT_SIZE * scale))
        .child(active.strings.text("status.noFileOpen").to_owned())
        .into_any_element()
}

/// Test-only single-viewer window host that mounts the exact production
/// `SharedChrome` around one `Entity<Viewer>` (no `hosted_chrome` flag).
#[cfg(test)]
pub(crate) struct ChromeViewerHost {
    chrome: SharedChrome,
    viewer: Entity<Viewer>,
}

#[cfg(test)]
impl ChromeViewerHost {
    pub(crate) fn new(viewer: Entity<Viewer>, window: &mut Window, cx: &mut App) -> Self {
        let chrome = SharedChrome::new(cx);
        chrome.bind(Some(viewer.clone()), window, cx);
        Self { chrome, viewer }
    }

    pub(crate) fn viewer(&self) -> Entity<Viewer> {
        self.viewer.clone()
    }
}

#[cfg(test)]
impl Render for ChromeViewerHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let zen = crate::shell::fullscreen(window);
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let mut pane = crate::ui::content_size(window);
        if !zen {
            let row = |height: f32| px((height * active.scale()).round());
            pane.height -= row(tokens::TOOLBAR_ROW_HEIGHT) + row(tokens::STATUSBAR_HEIGHT);
        }
        let body = pane;
        pane.width -= self.chrome.place_sidebar(body, 1, window, cx);
        self.viewer.update(cx, |viewer, _| viewer.set_pane(pane));
        let halves = self.viewer.clone().into_any_element();
        let body = self.chrome.with_sidebar(halves, window, cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.chrome)
            .text_color(theme.text)
            .capture_key_up(cx.listener(|host, event, _, cx| host.chrome.scan_key_up(event, cx)))
            .on_key_down(crate::workspace::window::navigate_tab)
            .child(self.chrome.toolbar().clone())
            .child(div().flex_1().min_h_0().child(body))
            .children((!zen).then(|| self.chrome.status_bar().clone()))
    }
}
