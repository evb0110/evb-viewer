//! The one owner for every resizable panel edge in EVB Viewer Next.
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
    #[cfg(test)]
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
    pub(crate) fn line_colors(cx: &App) -> (Hsla, Hsla) {
        if let Some(theme) = cx.try_global::<gpui_component::theme::Theme>() {
            (theme.border, theme.primary)
        } else {
            let dark = cx
                .try_global::<crate::shell::settings::Settings>()
                .is_some_and(|s| s.active.dark);
            let colors = crate::shell::theme::Theme::new(dark);
            (colors.border, colors.primary)
        }
    }

    #[cfg(test)]
    pub(crate) fn set_dragging_for_test(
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
        #[cfg(test)]
        let paint_id = id.clone();
        #[cfg(test)]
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

                #[cfg(test)]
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

#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) struct PaintedSash {
    pub(crate) line: Bounds<gpui::Pixels>,
    #[allow(dead_code)]
    pub(crate) grip: Bounds<gpui::Pixels>,
    pub(crate) color: Hsla,
    pub(crate) lit: bool,
    pub(crate) focus: gpui::FocusHandle,
}

#[cfg(test)]
#[derive(Default)]
struct PaintedSashes {
    entries: std::collections::HashMap<ElementId, PaintedSash>,
}

#[cfg(test)]
impl Global for PaintedSashes {}

#[cfg(test)]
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

#[cfg(test)]
pub(crate) fn painted_sash(id: impl Into<ElementId>, cx: &App) -> Option<PaintedSash> {
    let id = id.into();
    cx.try_global::<PaintedSashes>()
        .and_then(|s| s.entries.get(&id).cloned())
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn clear_painted_sashes(cx: &mut App) {
    if cx.has_global::<PaintedSashes>() {
        cx.global_mut::<PaintedSashes>().entries.clear();
    }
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

        cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            crate::ui::install(cx);
        });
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
        cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            crate::ui::install(cx);
        });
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
        cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            crate::ui::install(cx);
        });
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

    /// Table-driven proof over ALL 7 real panel edges in the real `WorkspaceWindow`:
    /// Sidebar, Text Review, Scan Cleanup (Page List & Settings), Assistant, Split Horizontal,
    /// and Split Vertical. Every edge paints the identical 1 px rest / 3 px hover-drag-focus line
    /// and behaves identically for drag, limit-and-back, release outside, Escape, double click,
    /// arrows / Shift+arrows, and Home/End.
    #[gpui::test]
    fn all_real_edges_share_one_look_and_behaviour(cx: &mut TestAppContext) {
        use crate::shell::settings::{
            ASSISTANT_WIDTH_DEFAULT, ASSISTANT_WIDTH_MAX, ASSISTANT_WIDTH_MIN, PreferenceEdit,
            SIDEBAR_WIDTH_DEFAULT, SIDEBAR_WIDTH_MAX, SIDEBAR_WIDTH_MIN, Settings,
        };
        use crate::workspace::layout::{Direction, Node};

        #[derive(Clone, Copy)]
        enum EdgeKind {
            Sidebar,
            TextReview,
            ScanPageList,
            ScanSettings,
            Assistant,
            SplitHorizontal,
            SplitVertical,
        }

        let cases = [
            (
                "sidebar",
                EdgeKind::Sidebar,
                Axis::Horizontal,
                SashPanel::Before,
            ),
            (
                "text-review",
                EdgeKind::TextReview,
                Axis::Horizontal,
                SashPanel::After,
            ),
            (
                "scan-page-list",
                EdgeKind::ScanPageList,
                Axis::Horizontal,
                SashPanel::Before,
            ),
            (
                "scan-settings",
                EdgeKind::ScanSettings,
                Axis::Horizontal,
                SashPanel::After,
            ),
            (
                "assistant",
                EdgeKind::Assistant,
                Axis::Horizontal,
                SashPanel::After,
            ),
            (
                "split-horizontal",
                EdgeKind::SplitHorizontal,
                Axis::Horizontal,
                SashPanel::Before,
            ),
            (
                "split-vertical",
                EdgeKind::SplitVertical,
                Axis::Vertical,
                SashPanel::Before,
            ),
        ];

        for (name, kind, axis, panel) in cases {
            let root = crate::store::testing::scratch(&format!("one-sash-{name}"));
            let (handle, _) = crate::workspace::session::tests::three_tabs(&root, cx);
            let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
            view.simulate_resize(size(px(1400.0), px(900.0)));
            view.run_until_parked();

            // Mount the real view for this edge and collect its sash id, limits, default and size reader.
            let (sash_id, min_size, max_size, default_size, split_id) = match kind {
                EdgeKind::Sidebar => {
                    let id = handle
                        .update(&mut view, |w, window, cx| {
                            let viewer = w.active_viewer().unwrap().clone();
                            viewer.update(cx, |v, cx| {
                                v.toggle_sidebar(window, cx);
                                v.sidebar_sash_id()
                            })
                        })
                        .unwrap();
                    (
                        id,
                        SIDEBAR_WIDTH_MIN as f32,
                        (SIDEBAR_WIDTH_MAX as f32).min(1400.0 - 320.0 - Sash::GAP),
                        SIDEBAR_WIDTH_DEFAULT as f32,
                        None,
                    )
                }
                EdgeKind::TextReview => {
                    let (id, min_w, max_w, default_w) = handle
                        .update(&mut view, |w, window, cx| {
                            let viewer = w.active_viewer().unwrap().clone();
                            viewer.update(cx, |v, cx| {
                                v.toggle_review(window, cx);
                                let id = v.review_sash_id();
                                let def = v.review_effective_width(cx);
                                let (min_w, max_w) = v.review_width_limits(cx);
                                (id, min_w, max_w, def)
                            })
                        })
                        .unwrap();
                    (id, min_w, max_w, default_w, None)
                }
                EdgeKind::ScanPageList => {
                    let (id, max_w) = handle
                        .update(&mut view, |w, window, cx| {
                            let viewer = w.active_viewer().unwrap().clone();
                            viewer.update(cx, |v, cx| {
                                v.open_multi_page_scan_for_test(window, cx);
                                (v.scan_page_list_sash_id(), v.scan_panel_limits().0)
                            })
                        })
                        .unwrap();
                    (id, 128.0, max_w, 224.0, None)
                }
                EdgeKind::ScanSettings => {
                    let (id, max_w) = handle
                        .update(&mut view, |w, window, cx| {
                            let viewer = w.active_viewer().unwrap().clone();
                            viewer.update(cx, |v, cx| {
                                v.toggle_scan(window, cx);
                                (v.scan_settings_sash_id(), v.scan_panel_limits().1)
                            })
                        })
                        .unwrap();
                    view.run_until_parked();
                    let advanced = view.debug_bounds("scan-advanced").unwrap();
                    view.simulate_click(advanced.center(), Modifiers::none());
                    (id, 240.0, max_w, 320.0, None)
                }
                EdgeKind::Assistant => {
                    let id = handle
                        .update(&mut view, |w, window, cx| {
                            Settings::set_preference(
                                PreferenceEdit::AssistantPanelEnabled(true),
                                cx,
                            );
                            crate::assistant::runtime::install_with(
                                Some(root.join("assistant")),
                                true,
                                Vec::new(),
                                cx,
                            );
                            let viewer = w.active_viewer().unwrap().clone();
                            let tab = w.agent_tabs().0.cloned().unwrap();
                            crate::assistant::panel::toggle(Some(tab), Some(viewer), window, cx);
                            crate::assistant::panel::sash_id(window)
                        })
                        .unwrap();
                    (
                        id,
                        ASSISTANT_WIDTH_MIN as f32,
                        (ASSISTANT_WIDTH_MAX as f32).min(1400.0 - 320.0 - Sash::GAP),
                        ASSISTANT_WIDTH_DEFAULT as f32,
                        None,
                    )
                }
                EdgeKind::SplitHorizontal | EdgeKind::SplitVertical => {
                    let dir = if matches!(kind, EdgeKind::SplitHorizontal) {
                        Direction::Right
                    } else {
                        Direction::Down
                    };
                    let pane_id = handle
                        .update(&mut view, |w, _, _| w.agent_tabs().1[0].1.clone())
                        .unwrap();
                    handle
                        .update(&mut view, |w, window, cx| {
                            w.open_split_menu(&pane_id, window, cx);
                            w.choose_split_for_test(dir, window, cx);
                        })
                        .unwrap();
                    view.run_until_parked();
                    let _ = view.update(|window, cx| window.draw(cx));
                    let (split, available) = handle
                        .update(&mut view, |w, _, _| {
                            let split = w.split_ids_for_test().into_iter().next().unwrap();
                            let available = w.split_available_for_test(&split).unwrap();
                            (split, available)
                        })
                        .unwrap();
                    let (min_r, max_r) = Node::split_ratio_bounds(f64::from(available));
                    (
                        ElementId::Name(SharedString::from(format!("divider-{split}"))),
                        (min_r * f64::from(available)) as f32,
                        (max_r * f64::from(available)) as f32,
                        0.5 * available,
                        Some(split),
                    )
                }
            };

            let read_size = |view: &mut gpui::VisualTestContext| -> f32 {
                handle
                    .update(view, |w, _, cx| match kind {
                        EdgeKind::Sidebar => {
                            w.active_viewer().unwrap().read(cx).docked_widths(cx)[0]
                        }
                        EdgeKind::TextReview => w
                            .active_viewer()
                            .unwrap()
                            .read(cx)
                            .review_effective_width(cx),
                        EdgeKind::ScanPageList => {
                            w.active_viewer()
                                .unwrap()
                                .read(cx)
                                .scan_effective_panel_widths()
                                .0
                        }
                        EdgeKind::ScanSettings => {
                            w.active_viewer()
                                .unwrap()
                                .read(cx)
                                .scan_effective_panel_widths()
                                .1
                        }
                        EdgeKind::Assistant => {
                            let persisted = cx.global::<Settings>().active.assistant_width as f32;
                            Sash::live_size(sash_id.clone(), cx).unwrap_or(persisted)
                        }
                        EdgeKind::SplitHorizontal | EdgeKind::SplitVertical => {
                            let sid = split_id.as_ref().unwrap();
                            let ratio = w.split_ratio_for_test(sid).unwrap();
                            let available = w.split_available_for_test(sid).unwrap();
                            (ratio * f64::from(available)) as f32
                        }
                    })
                    .unwrap()
            };

            let draw = |view: &mut gpui::VisualTestContext| {
                view.run_until_parked();
                view.update(|window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                });
            };
            let painted = |view: &mut gpui::VisualTestContext| -> PaintedSash {
                view.read(|cx| {
                    painted_sash(sash_id.clone(), cx)
                        .unwrap_or_else(|| panic!("{name}: sash {sash_id:?} was not painted"))
                })
            };
            let line_thickness = |p: &PaintedSash| -> f32 {
                match axis {
                    Axis::Horizontal => f32::from(p.line.size.width),
                    Axis::Vertical => f32::from(p.line.size.height),
                }
            };
            let line_start = |p: &PaintedSash| -> f32 {
                match axis {
                    Axis::Horizontal => f32::from(p.line.origin.x),
                    Axis::Vertical => f32::from(p.line.origin.y),
                }
            };
            let offset_pt = |base: Point<gpui::Pixels>, delta: f32| match axis {
                Axis::Horizontal => point(base.x + px(delta), base.y),
                Axis::Vertical => point(base.x, base.y + px(delta)),
            };
            let grow_sign = match panel {
                SashPanel::Before => 1.0_f32,
                SashPanel::After => -1.0_f32,
            };

            let none = Modifiers::none();
            let left = Some(MouseButton::Left);

            // Ensure pointer is away from the sash for Rest check.
            view.simulate_mouse_move(point(px(2.0), px(2.0)), None, none);
            draw(&mut view);
            let (border, primary) = view.read(Sash::line_colors);

            // 1. Rest: 1 px hairline in theme.border.
            let rest = painted(&mut view);
            assert!(!rest.lit, "{name}: rest must not be lit");
            assert_eq!(rest.color, border, "{name}: rest color");
            assert_eq!(line_thickness(&rest), 1.0, "{name}: rest thickness");

            // 2. Hover: 3 px primary line centered on the rest hairline.
            let center = rest.line.center();
            view.simulate_mouse_move(center, None, none);
            draw(&mut view);
            let hovered = painted(&mut view);
            assert!(hovered.lit, "{name}: hover must be lit");
            assert_eq!(hovered.color, primary, "{name}: hover color");
            assert_eq!(line_thickness(&hovered), 3.0, "{name}: hover thickness");
            assert!(
                (line_start(&hovered) - (line_start(&rest) - 1.0)).abs() < 0.01,
                "{name}: hover line must be centered on rest hairline"
            );

            // 3. Drag + limit and back + Escape restore.
            let start_size = read_size(&mut view);
            view.simulate_mouse_down(center, MouseButton::Left, none);
            draw(&mut view);
            assert!(
                view.read(|cx| Sash::is_dragging(sash_id.clone(), cx)),
                "{name}: dragging must be active"
            );
            let dragging_paint = painted(&mut view);
            assert!(dragging_paint.lit, "{name}: dragging must be lit");
            assert_eq!(dragging_paint.color, primary, "{name}: dragging color");
            assert_eq!(
                line_thickness(&dragging_paint),
                3.0,
                "{name}: dragging thickness"
            );

            let overshoot = (max_size - start_size) + 120.0;
            view.simulate_mouse_move(offset_pt(center, grow_sign * overshoot), left, none);
            draw(&mut view);
            assert!(
                (read_size(&mut view) - max_size).abs() <= 1.5,
                "{name}: drag past max should clamp to {max_size}, got {}",
                read_size(&mut view)
            );
            // Move back 60 px while still 60 px past the max edge: stays clamped at max!
            view.simulate_mouse_move(
                offset_pt(center, grow_sign * (overshoot - 60.0)),
                left,
                none,
            );
            draw(&mut view);
            assert!(
                (read_size(&mut view) - max_size).abs() <= 1.5,
                "{name}: pointer still past edge must remain clamped at {max_size}, got {}",
                read_size(&mut view)
            );
            // Move back past the max edge by 40 px: moves again!
            view.simulate_mouse_move(
                offset_pt(center, grow_sign * (max_size - start_size - 40.0)),
                left,
                none,
            );
            draw(&mut view);
            assert!(
                (read_size(&mut view) - (max_size - 40.0)).abs() <= 2.0,
                "{name}: moving back past edge should reach {}, got {}",
                max_size - 40.0,
                read_size(&mut view)
            );

            // Escape restores start size and ends drag.
            view.simulate_keystrokes("escape");
            draw(&mut view);
            assert!(
                !view.read(|cx| Sash::is_dragging(sash_id.clone(), cx)),
                "{name}: Escape must end drag"
            );
            assert!(
                (read_size(&mut view) - start_size).abs() <= 1.5,
                "{name}: Escape must restore {start_size}, got {}",
                read_size(&mut view)
            );

            // 4. Release outside window (mouse move with no button pressed).
            let c2 = painted(&mut view).line.center();
            let step_dir = if start_size + 32.0 <= max_size {
                32.0
            } else {
                -32.0
            };
            view.simulate_mouse_down(c2, MouseButton::Left, none);
            view.simulate_mouse_move(offset_pt(c2, grow_sign * step_dir), left, none);
            view.simulate_mouse_move(point(px(5.0), px(5.0)), None, none);
            draw(&mut view);
            assert!(
                !view.read(|cx| Sash::is_dragging(sash_id.clone(), cx)),
                "{name}: release outside must end drag"
            );
            assert!(
                (read_size(&mut view) - (start_size + step_dir)).abs() <= 2.0,
                "{name}: release outside must keep {}, got {}",
                start_size + step_dir,
                read_size(&mut view)
            );

            // 5. Double click resets to default size.
            let c3 = painted(&mut view).line.center();
            view.simulate_event(MouseDownEvent {
                button: MouseButton::Left,
                position: c3,
                modifiers: none,
                click_count: 2,
                first_mouse: false,
            });
            draw(&mut view);
            assert!(
                !view.read(|cx| Sash::is_dragging(sash_id.clone(), cx)),
                "{name}: double click must not leave drag active"
            );
            assert!(
                (read_size(&mut view) - default_size).abs() <= 2.0,
                "{name}: double click must reset to {default_size}, got {}",
                read_size(&mut view)
            );

            // 6. Keyboard focus lights 3 px primary line; arrows (16), Shift+arrows (32), Home/End.
            let focus = painted(&mut view).focus;
            view.simulate_mouse_move(point(px(2.0), px(2.0)), None, none);
            view.update(|window, cx| {
                window.focus(&focus, cx);
                window.draw(cx).clear(cx);
            });
            let focused = painted(&mut view);
            assert!(focused.lit, "{name}: focus must be lit");
            assert_eq!(focused.color, primary, "{name}: focus color");
            assert_eq!(line_thickness(&focused), 3.0, "{name}: focus thickness");

            let before_keys = read_size(&mut view);
            let (pos_key, shift_neg_key) = match axis {
                Axis::Horizontal => ("right", "shift-left"),
                Axis::Vertical => ("down", "shift-up"),
            };
            view.simulate_keystrokes(pos_key);
            draw(&mut view);
            let expected_after_arrow = (before_keys + grow_sign * 16.0).clamp(min_size, max_size);
            assert!(
                (read_size(&mut view) - expected_after_arrow).abs() <= 2.0,
                "{name}: {pos_key} should move to {expected_after_arrow}, got {}",
                read_size(&mut view)
            );
            let after_arrow = read_size(&mut view);
            view.simulate_keystrokes(shift_neg_key);
            draw(&mut view);
            let expected_after_shift = (after_arrow - grow_sign * 32.0).clamp(min_size, max_size);
            assert!(
                (read_size(&mut view) - expected_after_shift).abs() <= 2.0,
                "{name}: {shift_neg_key} should move to {expected_after_shift}, got {}",
                read_size(&mut view)
            );

            view.simulate_keystrokes("home");
            draw(&mut view);
            assert!(
                (read_size(&mut view) - min_size).abs() <= 2.0,
                "{name}: Home should reach {min_size}, got {}",
                read_size(&mut view)
            );

            view.simulate_keystrokes("end");
            draw(&mut view);
            assert!(
                (read_size(&mut view) - max_size).abs() <= 2.0,
                "{name}: End should reach {max_size}, got {}",
                read_size(&mut view)
            );

            view.update(|window, _| window.remove_window());
            view.run_until_parked();
            let _ = std::fs::remove_dir_all(&root);
        }
    }
}
