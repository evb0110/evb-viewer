//! Per-window owner of open popups (menus, popovers, selects) and tooltip suppression.
//!
//! Each open popup holds an [`OverlayHandle`]. Dropping it (on close, view drop, or window close)
//! removes its entry immediately, so no manual cleanup list is needed.

use gpui::{
    App, Bounds, FocusHandle, Global, InteractiveElement, MouseButton, MouseDownEvent, Pixels,
    Point, Window, WindowId,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

type Close = Box<dyn Fn(&mut Window, &mut App)>;

/// What kind of popup an entry represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayKind {
    Menu,
    Popover,
    Select,
}

impl OverlayKind {
    /// Menus and selects suppress tooltips behind them; popovers host their own tooltips.
    pub fn hides_tooltips(self) -> bool {
        matches!(self, Self::Menu | Self::Select)
    }
}

/// Focus and painted bounds of a popup so a child select or menu opened inside it keeps it open.
#[derive(Default)]
pub struct PopupScope {
    pub focus: Option<FocusHandle>,
    pub surface_bounds: Option<Rc<Cell<Bounds<Pixels>>>>,
}

struct OverlayEntry {
    window: WindowId,
    kind: OverlayKind,
    focus: Option<FocusHandle>,
    surface_bounds: Option<Rc<Cell<Bounds<Pixels>>>>,
    close: Close,
}

impl OverlayEntry {
    fn is_ancestor_of(
        &self,
        opening: OverlayKind,
        anchor: Option<Point<Pixels>>,
        window: &Window,
        cx: &App,
    ) -> bool {
        if self.kind != OverlayKind::Popover || opening == OverlayKind::Popover {
            return false;
        }
        let bounds = self
            .surface_bounds
            .as_ref()
            .map(|cell| cell.get())
            .filter(|b| !b.is_empty());
        if let Some(bounds) = bounds {
            if window.last_input_was_keyboard() {
                return self
                    .focus
                    .as_ref()
                    .is_some_and(|focus| focus.contains_focused(window, cx));
            }
            return bounds.contains(&anchor.unwrap_or_else(|| window.mouse_position()));
        }
        self.focus
            .as_ref()
            .is_some_and(|focus| focus.contains_focused(window, cx))
    }
}

/// Owned registration for one open popup. Dropping it unregisters the popup automatically.
pub struct OverlayHandle {
    entries: Rc<RefCell<Vec<Rc<OverlayEntry>>>>,
    entry: Rc<OverlayEntry>,
}

impl OverlayHandle {
    /// Whether another popup in the same window sits above this one (e.g. a menu inside a popover).
    pub fn has_popup_above(&self) -> bool {
        let entries = self.entries.borrow();
        let Some(pos) = entries.iter().position(|e| Rc::ptr_eq(e, &self.entry)) else {
            return false;
        };
        entries[pos + 1..]
            .iter()
            .any(|e| e.window == self.entry.window)
    }

    /// Whether `point` falls inside a popup sitting above this one in the same window.
    pub fn popup_above_contains(&self, point: Point<Pixels>) -> bool {
        let entries = self.entries.borrow();
        let Some(pos) = entries.iter().position(|e| Rc::ptr_eq(e, &self.entry)) else {
            return false;
        };
        entries[pos + 1..].iter().any(|e| {
            e.window == self.entry.window
                && e.surface_bounds.as_ref().is_some_and(|cell| {
                    let bounds = cell.get();
                    !bounds.is_empty() && bounds.contains(&point)
                })
        })
    }
}

impl Drop for OverlayHandle {
    fn drop(&mut self) {
        self.entries
            .borrow_mut()
            .retain(|entry| !Rc::ptr_eq(entry, &self.entry));
    }
}

/// Per-window registry of open popups and tooltip suppression state.
#[derive(Default)]
pub struct WindowOverlays {
    entries: Rc<RefCell<Vec<Rc<OverlayEntry>>>>,
    dismissed_windows: Vec<WindowId>,
    dismissed_all: bool,
}

impl Global for WindowOverlays {}

impl WindowOverlays {
    /// Opens a popup in `window`, closing unrelated popups in the same window first.
    /// An ancestor [`OverlayKind::Popover`] stays open when a child select or menu opens inside it.
    pub fn open_popup(
        kind: OverlayKind,
        scope: PopupScope,
        anchor: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut App,
        close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> OverlayHandle {
        let here = window.window_handle().window_id();
        let to_close: Vec<Rc<OverlayEntry>> = cx
            .default_global::<Self>()
            .entries
            .borrow()
            .iter()
            .rev()
            .filter(|e| e.window == here && !e.is_ancestor_of(kind, anchor, window, cx))
            .cloned()
            .collect();
        for entry in to_close {
            (entry.close)(window, cx);
        }
        Self::dismiss_tooltips(window, cx);
        let entries = cx.default_global::<Self>().entries.clone();
        let entry = Rc::new(OverlayEntry {
            window: here,
            kind,
            focus: scope.focus,
            surface_bounds: scope.surface_bounds,
            close: Box::new(close),
        });
        entries.borrow_mut().push(entry.clone());
        OverlayHandle { entries, entry }
    }

    /// Closes every open popup in `window`, topmost first. Returns `true` if any closed.
    pub fn close_popups(window: &mut Window, cx: &mut App) -> bool {
        let here = window.window_handle().window_id();
        let shown: Vec<Rc<OverlayEntry>> = cx
            .default_global::<Self>()
            .entries
            .borrow()
            .iter()
            .rev()
            .filter(|entry| entry.window == here)
            .cloned()
            .collect();
        if shown.is_empty() {
            return false;
        }
        for entry in shown {
            (entry.close)(window, cx);
        }
        true
    }

    /// Whether a menu or select is open in `window`, suppressing tooltips behind it.
    pub fn menu_open(window: &Window, cx: &App) -> bool {
        let here = window.window_handle().window_id();
        cx.try_global::<Self>().is_some_and(|state| {
            state
                .entries
                .borrow()
                .iter()
                .any(|entry| entry.window == here && entry.kind.hides_tooltips())
        })
    }

    /// Whether a menu or select is open in any window (for callers without `&Window`).
    pub fn any_menu_open(cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|state| {
            state
                .entries
                .borrow()
                .iter()
                .any(|entry| entry.kind.hides_tooltips())
        })
    }

    /// Whether any popup is open in `window`.
    pub fn has_popup(window: &Window, cx: &App) -> bool {
        let here = window.window_handle().window_id();
        cx.try_global::<Self>().is_some_and(|state| {
            state
                .entries
                .borrow()
                .iter()
                .any(|entry| entry.window == here)
        })
    }

    pub fn dismiss_tooltips(window: &Window, cx: &mut App) {
        let here = window.window_handle().window_id();
        let live: Vec<WindowId> = cx.windows().iter().map(|w| w.window_id()).collect();
        let state = cx.default_global::<Self>();
        state
            .dismissed_windows
            .retain(|id| *id == here || live.contains(id));
        if !state.dismissed_windows.contains(&here) {
            state.dismissed_windows.push(here);
        }
    }

    pub fn arm_tooltips(window: &Window, cx: &mut App) {
        let here = window.window_handle().window_id();
        let live: Vec<WindowId> = cx.windows().iter().map(|w| w.window_id()).collect();
        let state = cx.default_global::<Self>();
        state
            .dismissed_windows
            .retain(|id| *id != here && live.contains(id));
        state.dismissed_all = false;
    }

    pub fn tooltips_dismissed(window: &Window, cx: &App) -> bool {
        let here = window.window_handle().window_id();
        cx.try_global::<Self>()
            .is_some_and(|state| state.dismissed_all || state.dismissed_windows.contains(&here))
    }

    pub fn dismiss_all_tooltips(cx: &mut App) {
        cx.default_global::<Self>().dismissed_all = true;
    }

    pub fn arm_all_tooltips(cx: &mut App) {
        let state = cx.default_global::<Self>();
        state.dismissed_all = false;
        state.dismissed_windows.clear();
    }

    pub fn any_tooltips_dismissed(cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|state| state.dismissed_all || !state.dismissed_windows.is_empty())
    }
}

/// Closes open popups in the window on press and opens the pressed trigger's popup in one update.
pub fn switch_on_press<E: InteractiveElement>(
    trigger: E,
    own: impl Fn(&App) -> bool + 'static,
    open: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> E {
    trigger.capture_any_mouse_down(move |event, window, cx| {
        if event.button != MouseButton::Left || !WindowOverlays::has_popup(window, cx) {
            return;
        }
        cx.stop_propagation();
        window.prevent_default();
        let own = own(cx);
        WindowOverlays::close_popups(window, cx);
        WindowOverlays::dismiss_tooltips(window, cx);
        if !own {
            open(event, window, cx);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        Context, IntoElement, Render, TestAppContext, VisualTestContext, div, point, px, size,
    };

    struct Blank;
    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    fn open_window(cx: &mut TestAppContext) -> VisualTestContext {
        VisualTestContext::from_window(
            cx.open_window(size(px(400.), px(300.)), |_, _| Blank)
                .into(),
            cx,
        )
    }

    #[gpui::test]
    fn sibling_popup_closes_first_and_drop_cleans_up(cx: &mut TestAppContext) {
        let mut win = open_window(cx);
        let closed = Rc::new(Cell::new(false));
        let slot: Rc<RefCell<Option<OverlayHandle>>> = Rc::new(RefCell::new(None));
        let (closed_c, slot_c) = (closed.clone(), slot.clone());
        win.update(|window, cx| {
            *slot.borrow_mut() = Some(WindowOverlays::open_popup(
                OverlayKind::Menu,
                PopupScope::default(),
                None,
                window,
                cx,
                move |_, _| {
                    closed_c.set(true);
                    slot_c.borrow_mut().take();
                },
            ));
            assert!(WindowOverlays::menu_open(window, cx));
        });
        let second = win.update(|window, cx| {
            WindowOverlays::open_popup(
                OverlayKind::Menu,
                PopupScope::default(),
                None,
                window,
                cx,
                |_, _| {},
            )
        });
        assert!(closed.get());
        drop(second);
        win.update(|window, cx| assert!(!WindowOverlays::has_popup(window, cx)));
    }

    #[gpui::test]
    fn select_inside_popover_stays_chained_and_outside_closes_it(cx: &mut TestAppContext) {
        let mut win = open_window(cx);
        let bounds = Rc::new(Cell::new(Bounds::new(
            point(px(20.), px(20.)),
            size(px(200.), px(160.)),
        )));
        let closed = Rc::new(Cell::new(false));
        let slot: Rc<RefCell<Option<OverlayHandle>>> = Rc::new(RefCell::new(None));
        let (closed_c, slot_c) = (closed.clone(), slot.clone());
        win.update(|window, cx| {
            *slot.borrow_mut() = Some(WindowOverlays::open_popup(
                OverlayKind::Popover,
                PopupScope {
                    focus: None,
                    surface_bounds: Some(bounds),
                },
                None,
                window,
                cx,
                move |_, _| {
                    closed_c.set(true);
                    slot_c.borrow_mut().take();
                },
            ));
        });
        let nested = win.update(|window, cx| {
            WindowOverlays::open_popup(
                OverlayKind::Select,
                PopupScope::default(),
                Some(point(px(60.), px(80.))),
                window,
                cx,
                |_, _| {},
            )
        });
        assert!(!closed.get());
        assert!(slot.borrow().as_ref().is_some_and(|h| h.has_popup_above()));
        drop(nested);
        let _outside = win.update(|window, cx| {
            WindowOverlays::open_popup(
                OverlayKind::Select,
                PopupScope::default(),
                Some(point(px(320.), px(240.))),
                window,
                cx,
                |_, _| {},
            )
        });
        assert!(closed.get());
    }

    #[gpui::test]
    fn overlays_and_tooltip_dismissal_are_isolated_per_window(cx: &mut TestAppContext) {
        let (mut first, mut second) = (open_window(cx), open_window(cx));
        let _menu = first.update(|window, cx| {
            WindowOverlays::open_popup(
                OverlayKind::Menu,
                PopupScope::default(),
                None,
                window,
                cx,
                |_, _| {},
            )
        });
        first.update(|window, cx| {
            assert!(WindowOverlays::menu_open(window, cx));
            assert!(WindowOverlays::tooltips_dismissed(window, cx));
        });
        second.update(|window, cx| {
            assert!(!WindowOverlays::menu_open(window, cx));
            assert!(!WindowOverlays::tooltips_dismissed(window, cx));
        });
    }

    #[gpui::test]
    fn closing_a_window_clears_its_overlays_and_tooltip_state(cx: &mut TestAppContext) {
        struct Owner {
            _handle: Option<OverlayHandle>,
        }
        impl Render for Owner {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }

        let first_handle = cx.open_window(size(px(300.), px(200.)), |window, cx| Owner {
            _handle: Some(WindowOverlays::open_popup(
                OverlayKind::Menu,
                PopupScope::default(),
                None,
                window,
                cx,
                |_, _| {},
            )),
        });
        let mut second = open_window(cx);
        assert!(cx.read(WindowOverlays::any_menu_open));

        first_handle
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert!(
            !cx.read(WindowOverlays::any_menu_open),
            "closing the window must drop its view and unregister its overlay"
        );
        second.update(|window, cx| {
            WindowOverlays::arm_tooltips(window, cx);
            assert!(
                cx.global::<WindowOverlays>().dismissed_windows.is_empty(),
                "stale closed window IDs must be pruned"
            );
        });
    }
}
