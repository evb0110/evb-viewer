//! One shared toolbar and one shared status bar for a window (R17.1).
//!
//! Both entities observe only the active `Viewer` and rebind that single
//! subscription on pane or tab switch, so scrolling or changing a tool in one
//! pane never notifies `WorkspaceWindow` or re-renders inactive panes. Controls
//! bind directly to the active `Entity<Viewer>` through its own
//! `Context<Viewer>`, with no proxy or second command router.
use super::Viewer;
use crate::{
    field,
    shell::{settings::Settings, theme::Theme},
    ui::tokens,
};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, IntoElement, ParentElement, Pixels, Render,
    Styled, Subscription, Window, div, prelude::*, px,
};
#[cfg(test)]
use std::{cell::Cell, rc::Rc};

/// Window-owned handle to the shared toolbar and shared status bar entities.
#[derive(Clone)]
pub(crate) struct SharedChrome {
    toolbar: Entity<SharedToolbar>,
    status_bar: Entity<SharedStatusBar>,
}

impl SharedChrome {
    pub(crate) fn new(cx: &mut App) -> Self {
        let toolbar = cx.new(SharedToolbar::new);
        let status_bar = cx.new(SharedStatusBar::new);
        Self {
            toolbar,
            status_bar,
        }
    }

    pub(crate) fn toolbar(&self) -> &Entity<SharedToolbar> {
        &self.toolbar
    }

    pub(crate) fn status_bar(&self) -> &Entity<SharedStatusBar> {
        &self.status_bar
    }

    /// Rebinds both chrome bars to `next`. Switching away from a previous
    /// viewer cancels its transient toolbar inputs (half-typed page number,
    /// zoom popover, or open anchored menu) without committing or applying them
    /// to either document.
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
                viewer.cancel_toolbar_transients(window, cx);
            });
        }
        self.toolbar
            .update(cx, |bar, cx| bar.set_viewer(next.clone(), cx));
        self.status_bar
            .update(cx, |bar, cx| bar.set_viewer(next, cx));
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

pub(crate) struct SharedToolbar {
    viewer: Option<Entity<Viewer>>,
    width: Option<Pixels>,
    _viewer_sub: Option<Subscription>,
    _settings_sub: Subscription,
    #[cfg(test)]
    renders: Rc<Cell<usize>>,
}

impl SharedToolbar {
    fn new(cx: &mut Context<Self>) -> Self {
        let _settings_sub = cx.observe_global::<Settings>(|_, cx| cx.notify());
        Self {
            viewer: None,
            width: None,
            _viewer_sub: None,
            _settings_sub,
            #[cfg(test)]
            renders: Rc::new(Cell::new(0)),
        }
    }

    fn set_viewer(&mut self, next: Option<Entity<Viewer>>, cx: &mut Context<Self>) {
        self._viewer_sub = next
            .as_ref()
            .map(|viewer| cx.observe(viewer, |_, _, cx| cx.notify()));
        self.viewer = next;
        cx.notify();
    }
}

impl Render for SharedToolbar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        self.renders.set(self.renders.get() + 1);
        if crate::shell::fullscreen(window) {
            return gpui::Empty.into_any_element();
        }
        let Some(viewer) = self.viewer.clone() else {
            return empty_toolbar(cx);
        };
        let toolbar_width = self.width.unwrap_or_else(|| window.viewport_size().width);
        let (bar, zoom_popover, menu_layer) = viewer.update(cx, |viewer, cx| {
            viewer.render_shared_toolbar(toolbar_width, window, cx)
        });
        let toolbar_entity = cx.entity();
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
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w_full()
                    .on_children_prepainted(move |bounds, _, cx: &mut App| {
                        if let Some(bar) = bounds.first() {
                            let measured = bar.size.width;
                            if toolbar_entity.read(cx).width != Some(measured) {
                                toolbar_entity.update(cx, |toolbar, cx| {
                                    toolbar.width = Some(measured);
                                    cx.notify();
                                });
                            }
                        }
                    })
                    .child(bar),
            )
            .children(zoom_popover)
            .children(menu_layer)
            .into_any_element()
    }
}

pub(crate) struct SharedStatusBar {
    viewer: Option<Entity<Viewer>>,
    _viewer_sub: Option<Subscription>,
    _settings_sub: Subscription,
    #[cfg(test)]
    renders: Rc<Cell<usize>>,
}

impl SharedStatusBar {
    fn new(cx: &mut Context<Self>) -> Self {
        let _settings_sub = cx.observe_global::<Settings>(|_, cx| cx.notify());
        Self {
            viewer: None,
            _viewer_sub: None,
            _settings_sub,
            #[cfg(test)]
            renders: Rc::new(Cell::new(0)),
        }
    }

    fn set_viewer(&mut self, next: Option<Entity<Viewer>>, cx: &mut Context<Self>) {
        self._viewer_sub = next
            .as_ref()
            .map(|viewer| cx.observe(viewer, |_, _, cx| cx.notify()));
        self.viewer = next;
        cx.notify();
    }
}

impl Render for SharedStatusBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        self.renders.set(self.renders.get() + 1);
        if crate::shell::fullscreen(window) {
            return gpui::Empty.into_any_element();
        }
        let Some(viewer) = self.viewer.clone() else {
            return empty_status_bar(cx);
        };
        viewer.update(cx, |viewer, cx| viewer.status_bar(window, cx))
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
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.chrome)
            .text_color(theme.text)
            .children((!zen).then(|| self.chrome.toolbar().clone()))
            .child(div().flex_1().min_h_0().child(self.viewer.clone()))
            .children((!zen).then(|| self.chrome.status_bar().clone()))
    }
}
