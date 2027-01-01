//! The one owner for every resizable panel edge.
//!
//! Callers pass only geometry, limits, default size, accessible label and one size callback.
//! Look, catching area, cursor, drag tracking, cancel (Escape or the window losing activation),
//! double-click reset and keyboard steps live solely here.
use gpui::{
    App, Axis, Bounds, CursorStyle, DispatchPhase, Div, ElementId, Entity, Global, HitboxBehavior,
    Hsla, IntoElement, KeyDownEvent, KeystrokeEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Point, RenderOnce, Role, SharedString, Subscription, Window, WindowId, canvas,
    deferred, div, fill, point, prelude::*, px, size,
};
use std::{ops::RangeInclusive, rc::Rc};

const ACTIVE_LINE: f32 = 3.0;
const REACH_PANEL: f32 = 8.0;
const REACH_SCROLLBAR: f32 = 3.0;
const REACH_PAGE: f32 = 10.0;
const REACH_TABS: f32 = 0.0;
const KEY_STEP: f32 = 16.0;
const KEY_STEP_SHIFT: f32 = 32.0;
const DRAG_OVERLAY_PRIORITY: usize = 200;

/// Which side of the edge the resized panel lives on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SashPanel {
    /// Before the edge (left for `Axis::Horizontal`, top for `Axis::Vertical`).
    Before,
    /// After the edge (right for `Axis::Horizontal`, bottom for `Axis::Vertical`).
    After,
}

/// What sits directly against one side of the edge, deciding how far the grip reaches over it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SashAdjacent {
    /// Regular panel surface (8 px reach).
    Panel,
    /// A panel whose scrollbar sits along this edge (3 px reach).
    Scrollbar,
    /// The foot of a page without a scrollbar along this edge (10 px reach).
    Page,
    /// The entire tab strip belongs to the lower pane, including its top edge.
    Tabs,
}

/// Whether a size update from [`Sash`] is in progress, committed, or cancelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SashChange {
    /// Live drag movement; callers should update layout without persisting preferences.
    Moving,
    /// Committed size from drag release, double-click default, or keyboard step.
    Finished,
    /// Drag cancelled with Escape or by the window losing activation; size is the drag's start size.
    Cancelled,
}

type OnSizeChange = Rc<dyn Fn(f32, SashChange, &mut Window, &mut App)>;

struct ActiveDrag {
    window: WindowId,
    id: ElementId,
    axis: Axis,
    panel: SashPanel,
    start_pointer: f32,
    start_size: f32,
    limits: (f32, f32),
    current: f32,
    moved: bool,
    on_change: OnSizeChange,
    _escape: Option<Subscription>,
    _activation: Option<Entity<ActivationWatch>>,
}

/// Lives as long as its drag. The release of a drag that outlives the window's activation
/// may never arrive, and the next pointer event would then commit the size.
struct ActivationWatch {
    _observer: Subscription,
}

#[derive(Default)]
struct ActiveSashes {
    drag: Option<ActiveDrag>,
}

impl Global for ActiveSashes {}

/// A single resizable divider between two panels. Draw it after both panels inside their shared
/// positioned parent, leaving [`Sash::placeholder`] in the flex layout between them.
#[derive(IntoElement)]
pub struct Sash {
    id: ElementId,
    label: SharedString,
    axis: Axis,
    at: f32,
    panel: SashPanel,
    adjacent: [SashAdjacent; 2],
    size: f32,
    limits: RangeInclusive<f32>,
    default_size: f32,
    on_change: OnSizeChange,
}

impl Sash {
    /// The layout gap every resizable edge occupies: the 1 px hairline between panels.
    pub const GAP: f32 = 1.0;

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        axis: Axis,
        at: f32,
        panel: SashPanel,
        adjacent: [SashAdjacent; 2],
        size: f32,
        limits: RangeInclusive<f32>,
        default_size: f32,
        on_change: impl Fn(f32, SashChange, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            axis,
            at,
            panel,
            adjacent,
            size,
            limits,
            default_size,
            on_change: Rc::new(on_change),
        }
    }

    /// Layout placeholder occupying [`Sash::GAP`] along `axis`.
    pub fn placeholder(axis: Axis) -> Div {
        match axis {
            Axis::Horizontal => div().flex_none().w(px(Self::GAP)).h_full(),
            Axis::Vertical => div().flex_none().h(px(Self::GAP)).w_full(),
        }
    }

    /// Whether `id` is currently being dragged.
    pub fn is_dragging(id: impl Into<ElementId>, cx: &App) -> bool {
        let id = id.into();
        cx.try_global::<ActiveSashes>()
            .and_then(|s| s.drag.as_ref())
            .is_some_and(|d| d.id == id)
    }

    /// Whether any sash is currently being dragged.
    #[cfg(any(test, feature = "test-support"))]
    pub fn is_any_dragging(cx: &App) -> bool {
        cx.try_global::<ActiveSashes>()
            .and_then(|s| s.drag.as_ref())
            .is_some()
    }

    /// Live size of `id` while it is being dragged.
    pub fn live_size(id: impl Into<ElementId>, cx: &App) -> Option<f32> {
        let id = id.into();
        cx.try_global::<ActiveSashes>()
            .and_then(|s| s.drag.as_ref())
            .filter(|d| d.id == id)
            .map(|d| d.current)
    }

    /// Shared rest/active line colours for sashes and on-page split dividers.
    pub fn line_colors(cx: &App) -> (Hsla, Hsla) {
        let colors = crate::Look::of(cx).theme();
        (colors.border, colors.primary)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_dragging_for_test(
        id: impl Into<ElementId>,
        live: Option<f32>,
        window: WindowId,
        cx: &mut App,
    ) {
        let id = id.into();
        if !cx.has_global::<ActiveSashes>() {
            cx.set_global(ActiveSashes::default());
        }
        let state = cx.global_mut::<ActiveSashes>();
        state.drag = live.map(|size| ActiveDrag {
            window,
            id,
            axis: Axis::Horizontal,
            panel: SashPanel::Before,
            start_pointer: size,
            start_size: size,
            limits: (0.0, 10_000.0),
            current: size,
            moved: true,
            on_change: Rc::new(|_, _, _, _| {}),
            _escape: None,
            _activation: None,
        });
    }
}

fn reach_for(adjacent: SashAdjacent) -> f32 {
    match adjacent {
        SashAdjacent::Panel => REACH_PANEL,
        SashAdjacent::Scrollbar => REACH_SCROLLBAR,
        SashAdjacent::Page => REACH_PAGE,
        SashAdjacent::Tabs => REACH_TABS,
    }
}

fn cursor(axis: Axis) -> CursorStyle {
    match axis {
        Axis::Horizontal => CursorStyle::ResizeColumn,
        Axis::Vertical => CursorStyle::ResizeRow,
    }
}

fn coord(position: Point<gpui::Pixels>, axis: Axis) -> f32 {
    match axis {
        Axis::Horizontal => f32::from(position.x),
        Axis::Vertical => f32::from(position.y),
    }
}

fn compute_size(panel: SashPanel, start_size: f32, delta: f32, (min, max): (f32, f32)) -> f32 {
    let raw = match panel {
        SashPanel::Before => start_size + delta,
        SashPanel::After => start_size - delta,
    };
    raw.clamp(min, max)
}

fn ensure_global(cx: &mut App) {
    if !cx.has_global::<ActiveSashes>() {
        cx.set_global(ActiveSashes::default());
    }
}

#[allow(clippy::too_many_arguments)]
fn start_drag(
    id: ElementId,
    axis: Axis,
    panel: SashPanel,
    start_pointer: f32,
    start_size: f32,
    limits: (f32, f32),
    on_change: OnSizeChange,
    window: &mut Window,
    cx: &mut App,
) {
    ensure_global(cx);
    let window_id = window.window_handle().window_id();
    let escape = cx.intercept_keystrokes(move |event: &KeystrokeEvent, window, cx| {
        if window.window_handle().window_id() != window_id {
            return;
        }
        let m = event.keystroke.modifiers;
        if event.keystroke.key.as_str() == "escape"
            && !m.control
            && !m.alt
            && !m.platform
            && !m.shift
            && !m.function
            && finish_drag(window_id, true, window, cx)
        {
            cx.stop_propagation();
        }
    });
    let activation = cx.new(|cx| ActivationWatch {
        _observer: cx.observe_window_activation(window, move |_, window, cx| {
            if !window.is_window_active() {
                finish_drag(window_id, true, window, cx);
            }
        }),
    });
    cx.global_mut::<ActiveSashes>().drag = Some(ActiveDrag {
        window: window_id,
        id,
        axis,
        panel,
        start_pointer,
        start_size,
        limits,
        current: start_size,
        moved: false,
        on_change,
        _escape: Some(escape),
        _activation: Some(activation),
    });
    window.refresh();
}

fn move_drag(
    window_id: WindowId,
    position: Point<gpui::Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let update = cx
        .try_global::<ActiveSashes>()
        .and_then(|s| s.drag.as_ref())
        .filter(|d| d.window == window_id)
        .map(|d| {
            let delta = coord(position, d.axis) - d.start_pointer;
            let next = compute_size(d.panel, d.start_size, delta, d.limits);
            (next, (next - d.current).abs() >= 1e-3, d.on_change.clone())
        });
    let Some((next, changed, on_change)) = update else {
        return;
    };
    if let Some(drag) = cx.global_mut::<ActiveSashes>().drag.as_mut() {
        drag.current = next;
        if (next - drag.start_size).abs() >= 1e-3 {
            drag.moved = true;
        }
    }
    if changed {
        on_change(next, SashChange::Moving, window, cx);
        window.refresh();
    }
}

fn finish_drag(window_id: WindowId, cancelled: bool, window: &mut Window, cx: &mut App) -> bool {
    let taken = cx
        .try_global::<ActiveSashes>()
        .and_then(|s| s.drag.as_ref())
        .is_some_and(|d| d.window == window_id)
        .then(|| cx.global_mut::<ActiveSashes>().drag.take())
        .flatten();
    let Some(drag) = taken else {
        return false;
    };
    if !drag.moved {
        window.refresh();
        return true;
    }
    let (size, change) = if cancelled {
        (drag.start_size, SashChange::Cancelled)
    } else {
        (drag.current, SashChange::Finished)
    };
    (drag.on_change)(size, change, window, cx);
    window.refresh();
    true
}

impl RenderOnce for Sash {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let min = *self.limits.start();
        let max = (*self.limits.end()).max(min);
        let limits = (min, max);
        let default_size = self.default_size.clamp(min, max);
        let current_size = self.size.clamp(min, max);
        let axis = self.axis;
        let panel = self.panel;
        let id = self.id;
        let window_id = window.window_handle().window_id();

        let focus = window
            .use_keyed_state((id.clone(), "sash-focus"), cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();
        let focused = focus.is_focused(window);

        let any_dragging = cx
            .try_global::<ActiveSashes>()
            .and_then(|s| s.drag.as_ref())
            .is_some_and(|d| d.window == window_id);
        let dragging_this = cx
            .try_global::<ActiveSashes>()
            .and_then(|s| s.drag.as_ref())
            .is_some_and(|d| d.window == window_id && d.id == id);

        if dragging_this {
            let on_change_refresh = self.on_change.clone();
            if let Some(drag) = cx.global_mut::<ActiveSashes>().drag.as_mut() {
                drag.limits = limits;
                drag.on_change = on_change_refresh;
            }
        }

        let [before_adj, after_adj] = self.adjacent;
        let sf = window.scale_factor();
        let before = window.pixel_snap(px(reach_for(before_adj)));
        let after = window.pixel_snap(px(reach_for(after_adj)));
        let gap = window.pixel_snap(px(Self::GAP)).max(px(1.0 / sf));
        let at = window.pixel_snap(px(self.at));
        let start = at - before;
        let thickness = before + gap + after;
        let side_by_side = axis == Axis::Horizontal;

        let down_id = id.clone();
        let down_cb = self.on_change.clone();
        let key_cb = self.on_change.clone();
        #[cfg(any(test, feature = "test-support"))]
        let paint_id = id.clone();
        #[cfg(any(test, feature = "test-support"))]
        let paint_focus = focus.clone();

        let line = canvas(
            move |bounds, window, _| {
                let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                (bounds, hitbox)
            },
            move |_, (bounds, hitbox), window, cx| {
                let hovered = !any_dragging && hitbox.is_hovered(window);
                let lit = dragging_this || (!any_dragging && (hovered || focused));
                let (border, primary) = Sash::line_colors(cx);
                let color = if lit { primary } else { border };
                let sf = window.scale_factor();
                let hairline = window.pixel_snap(px(Self::GAP)).max(px(1.0 / sf));
                let overhang = window
                    .pixel_snap(px((ACTIVE_LINE - Self::GAP) * 0.5))
                    .max(px(1.0 / sf));
                let (offset, width) = if lit {
                    (before - overhang, hairline + overhang + overhang)
                } else {
                    (before, hairline)
                };
                let rect = match axis {
                    Axis::Horizontal => Bounds::new(
                        point(bounds.origin.x + offset, bounds.origin.y),
                        size(width, bounds.size.height),
                    ),
                    Axis::Vertical => Bounds::new(
                        point(bounds.origin.x, bounds.origin.y + offset),
                        size(bounds.size.width, width),
                    ),
                };
                window.paint_quad(fill(rect, color));

                #[cfg(any(test, feature = "test-support"))]
                record_painted(
                    paint_id.clone(),
                    rect,
                    bounds,
                    color,
                    lit,
                    paint_focus.clone(),
                    cx,
                );

                // Register capture listeners on the sash itself so same-frame down+move/up
                // never drops an event even before the next paint. Every sash of the window
                // follows the one drag, so it also ends when its own sash goes away.
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    if event.dragging() {
                        move_drag(window_id, event.position, window, cx);
                    } else {
                        finish_drag(window_id, false, window, cx);
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        finish_drag(window_id, false, window, cx);
                    }
                });
            },
        )
        .size_full();

        let grip = div()
            .id(id)
            .track_focus(&focus)
            .role(Role::Splitter)
            .aria_label(self.label)
            .absolute()
            .block_mouse_except_scroll()
            .cursor(cursor(axis))
            .on_hover(|_, window, _| window.refresh())
            .map(|el| {
                if side_by_side {
                    el.top_0().h_full().left(start).w(thickness)
                } else {
                    el.left_0().w_full().top(start).h(thickness)
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    if event.click_count >= 2 {
                        let _ = finish_drag(window_id, true, window, cx);
                        down_cb(default_size, SashChange::Finished, window, cx);
                        window.refresh();
                        return;
                    }
                    start_drag(
                        down_id.clone(),
                        axis,
                        panel,
                        coord(event.position, axis),
                        current_size,
                        limits,
                        down_cb.clone(),
                        window,
                        cx,
                    );
                },
            )
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                let m = event.keystroke.modifiers;
                if m.control || m.alt || m.platform || m.function {
                    return;
                }
                let step = if m.shift { KEY_STEP_SHIFT } else { KEY_STEP };
                let edge_delta = match (axis, event.keystroke.key.as_str()) {
                    (Axis::Horizontal, "left") => Some(-step),
                    (Axis::Horizontal, "right") => Some(step),
                    (Axis::Vertical, "up") => Some(-step),
                    (Axis::Vertical, "down") => Some(step),
                    _ => None,
                };
                let next = if let Some(delta) = edge_delta {
                    Some(compute_size(panel, current_size, delta, limits))
                } else {
                    match event.keystroke.key.as_str() {
                        "home" => Some(min),
                        "end" => Some(max),
                        _ => None,
                    }
                };
                if let Some(next) = next {
                    key_cb(next, SashChange::Finished, window, cx);
                    cx.stop_propagation();
                    window.refresh();
                }
            })
            .child(line)
            .when(dragging_this, |el| {
                // While dragging, suppress hover on every other control in the window and hold the
                // resize cursor across the full window.
                el.child(
                    deferred(
                        canvas(
                            move |_, window, _| {
                                let full = Bounds::new(Point::default(), window.viewport_size());
                                window.insert_hitbox(full, HitboxBehavior::BlockMouse);
                            },
                            move |_, _, window, _| {
                                window.set_window_cursor_style(cursor(axis));
                            },
                        )
                        .absolute()
                        .size_0(),
                    )
                    .with_priority(DRAG_OVERLAY_PRIORITY),
                )
            });

        grip.into_any_element()
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Debug)]
pub struct PaintedSash {
    pub line: Bounds<gpui::Pixels>,
    pub grip: Bounds<gpui::Pixels>,
    pub color: Hsla,
    pub lit: bool,
    pub focus: gpui::FocusHandle,
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
struct PaintedSashes {
    entries: std::collections::HashMap<ElementId, PaintedSash>,
}

#[cfg(any(test, feature = "test-support"))]
impl Global for PaintedSashes {}

#[cfg(any(test, feature = "test-support"))]
fn record_painted(
    id: ElementId,
    line: Bounds<gpui::Pixels>,
    grip: Bounds<gpui::Pixels>,
    color: Hsla,
    lit: bool,
    focus: gpui::FocusHandle,
    cx: &mut App,
) {
    if !cx.has_global::<PaintedSashes>() {
        cx.set_global(PaintedSashes::default());
    }
    cx.global_mut::<PaintedSashes>().entries.insert(
        id,
        PaintedSash {
            line,
            grip,
            color,
            lit,
            focus,
        },
    );
}

#[cfg(any(test, feature = "test-support"))]
pub fn painted_sash(id: impl Into<ElementId>, cx: &App) -> Option<PaintedSash> {
    let id = id.into();
    cx.try_global::<PaintedSashes>()
        .and_then(|s| s.entries.get(&id).cloned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Modifiers, Render, TestAppContext};

    struct Panels {
        width: f32,
        committed: Vec<f32>,
    }

    impl Render for Panels {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let entity = cx.entity();
            let width = self.width;
            div()
                .size_full()
                .flex()
                .child(div().id("page").flex_1().h_full().occlude())
                .child(
                    div()
                        .relative()
                        .flex()
                        .h_full()
                        .child(Sash::placeholder(Axis::Horizontal))
                        .child(div().id("panel").w(px(width)).h_full().occlude())
                        .child(Sash::new(
                            "test-sash",
                            "Resize panel",
                            Axis::Horizontal,
                            0.0,
                            SashPanel::After,
                            [SashAdjacent::Scrollbar, SashAdjacent::Panel],
                            width,
                            200.0..=500.0,
                            300.0,
                            move |next, change, _, cx| {
                                entity.update(cx, |panels, cx| {
                                    panels.width = next;
                                    if change == SashChange::Finished {
                                        panels.committed.push(next);
                                    }
                                    cx.notify();
                                });
                            },
                        )),
                )
        }
    }

    /// One of two stacked panes: a page above the edge, a tab strip below.
    struct Stacked {
        height: f32,
        above: SashAdjacent,
        tab_presses: usize,
    }

    impl Render for Stacked {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let entity = cx.entity();
            div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .child(div().id("page").w_full().h(px(self.height)).occlude())
                .child(Sash::placeholder(Axis::Vertical))
                .child(
                    div()
                        .id("tabs")
                        .w_full()
                        .h(px(36.0))
                        .occlude()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|panes, _, _, _| {
                                panes.tab_presses += 1;
                            }),
                        ),
                )
                .child(Sash::new(
                    "stacked-sash",
                    "Resize panes",
                    Axis::Vertical,
                    self.height,
                    SashPanel::Before,
                    [self.above, SashAdjacent::Tabs],
                    self.height,
                    100.0..=500.0,
                    300.0,
                    move |next, _, _, cx| {
                        entity.update(cx, |panes, cx| {
                            panes.height = next;
                            cx.notify();
                        });
                    },
                ))
        }
    }

    /// Every kind of edge offers at least 10 px to catch, unless a scrollbar lies along it above
    /// tabs. None reaches the thumb of a scrollbar, which starts 3 px or more from the edge, and
    /// the tabs below keep their full height.
    #[gpui::test]
    fn an_edge_between_stacked_panes_is_as_easy_to_catch(cx: &mut TestAppContext) {
        for pair in [
            [SashAdjacent::Scrollbar, SashAdjacent::Panel],
            [SashAdjacent::Page, SashAdjacent::Tabs],
            [SashAdjacent::Panel, SashAdjacent::Panel],
        ] {
            assert!(reach_for(pair[0]) + Sash::GAP + reach_for(pair[1]) >= 10.0);
        }
        assert!(reach_for(SashAdjacent::Scrollbar) <= 3.0);
        assert_eq!(reach_for(SashAdjacent::Tabs), 0.0);

        let (view, cx) = cx.add_window_view(|_, _| Stacked {
            height: 300.0,
            above: SashAdjacent::Page,
            tab_presses: 0,
        });
        cx.simulate_resize(size(px(800.0), px(600.0)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        for (above, y, caught) in [
            (SashAdjacent::Page, 289.5, false),
            (SashAdjacent::Page, 290.5, true),
            (SashAdjacent::Page, 300.5, true),
            (SashAdjacent::Page, 301.5, false),
            (SashAdjacent::Page, 303.5, false),
            (SashAdjacent::Scrollbar, 296.5, false),
            (SashAdjacent::Scrollbar, 297.5, true),
        ] {
            view.update(cx, |panes, cx| {
                panes.above = above;
                cx.notify();
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let at = point(px(400.0), px(y));
            cx.simulate_mouse_move(at, None, Modifiers::none());
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let lit = cx.read(|cx| painted_sash("stacked-sash", cx).unwrap().lit);
            assert_eq!(lit, caught, "line at y={y}");
            cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
            let held = cx.read(|cx| Sash::is_dragging("stacked-sash", cx));
            assert_eq!(held, caught, "grip at y={y}");
            cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        }
        assert_eq!(cx.read(|cx| view.read(cx).tab_presses), 2);
        cx.simulate_mouse_down(
            point(px(400.0), px(299.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.simulate_mouse_move(
            point(px(400.0), px(339.0)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        assert_eq!(cx.read(|cx| view.read(cx).height), 340.0);
    }

    #[gpui::test]
    fn sash_look_catching_limit_escape_double_click_and_keys(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| Panels {
            width: 300.0,
            committed: Vec::new(),
        });
        cx.simulate_resize(size(px(1000.0), px(600.0)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let (border, primary) = cx.read(Sash::line_colors);
        let painted = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| painted_sash("test-sash", cx).expect("sash painted"))
        };
        let state = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| (view.read(cx).width, Sash::is_dragging("test-sash", cx)))
        };
        let left = Some(MouseButton::Left);
        let none = Modifiers::none();

        // Rest: 1 px hairline in theme.border at x = 699..700.
        let rest = painted(cx);
        assert!(!rest.lit);
        assert_eq!(rest.color, border);
        assert_eq!(rest.line.size.width, px(1.0));
        assert_eq!(rest.line.origin.x, px(699.0));

        // Catching area: 3 px over scrollbar (left), 8 px over panel (right) + 1 px hairline.
        for (x, caught) in [(695.0, false), (696.5, true), (707.5, true), (709.0, false)] {
            let at = point(px(x), px(300.0));
            cx.simulate_mouse_down(at, MouseButton::Left, none);
            assert_eq!(state(cx).1, caught, "x={x}");
            cx.simulate_mouse_up(at, MouseButton::Left, none);
            assert_eq!(state(cx), (300.0, false), "x={x}");
        }

        // Hover: 3 px primary line centered on the 1 px hairline.
        cx.simulate_mouse_move(point(px(702.0), px(300.0)), None, none);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let hovered = painted(cx);
        assert!(hovered.lit);
        assert_eq!(hovered.color, primary);
        assert_eq!(hovered.line.size.width, px(3.0));
        assert_eq!(hovered.line.origin.x, px(698.0));

        // Drag past max limit (500), move partially back while still past edge, then return past edge.
        cx.simulate_mouse_down(point(px(699.0), px(300.0)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(400.0), px(300.0)), left, none);
        assert_eq!(state(cx), (500.0, true));
        // Still 50 px past the edge at 499: stays clamped at 500.
        cx.simulate_mouse_move(point(px(450.0), px(300.0)), left, none);
        assert_eq!(state(cx), (500.0, true));
        // Back past the edge at 499 -> now shrinks.
        cx.simulate_mouse_move(point(px(550.0), px(300.0)), left, none);
        assert_eq!(state(cx), (449.0, true));

        // Escape cancels and restores start width (300) without committing.
        let commits_before = cx.read(|cx| view.read(cx).committed.len());
        cx.simulate_keystrokes("escape");
        assert_eq!(state(cx), (300.0, false));
        assert_eq!(cx.read(|cx| view.read(cx).committed.len()), commits_before);

        // So does the window losing activation, and a later click commits nothing.
        cx.update(|window, _| window.activate_window());
        cx.simulate_mouse_down(point(px(699.0), px(300.0)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(600.0), px(300.0)), left, none);
        assert_eq!(state(cx), (399.0, true));
        cx.deactivate_window();
        assert_eq!(state(cx), (300.0, false));
        cx.update(|window, _| window.activate_window());
        cx.simulate_click(point(px(200.0), px(300.0)), none);
        assert_eq!(state(cx), (300.0, false));
        assert_eq!(cx.read(|cx| view.read(cx).committed.len()), commits_before);

        // Release outside window (mouse move with no button) finishes drag cleanly.
        cx.simulate_mouse_down(point(px(699.0), px(300.0)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(600.0), px(300.0)), left, none);
        assert_eq!(state(cx), (399.0, true));
        cx.simulate_mouse_move(point(px(300.0), px(300.0)), None, none);
        assert_eq!(state(cx), (399.0, false));

        // Double click resets to default (300).
        let center = painted(cx).line.center();
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: center,
            modifiers: none,
            click_count: 2,
            first_mouse: false,
        });
        assert_eq!(state(cx), (300.0, false));

        // Keyboard focus lights the 3 px primary line, and arrows/Shift/Home/End work.
        let focus = painted(cx).focus;
        cx.simulate_mouse_move(point(px(10.0), px(10.0)), None, none);
        cx.update(|window, cx| {
            window.focus(&focus, cx);
            window.draw(cx).clear(cx);
        });
        let focused = painted(cx);
        assert!(focused.lit);
        assert_eq!(focused.color, primary);
        assert_eq!(focused.line.size.width, px(3.0));

        cx.simulate_keystrokes("left");
        assert_eq!(state(cx).0, 316.0);
        cx.simulate_keystrokes("shift-right");
        assert_eq!(state(cx).0, 284.0);
        cx.simulate_keystrokes("home");
        assert_eq!(state(cx).0, 200.0);
        cx.simulate_keystrokes("end");
        assert_eq!(state(cx).0, 500.0);
    }

    /// A panel can close under its own drag, for example with its tab.
    #[gpui::test]
    fn a_drag_ends_when_its_sash_is_gone(cx: &mut TestAppContext) {
        struct Two {
            first_shown: bool,
        }
        impl Render for Two {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let sash = |id: &'static str, at: f32| {
                    Sash::new(
                        id,
                        id,
                        Axis::Horizontal,
                        at,
                        SashPanel::Before,
                        [SashAdjacent::Panel; 2],
                        at,
                        50.0..=600.0,
                        at,
                        |_, _, _, _| {},
                    )
                };
                div()
                    .size_full()
                    .relative()
                    .children(self.first_shown.then(|| sash("first", 100.0)))
                    .child(sash("second", 400.0))
            }
        }
        let (view, cx) = cx.add_window_view(|_, _| Two { first_shown: true });
        cx.simulate_resize(size(px(1000.0), px(600.0)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let none = Modifiers::none();
        let at = |x: f32| point(px(x), px(300.0));
        cx.simulate_mouse_down(at(100.0), MouseButton::Left, none);
        assert!(cx.read(|cx| Sash::is_dragging("first", cx)));
        view.update(cx, |two, cx| {
            two.first_shown = false;
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_mouse_up(at(150.0), MouseButton::Left, none);
        assert!(!cx.read(Sash::is_any_dragging));
    }
}
