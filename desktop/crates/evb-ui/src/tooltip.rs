//! Hover, keyboard-focus, and note tooltips owned by `evb-ui`.
//!
//! What GPUI counts as hovered also counts for a tooltip: both read the hit test that every frame
//! makes anew, so it does not matter whether the pointer moved or a scroll, a key or the layout
//! moved something under it. A tooltip shows once the same thing has been under the pointer, in
//! the same place, for 400 ms (`TOOLTIP_DELAY`). It closes when that ends, when its words change,
//! on a press or Escape (until the pointer leaves) and while a menu or select is open.
//! Keyboard-focused controls can additionally render `focus_tooltip_overlay` so
//! tooltips appear on keyboard focus as well.

use crate::{Look, WindowOverlays, motion, tokens};
use gpui::{
    AnyElement, AnyTooltip, AnyView, App, AppContext as _, AvailableSpace, Bounds, DispatchPhase,
    Edges, ElementId, Global, GlobalElementId, Hitbox, HitboxBehavior, InteractiveElement as _,
    IntoElement, MouseDownEvent, MouseMoveEvent, ParentElement, Pixels, Render, Role, SharedString,
    StatefulInteractiveElement, Styled as _, Task, Window, WindowId, anchored, canvas, deferred,
    div, point, prelude::FluentBuilder as _, px, size,
};
use std::{cell::RefCell, rc::Rc, time::Duration};

/// Stable's tooltip delay (400 ms).
pub const TOOLTIP_DELAY: Duration = Duration::from_millis(400);

/// Stable's `--app-tooltip-max-inline-size` (22rem).
const MAX_WIDTH: f32 = 352.;

/// Paint priority for keyboard-focus tooltips (below menus at 100).
const FOCUS_TOOLTIP_PRIORITY: usize = 95;

#[derive(Clone, PartialEq, Eq)]
struct TooltipSpec {
    label: SharedString,
    shortcut: SharedString,
    detail: SharedString,
    /// Belongs to a control inside a menu, so an open menu does not hide it.
    in_menu: bool,
}

impl TooltipSpec {
    /// Whether an open menu covers this tooltip's control in `window`, or Escape put it away.
    fn hidden(&self, window: &Window, cx: &App) -> bool {
        !self.in_menu && WindowOverlays::menu_open(window, cx)
            || WindowOverlays::tooltips_dismissed(window, cx)
    }
}

/// The thing with a tooltip that is under the pointer.
struct Target {
    window: WindowId,
    id: GlobalElementId,
    spec: TooltipSpec,
    /// From the newest frame that drew it.
    hitbox: Hitbox,
    /// Pressed: no tooltip until the pointer leaves it.
    pressed: bool,
    /// Counts the delay. A change under the pointer drops it.
    rest: Option<Task<()>>,
    shown: Option<AnyTooltip>,
}

/// There is one pointer, so there is one target for all windows.
#[derive(Clone, Default)]
struct Pointed(Rc<RefCell<Option<Target>>>);

impl Global for Pointed {}

impl Pointed {
    fn of(cx: &mut App) -> Self {
        match cx.try_global::<Self>() {
            Some(pointed) => pointed.clone(),
            None => cx.default_global::<Self>().clone(),
        }
    }

    /// The target has rested for its delay.
    fn show(window: &mut Window, cx: &mut App) {
        let pointed = Self::of(cx);
        let mut target = pointed.0.borrow_mut();
        let Some(target) = target.as_mut() else {
            return;
        };
        if !target.hitbox.is_hovered(window) || !pointer_in(window) || !in_front(window) {
            target.rest = None;
        } else if !target.spec.hidden(window, cx) {
            let spec = target.spec.clone();
            target.shown = Some(AnyTooltip {
                view: cx.new(|_| AppTooltipView(spec)).into(),
                mouse_position: window.mouse_position(),
                check_visible_and_update: Rc::new(|_, window, cx| Self::still_shown(window, cx)),
            });
            window.refresh();
        }
    }

    /// Asked while a frame is laid out, before its hit test.
    fn still_shown(window: &Window, cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|pointed| {
            pointed.0.borrow().as_ref().is_some_and(|target| {
                let hitbox = &target.hitbox;
                target.shown.is_some()
                    && hitbox
                        .bounds
                        .intersect(&hitbox.content_mask.bounds)
                        .contains(&window.mouse_position())
                    && !window.last_input_was_keyboard()
                    && pointer_in(window)
                    && in_front(window)
                    && !target.spec.hidden(window, cx)
            })
        })
    }
}

/// GPUI's test windows never have the pointer and are never in front.
const IN_TEST: bool = cfg!(any(test, feature = "test-support"));

/// GPUI keeps the last place of a pointer that has left the window.
fn pointer_in(window: &Window) -> bool {
    IN_TEST || window.is_window_hovered()
}

fn in_front(window: &Window) -> bool {
    IN_TEST || window.is_window_active()
}

/// One element with a tooltip, in one frame.
struct TooltipAnchor {
    id: GlobalElementId,
    spec: TooltipSpec,
    hitbox: Hitbox,
    delay: Duration,
}

impl TooltipAnchor {
    fn is(&self, target: &Target, window: &Window) -> bool {
        target.window == window.window_handle().window_id() && target.id == self.id
    }

    /// Carries the target into this frame, or begins its delay again when it has changed.
    fn prepaint(&self, window: &mut Window, cx: &mut App) {
        let pointed = Pointed::of(cx);
        let mut slot = pointed.0.borrow_mut();
        let Some(target) = slot.as_mut().filter(|target| self.is(target, window)) else {
            return;
        };
        // The hit test is still that of the last frame.
        if !target.hitbox.should_handle_scroll(window) {
            *slot = None;
            return;
        }
        if target.spec != self.spec || target.hitbox.bounds != self.hitbox.bounds {
            target.spec = self.spec.clone();
            target.rest = None;
            target.shown = None;
        }
        target.hitbox = self.hitbox.clone();
        if let Some(tooltip) = &target.shown {
            window.set_tooltip(tooltip.clone());
        }
    }

    /// Asks the hit test, after a frame has changed it or the pointer has moved or pressed.
    fn point(&self, pressed: bool, window: &mut Window, cx: &mut App) {
        let pointed = Pointed::of(cx);
        let mut slot = pointed.0.borrow_mut();
        let showed = slot.as_ref().is_some_and(|target| target.shown.is_some());
        let ours = slot.as_ref().is_some_and(|target| self.is(target, window));
        // The press that brings the window to the front counts.
        let hovered = self.hitbox.is_hovered(window) && pointer_in(window);
        if !hovered || !pressed && !in_front(window) {
            if !ours {
                return;
            }
            // After a key nothing counts as hovered, but the pointer has not left.
            if self.hitbox.should_handle_scroll(window) && pointer_in(window) {
                if let Some(target) = slot.as_mut() {
                    target.rest = None;
                    target.shown = None;
                }
            } else {
                *slot = None;
            }
        } else {
            if !ours {
                // A control inside a row goes before the row.
                if slot.as_ref().is_some_and(|target| {
                    target.window == window.window_handle().window_id()
                        && target.id.len() >= self.id.len()
                        && target.hitbox.is_hovered(window)
                }) {
                    return;
                }
                if WindowOverlays::tooltips_dismissed(window, cx) {
                    WindowOverlays::arm_tooltips(window, cx);
                }
            }
            let target = match &mut *slot {
                Some(target) if ours => target,
                slot => slot.insert(Target {
                    window: window.window_handle().window_id(),
                    id: self.id.clone(),
                    spec: self.spec.clone(),
                    hitbox: self.hitbox.clone(),
                    pressed: false,
                    rest: None,
                    shown: None,
                }),
            };
            if pressed {
                target.pressed = true;
                target.rest = None;
                target.shown = None;
            } else if !target.pressed && target.rest.is_none() {
                let delay = self.delay;
                target.rest = Some(window.spawn(cx, async move |cx| {
                    cx.background_executor().timer(delay).await;
                    let _ = cx.update(Pointed::show);
                }));
            }
        }
        if showed && slot.as_ref().is_none_or(|target| target.shown.is_none()) {
            window.defer(cx, |window, _| window.refresh());
        }
    }
}

/// Styled hover tooltip surface matching Stable's popover/tooltip tokens.
fn tooltip_box(
    label: SharedString,
    shortcut: SharedString,
    detail: SharedString,
    cx: &App,
) -> AnyElement {
    let look = Look::of(cx);
    let theme = look.theme();
    div()
        .child(
            // Wrap in a child so the outer margin stays outside the tooltip border.
            div()
                .id("tooltip-popup")
                .role(Role::Tooltip)
                .flex()
                .items_center()
                .font_family(tokens::FONT_UI[0])
                .m_3()
                .bg(theme.overlay)
                .text_color(theme.text)
                .border_1()
                .border_color(theme.border)
                .shadow_md()
                .rounded(px(tokens::CONTROL_RADIUS))
                .justify_between()
                .py_0p5()
                .px_2()
                .text_size(look.font_px(tokens::FONT_SIZE_SM))
                .gap_3()
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .child(tooltip_body(label, shortcut, detail, cx)),
                ),
        )
        .into_any_element()
}

struct StaticTooltipView {
    label: SharedString,
    shortcut: SharedString,
    detail: SharedString,
}

impl Render for StaticTooltipView {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        tooltip_box(
            self.label.clone(),
            self.shortcut.clone(),
            self.detail.clone(),
            cx,
        )
    }
}

/// Builds a standalone tooltip view with the standard `evb-ui` tooltip box.
pub fn tooltip_view(
    label: impl Into<SharedString>,
    shortcut: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    cx: &mut App,
) -> AnyView {
    let label = label.into();
    let shortcut = shortcut.into();
    let detail = detail.into();
    cx.new(|_| StaticTooltipView {
        label,
        shortcut,
        detail,
    })
    .into()
}

struct AppTooltipView(TooltipSpec);

impl Render for AppTooltipView {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let TooltipSpec {
            label,
            shortcut,
            detail,
            ..
        } = self.0.clone();
        motion::menu_in(
            div().child(tooltip_box(label, shortcut, detail, cx)),
            "tooltip-in",
        )
    }
}

/// Inner content of a tooltip: label, optional muted shortcut, and optional muted detail line.
pub fn tooltip_body(
    label: SharedString,
    shortcut: SharedString,
    detail: SharedString,
    cx: &App,
) -> AnyElement {
    let look = Look::of(cx);
    let muted = look.theme().muted;
    div()
        .debug_selector(|| "app-tooltip-body".into())
        .flex()
        .flex_col()
        .gap_0p5()
        .max_w(px(MAX_WIDTH))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().min_w_0().whitespace_normal().child(label))
                .when(!shortcut.is_empty(), |tip| {
                    tip.child(
                        div()
                            .flex_none()
                            .text_size(look.font_px(tokens::FONT_SIZE_XS))
                            .text_color(muted)
                            .child(shortcut),
                    )
                }),
        )
        .when(!detail.is_empty(), |tip| {
            tip.child(
                div()
                    .text_size(look.font_px(tokens::FONT_SIZE_XS))
                    .text_color(muted)
                    .whitespace_normal()
                    .child(detail),
            )
        })
        .into_any_element()
}

/// Attaches a lifecycle-managed hover tooltip to any stateful GPUI element.
///
/// The rules are at the top of this file. They hold for every list and panel, which add nothing.
pub trait TooltipExt: StatefulInteractiveElement + ParentElement + Sized {
    /// Attaches a hover tooltip with `label`, optional `shortcut`, and
    /// Stable's 400 ms delay (`TOOLTIP_DELAY`).
    fn app_tooltip(
        self,
        label: impl Into<SharedString>,
        shortcut: impl Into<SharedString>,
    ) -> Self {
        self.app_tooltip_with(label, shortcut, "", TOOLTIP_DELAY)
    }

    /// Attaches a hover tooltip with `label`, optional `shortcut`, optional
    /// muted `detail` (for example, a disabled reason), and a custom show delay.
    fn app_tooltip_with(
        self,
        label: impl Into<SharedString>,
        shortcut: impl Into<SharedString>,
        detail: impl Into<SharedString>,
        delay: Duration,
    ) -> Self {
        self.app_tooltip_when(label, shortcut, detail, delay, || true)
    }

    /// Attaches a hover tooltip to an icon or a colour inside an open menu.
    fn menu_tooltip(self, label: impl Into<SharedString>) -> Self {
        let spec = TooltipSpec {
            label: label.into(),
            shortcut: "".into(),
            detail: "".into(),
            in_menu: true,
        };
        attach(self, spec, TOOLTIP_DELAY, || true)
    }

    fn app_tooltip_when(
        self,
        label: impl Into<SharedString>,
        shortcut: impl Into<SharedString>,
        detail: impl Into<SharedString>,
        delay: Duration,
        visible: impl Fn() -> bool + 'static,
    ) -> Self {
        let spec = TooltipSpec {
            label: label.into(),
            shortcut: shortcut.into(),
            detail: detail.into(),
            in_menu: false,
        };
        attach(self, spec, delay, visible)
    }
}

fn attach<E: TooltipExt>(
    element: E,
    spec: TooltipSpec,
    delay: Duration,
    visible: impl Fn() -> bool + 'static,
) -> E {
    element.child(
        canvas(
            move |bounds, window, cx| {
                visible().then(|| {
                    let name = ElementId::Name("app-tooltip-anchor".into());
                    let anchor = TooltipAnchor {
                        id: window.with_global_id(name, |id, _| id.clone()),
                        spec,
                        hitbox: window.insert_hitbox(bounds, HitboxBehavior::Normal),
                        delay,
                    };
                    anchor.prepaint(window, cx);
                    Rc::new(anchor)
                })
            },
            |_, anchor, window, cx| {
                let Some(anchor) = anchor else {
                    return;
                };
                anchor.point(false, window, cx);
                // These two are all that a row in a long list costs while nothing happens;
                // `gpui::StatefulInteractiveElement::tooltip` would add four.
                let moved = anchor.clone();
                window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        moved.point(false, window, cx);
                    }
                });
                window.on_mouse_event(move |_: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        anchor.point(true, window, cx);
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full(),
    )
}

impl<E: StatefulInteractiveElement + ParentElement + Sized> TooltipExt for E {}

/// Renders a keyboard-focus tooltip anchored cleanly beneath `bounds`, clamped
/// inside the window, suppressed while any menu is open or dismissed in `window`.
pub fn focus_tooltip_overlay(
    label: SharedString,
    shortcut: SharedString,
    detail: SharedString,
    bounds: Bounds<Pixels>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    if WindowOverlays::menu_open(window, cx) || WindowOverlays::tooltips_dismissed(window, cx) {
        return None;
    }
    let look = Look::of(cx);
    let theme = look.theme();
    let position = point(bounds.left(), bounds.bottom() + px(6.));
    Some(
        deferred(
            anchored()
                .position(position)
                .snap_to_window_with_margin(Edges::all(px(8.)))
                .child(
                    div()
                        .id("focus-tooltip")
                        .px_2p5()
                        .py_1()
                        .rounded(px(tokens::RADIUS_MD))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.overlay)
                        .text_color(theme.text)
                        .text_size(look.font_px(tokens::FONT_SIZE_XS))
                        .shadow_md()
                        .child(tooltip_body(label, shortcut, detail, cx)),
                ),
        )
        .with_priority(FOCUS_TOOLTIP_PRIORITY)
        .into_any_element(),
    )
}

/// Renders Stable's `PdfNoteTooltip`, for a note's marker or a link on the page,
/// under the name `id`, anchored 8 px below `marker_bounds`,
/// wrapped and clamped inside the window, respecting per-window tooltip dismissal
/// and open menus.
pub fn note_tooltip_overlay(
    id: &'static str,
    label: SharedString,
    marker_bounds: Bounds<Pixels>,
    window_width: Pixels,
    cx: &App,
) -> Option<AnyElement> {
    let look = Look::of(cx);
    let theme = look.theme();
    let border = theme.border;
    let background = theme.overlay;
    let foreground = theme.text;
    Some(
        deferred(canvas(
            move |_, window, cx| {
                if WindowOverlays::menu_open(window, cx)
                    || WindowOverlays::tooltips_dismissed(window, cx)
                {
                    return None;
                }
                let gap = px(8.);
                let margin = gap + window.client_inset().unwrap_or_default();
                let height = window.viewport_size().height;
                let mut card = div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .role(Role::Tooltip)
                    .aria_label(label.clone())
                    .max_w((window_width - margin * 2.).clamp(px(0.), px(MAX_WIDTH)))
                    .max_h((height - margin * 2.).max(px(0.)))
                    .overflow_hidden()
                    .px_2p5()
                    .py_1()
                    .rounded(px(tokens::RADIUS_MD))
                    .border_1()
                    .border_color(border)
                    .bg(background)
                    .text_color(foreground)
                    .text_size(Look::of(cx).font_px(tokens::FONT_SIZE_XS))
                    .shadow_md()
                    .child(div().min_w_0().whitespace_normal().child(label))
                    .into_any_element();
                let measured = card.layout_as_root(
                    size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
                    window,
                    cx,
                );
                let right = (window_width - margin - measured.width).max(margin);
                let bottom = (height - margin - measured.height).max(margin);
                let x = (marker_bounds.center().x - measured.width / 2.).clamp(margin, right);
                let below = marker_bounds.bottom() + gap;
                let above = marker_bounds.top() - gap - measured.height;
                let y = if below > bottom && above >= margin {
                    above
                } else {
                    below.clamp(margin, bottom)
                };
                card.prepaint_at(point(x, y), window, cx);
                Some(card)
            },
            |_, card, window, cx| {
                if let Some(mut card) = card {
                    card.paint(window, cx);
                }
            },
        ))
        .with_priority(FOCUS_TOOLTIP_PRIORITY)
        .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, ElementId, MouseButton, TestAppContext, VisualTestContext};

    #[gpui::test]
    fn note_tooltip_centers_and_stays_inside_window_edges(cx: &mut TestAppContext) {
        struct NoteProbe(Bounds<Pixels>);

        impl Render for NoteProbe {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div().children(note_tooltip_overlay(
                    "note-marker-tooltip",
                    "Synthetic sticky note".into(),
                    self.0,
                    window.viewport_size().width,
                    cx,
                ))
            }
        }

        cx.update(|cx| cx.set_global(Look::default()));
        for (x, y) in [(400., 200.), (12., 200.), (788., 200.), (400., 588.)] {
            let marker = Bounds::centered_at(point(px(x), px(y)), size(px(16.), px(16.)));
            let window = cx.open_window(size(px(800.), px(600.)), |_, _| NoteProbe(marker));
            let mut visual = VisualTestContext::from_window(window.into(), cx);
            draw(&mut visual);
            let card = visual.debug_bounds("note-marker-tooltip").unwrap();
            assert!(card.left() >= px(8.) && card.right() <= px(792.));
            if x == 400. {
                assert!((card.center().x - px(x)).abs() <= px(1.));
            }
            if y == 588. {
                assert_eq!(card.bottom(), marker.top() - px(8.));
            } else {
                assert_eq!(card.top(), marker.bottom() + px(8.));
            }
        }
    }

    struct RowListProbe {
        rows: Vec<&'static str>,
        unique_ids: bool,
    }

    impl Render for RowListProbe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let mut root = div()
                .id("rows")
                .size_full()
                .flex()
                .flex_col()
                .overflow_y_scroll();
            for (index, label) in self.rows.iter().enumerate() {
                let id = if self.unique_ids {
                    ElementId::from(SharedString::from(*label))
                } else {
                    ElementId::from(("row", index))
                };
                let tip = *label;
                root = root.child(
                    div()
                        .id(id)
                        .w(px(200.))
                        .h(px(30.))
                        .flex_none()
                        .app_tooltip(tip, "")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if index < this.rows.len() {
                                this.rows.remove(index);
                                cx.notify();
                            }
                        }))
                        .child(*label),
                );
            }
            root
        }
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    fn tooltip_quads_painted(cx: &mut VisualTestContext) -> usize {
        draw(cx);
        cx.update(|window, cx| {
            let popover: gpui::Background = Look::of(cx).theme().overlay.into();
            window
                .painted_quads()
                .iter()
                .filter(|quad| quad.background == popover)
                .count()
        })
    }

    fn open_probe(
        cx: &mut TestAppContext,
        rows: Vec<&'static str>,
        unique_ids: bool,
    ) -> (VisualTestContext, gpui::Entity<RowListProbe>) {
        cx.update(|cx| {
            cx.set_global(Look::default());
            // Judges the finished tooltip, not its fade.
            cx.set_reduce_motion(true);
        });
        let window = cx.open_window(size(px(400.), px(300.)), |_, _| RowListProbe {
            rows,
            unique_ids,
        });
        let probe = window.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        draw(&mut cx);
        (cx, probe)
    }

    /// The pointer stays where it is and the rows pass under it.
    #[gpui::test]
    fn tooltip_follows_what_comes_to_rest_under_the_pointer(cx: &mut TestAppContext) {
        let rows = (0..40).map(|row| &*format!("Page {row}").leak()).collect();
        let (mut cx, probe) = open_probe(cx, rows, true);
        let rest = |cx: &mut VisualTestContext, time: Duration| {
            cx.executor().advance_clock(time);
            cx.run_until_parked();
            tooltip_quads_painted(cx)
        };
        let (short, rested) = (Duration::from_millis(100), TOOLTIP_DELAY);
        let pointer = point(px(50.), px(15.));
        cx.simulate_mouse_move(pointer, None, Default::default());
        assert_eq!(rest(&mut cx, rested), 1, "a movement brings the tooltip");

        // A scroll of 1.2 seconds. Most of its steps leave the same row under the pointer.
        for step in 0..12 {
            cx.simulate_event(gpui::ScrollEvent {
                position: pointer,
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-8.))),
                ..Default::default()
            });
            assert_eq!(tooltip_quads_painted(&mut cx), 0, "hides at step {step}");
            assert_eq!(rest(&mut cx, short), 0, "nothing shows at step {step}");
        }
        assert_eq!(
            rest(&mut cx, rested - short * 2),
            0,
            "the delay is the same"
        );
        assert_eq!(rest(&mut cx, short), 1, "the row at rest shows its tooltip");

        // Without a scroll, another row comes under the pointer.
        probe.update(&mut cx, |this, cx| {
            this.rows.insert(0, "New page");
            cx.notify();
        });
        assert_eq!(rest(&mut cx, short), 0, "the row has moved away");
        assert_eq!(rest(&mut cx, rested), 1, "its successor shows its tooltip");
    }

    #[gpui::test]
    fn tooltip_closes_when_index_keyed_row_is_removed(cx: &mut TestAppContext) {
        let (mut cx, probe) = open_probe(cx, vec!["Missing.pdf", "Keep.pdf"], false);
        let row0 = point(px(50.), px(15.));
        cx.simulate_mouse_move(row0, None, Default::default());
        cx.executor()
            .advance_clock(TOOLTIP_DELAY + Duration::from_millis(50));
        cx.run_until_parked();
        assert!(
            tooltip_quads_painted(&mut cx) > 0,
            "hovered row should show its tooltip"
        );

        probe.update(&mut cx, |this, cx| {
            this.rows.remove(0);
            cx.notify();
        });
        assert_eq!(
            tooltip_quads_painted(&mut cx),
            0,
            "removed row's tooltip must close immediately even when the next row shifts into its index"
        );
    }

    #[gpui::test]
    fn tooltip_closes_when_unique_element_is_removed(cx: &mut TestAppContext) {
        let (mut cx, probe) = open_probe(cx, vec!["ClosedTab.pdf", "KeepTab.pdf"], true);
        let row0 = point(px(50.), px(15.));
        cx.simulate_mouse_move(row0, None, Default::default());
        cx.executor()
            .advance_clock(TOOLTIP_DELAY + Duration::from_millis(50));
        cx.run_until_parked();
        assert!(
            tooltip_quads_painted(&mut cx) > 0,
            "hovered tab should show its tooltip"
        );

        probe.update(&mut cx, |this, cx| {
            this.rows.remove(0);
            cx.notify();
        });
        assert_eq!(
            tooltip_quads_painted(&mut cx),
            0,
            "closed tab's tooltip must close immediately when the tab disappears"
        );
    }

    #[gpui::test]
    fn tooltip_closes_when_label_changes_while_hovered(cx: &mut TestAppContext) {
        let (mut cx, probe) = open_probe(cx, vec!["OldName.pdf"], false);
        let row0 = point(px(50.), px(15.));
        cx.simulate_mouse_move(row0, None, Default::default());
        cx.executor()
            .advance_clock(TOOLTIP_DELAY + Duration::from_millis(50));
        cx.run_until_parked();
        assert!(
            tooltip_quads_painted(&mut cx) > 0,
            "hovered element should show its tooltip"
        );

        probe.update(&mut cx, |this, cx| {
            this.rows[0] = "NewName.pdf";
            cx.notify();
        });
        assert_eq!(
            tooltip_quads_painted(&mut cx),
            0,
            "changing the element's tooltip label while hovered must close the stale tooltip"
        );
    }

    #[gpui::test]
    fn pending_tooltip_does_not_appear_after_click_removes_row(cx: &mut TestAppContext) {
        let (mut cx, _) = open_probe(cx, vec!["Missing.pdf", "Keep.pdf"], false);
        let row0 = point(px(50.), px(15.));
        cx.simulate_mouse_move(row0, None, Default::default());
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        cx.simulate_click(row0, Default::default());
        cx.executor().advance_clock(TOOLTIP_DELAY);
        cx.run_until_parked();
        assert_eq!(
            tooltip_quads_painted(&mut cx),
            0,
            "a click that removes the hovered row must cancel its pending tooltip"
        );
    }

    #[gpui::test]
    fn visible_tooltip_hides_immediately_when_dismissed(cx: &mut TestAppContext) {
        let (mut cx, _) = open_probe(cx, vec!["Doc.pdf"], true);
        let row0 = point(px(50.), px(15.));
        cx.simulate_mouse_move(row0, None, Default::default());
        cx.executor()
            .advance_clock(TOOLTIP_DELAY + Duration::from_millis(50));
        cx.run_until_parked();
        assert!(
            tooltip_quads_painted(&mut cx) > 0,
            "hovered row should show its tooltip"
        );

        cx.update(|window, cx| WindowOverlays::dismiss_tooltips(window, cx));
        assert_eq!(
            tooltip_quads_painted(&mut cx),
            0,
            "an already-visible tooltip must hide immediately on dismiss"
        );
        cx.update(|window, cx| WindowOverlays::arm_tooltips(window, cx));
    }

    #[gpui::test]
    fn click_cancels_pending_tooltip_and_rehover_rearms_it(cx: &mut TestAppContext) {
        let (mut cx, _) = open_probe(cx, vec!["Doc.pdf"], true);
        let row0 = point(px(50.), px(15.));
        cx.simulate_mouse_move(row0, None, Default::default());
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        // Press without removing the element (middle click doesn't trigger on_click).
        cx.simulate_mouse_down(row0, MouseButton::Middle, Default::default());
        cx.simulate_mouse_up(row0, MouseButton::Middle, Default::default());
        cx.executor().advance_clock(TOOLTIP_DELAY);
        cx.run_until_parked();
        assert_eq!(
            tooltip_quads_painted(&mut cx),
            0,
            "pressing an element must cancel a pending tooltip"
        );

        // Move off and back on: tooltip must show again.
        cx.simulate_mouse_move(point(px(50.), px(200.)), None, Default::default());
        draw(&mut cx);
        cx.simulate_mouse_move(row0, None, Default::default());
        cx.executor()
            .advance_clock(TOOLTIP_DELAY + Duration::from_millis(50));
        cx.run_until_parked();
        assert!(
            tooltip_quads_painted(&mut cx) > 0,
            "leaving and re-entering should re-arm the tooltip"
        );
    }

    #[gpui::test]
    fn tooltip_dismiss_and_open_menu_state_are_isolated_per_app(
        first: &mut TestAppContext,
        second: &mut TestAppContext,
    ) {
        let (mut first, _) = open_probe(first, vec!["One.pdf"], true);
        let (mut second, _) = open_probe(second, vec!["Two.pdf"], true);
        first.update(|window, cx| {
            WindowOverlays::dismiss_tooltips(window, cx);
            assert!(WindowOverlays::tooltips_dismissed(window, cx));
        });
        second.update(|window, cx| {
            assert!(
                !WindowOverlays::tooltips_dismissed(window, cx),
                "dismissing tooltips in one window must not hide tooltips in another"
            );
        });
    }

    #[gpui::test]
    fn offscreen_mouse_move_on_window_occlusion_clears_hover_and_cancels_tooltip(
        cx: &mut TestAppContext,
    ) {
        // Mirrors the sequence `dispatch_clear_hover` in `gpui_platform_macos`
        // emits when another app covers the window (for example, Finder after
        // clicking Reveal in Folder): an offscreen MouseMove followed by
        // MouseExited must cancel pending tooltips, hide visible tooltips, and
        // still allow hovering again once the pointer returns inside.
        let (mut cx, _) = open_probe(cx, vec!["Covered.pdf"], true);
        let row0 = point(px(50.), px(15.));
        let offscreen = point(px(-1.), px(-1.));

        // 1. Pending tooltip before delay elapses.
        cx.simulate_mouse_move(row0, None, Default::default());
        cx.executor().advance_clock(Duration::from_millis(150));
        cx.run_until_parked();
        cx.simulate_mouse_move(offscreen, None, Default::default());
        draw(&mut cx);
        cx.executor().advance_clock(TOOLTIP_DELAY);
        cx.run_until_parked();
        assert_eq!(
            tooltip_quads_painted(&mut cx),
            0,
            "pending tooltip must not open after pointer leaves via offscreen clear"
        );

        // 2. Returning inside the window re-enables the tooltip; moving offscreen hides it again.
        cx.simulate_mouse_move(row0, None, Default::default());
        cx.executor()
            .advance_clock(TOOLTIP_DELAY + Duration::from_millis(50));
        cx.run_until_parked();
        assert!(
            tooltip_quads_painted(&mut cx) > 0,
            "returning pointer into window must show tooltip again"
        );
        cx.simulate_mouse_move(offscreen, None, Default::default());
        assert_eq!(
            tooltip_quads_painted(&mut cx),
            0,
            "visible tooltip must hide immediately when window is occluded"
        );
    }
}
