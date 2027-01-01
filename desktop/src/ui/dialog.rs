//! Stable's `AppModal`: a themed scrim, a floating surface with a header
//! (display-serif title, muted description, close button), a scrolling body
//! and a footer of primary, secondary and destructive buttons.
//!
//! Feature code keeps its dialog state and renders `ui::Dialog` from it each
//! frame. The dialog holds the keyboard while it is open: its surface tracks
//! the caller's focus handle, so focus cannot leave it. With `keyboard` on,
//! Escape dismisses, Enter presses the selected button (else the primary one),
//! and Tab, Shift+Tab, Left and Right move the selection among the buttons.
//! A caller that already routes these keys turns `keyboard` off and passes
//! its own `selected`. A caller that turns `keyboard` off without `selected`
//! leaves Tab and Enter/Space to GPUI's own focus on the close and footer
//! buttons.

use super::{
    Button, ButtonLook, Heading as _, Press, state::focus_ring, tokens, tooltip::TooltipExt as _,
};
use crate::shell::theme::{KeyboardControl as _, Theme};
use crate::ui::ControlStates as _;
use evb_ui::Look;
use gpui::{
    AnyElement, App, AvailableSpace, Bounds, BoxShadow, ClickEvent, ElementId, Entity, FocusHandle,
    Global, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Pixels,
    RenderOnce, Role, ScrollHandle, SharedString, Size, StatefulInteractiveElement, Styled, Window,
    WindowId, deferred, div, point, prelude::FluentBuilder, px, rgba, size, svg,
};
use gpui_component::InteractiveElementExt as _;
use std::{
    cell::Cell,
    collections::HashMap,
    rc::{Rc, Weak},
};

/// Deferred paint priority for window modal dialogs: above normal chrome, the
/// sidebar (including narrow overlay sidebars), and split panes, and below
/// floating menus, selects, popovers (100), toasts (200), and the update seal.
pub const MODAL_PRIORITY: usize = 80;

type ModalSlot = Rc<Cell<Option<Bounds<Pixels>>>>;

#[derive(Default)]
struct ModalHosts(HashMap<WindowId, Weak<Cell<Option<Bounds<Pixels>>>>>);

impl Global for ModalHosts {}

/// Marks `element` as the window area that modal dialogs cover and center in
/// (below the toolbar and above the status bar, spanning the sidebar, every
/// split half, and the assistant panel). The slot lives with the window and
/// vanishes automatically when the window closes.
pub fn modal_host(element: gpui::Div, window: &mut Window, cx: &mut App) -> gpui::Div {
    let slot = window.use_keyed_state("ui-modal-host", cx, |_, _| {
        Rc::new(Cell::new(None::<Bounds<Pixels>>))
    });
    let cell = slot.read(cx).clone();
    let id = window.window_handle().window_id();
    let hosts = &mut cx.default_global::<ModalHosts>().0;
    hosts.retain(|_, weak| weak.strong_count() > 0);
    hosts.insert(id, Rc::downgrade(&cell));
    element.relative().child(
        gpui::canvas(move |bounds, _, _| cell.set(Some(bounds)), |_, _, _, _| ())
            .absolute()
            .inset_0(),
    )
}

fn window_modal_area(window: &Window, cx: &App) -> Option<ModalSlot> {
    let id = window.window_handle().window_id();
    cx.try_global::<ModalHosts>()?
        .0
        .get(&id)
        .and_then(Weak::upgrade)
}

type Handler = Rc<dyn Fn(&mut Window, &mut App)>;
type SelectHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;
type BoundsHandler = Rc<dyn Fn(Bounds<Pixels>, &mut App)>;

/// One footer button: what it does and where it stands. [`Button`] draws it.
pub struct DialogButton {
    label: SharedString,
    icon: Option<&'static str>,
    look: ButtonLook,
    leading: bool,
    stops: bool,
    press: Press,
}

impl DialogButton {
    pub fn new(
        look: ButtonLook,
        label: impl Into<SharedString>,
        on_press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::with(look, label, Press::task(true, on_press))
    }

    /// A button that may be grey now: Enter and the selection keys pass it over then.
    pub fn with(look: ButtonLook, label: impl Into<SharedString>, press: Press) -> Self {
        Self {
            label: label.into(),
            icon: None,
            look,
            leading: false,
            stops: false,
            press,
        }
    }

    pub fn primary(
        label: impl Into<SharedString>,
        on_press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::new(ButtonLook::Primary, label, on_press)
    }

    pub fn secondary(
        label: impl Into<SharedString>,
        on_press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::new(ButtonLook::Outline, label, on_press)
    }

    pub fn ghost(
        label: impl Into<SharedString>,
        on_press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::new(ButtonLook::Quiet, label, on_press)
    }

    /// Leading Phosphor icon. The label remains the button's accessible name.
    pub fn icon(mut self, icon: impl Into<Option<&'static str>>) -> Self {
        self.icon = icon.into();
        self
    }

    pub fn danger(
        label: impl Into<SharedString>,
        on_press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::new(ButtonLook::Danger, label, on_press)
    }

    /// The button stops a running task: see [`super::stop_place`].
    pub fn stops(mut self) -> Self {
        self.stops = true;
        self
    }

    /// Place this button on the leading edge of the footer while keeping it in
    /// the dialog's button focus and selection order.
    pub fn leading(mut self) -> Self {
        self.leading = true;
        self
    }
}

/// A modal dialog over its view. Render it as the last child of the view it
/// covers (its scrim fills that view).
#[derive(IntoElement)]
pub struct Dialog {
    focus: FocusHandle,
    title: SharedString,
    description: Option<SharedString>,
    body_description: bool,
    accessible_description: Option<SharedString>,
    body: Vec<AnyElement>,
    footer_leading: Option<AnyElement>,
    buttons: Vec<DialogButton>,
    selected: Option<usize>,
    selected_managed: bool,
    keyboard: bool,
    panel_layout: bool,
    header_border: bool,
    scrollbar_gutter: bool,
    body_vertical_padding: Option<(f32, f32)>,
    description_size: Option<f32>,
    close_ring: bool,
    width: f32,
    fullscreen: bool,
    flush_body: bool,
    body_scroll: Option<ScrollHandle>,
    close_label: Option<SharedString>,
    on_back: Option<Handler>,
    on_dismiss: Option<Handler>,
    on_select: Option<SelectHandler>,
    on_bounds: Option<BoundsHandler>,
}

impl Dialog {
    /// `focus` is the dialog's own handle: the surface tracks it, so the
    /// keyboard stays in the dialog. `title` is also its accessible name.
    pub fn new(focus: &FocusHandle, title: impl Into<SharedString>) -> Self {
        Self {
            focus: focus.clone(),
            title: title.into(),
            description: None,
            body_description: false,
            accessible_description: None,
            body: Vec::new(),
            footer_leading: None,
            buttons: Vec::new(),
            selected: None,
            selected_managed: false,
            keyboard: true,
            panel_layout: false,
            header_border: true,
            scrollbar_gutter: true,
            body_vertical_padding: None,
            description_size: None,
            close_ring: true,
            width: tokens::MODAL_MAX_WIDTH,
            fullscreen: false,
            flush_body: false,
            body_scroll: None,
            close_label: None,
            on_back: None,
            on_dismiss: None,
            on_select: None,
            on_bounds: None,
        }
    }

    /// Describe custom body content without repeating it visually.
    pub fn accessible_description(mut self, text: impl Into<SharedString>) -> Self {
        self.accessible_description = Some(text.into());
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn body_description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self.body_description = true;
        self
    }

    pub fn button(mut self, button: DialogButton) -> Self {
        self.buttons.push(button);
        self
    }

    /// The selected button, drawn with the focus ring; Enter presses it.
    pub fn selected(mut self, selected: Option<usize>) -> Self {
        self.selected = selected;
        self.selected_managed = true;
        self
    }

    /// Whether the dialog handles Escape, Enter and the selection keys itself (default on).
    pub fn keyboard(mut self, keyboard: bool) -> Self {
        self.keyboard = keyboard;
        self
    }

    /// Keep the tighter spacing and caller-owned focus cues of non-AppModal panels.
    #[cfg(test)]
    pub fn panel_layout(mut self) -> Self {
        self.panel_layout = true;
        self.close_ring = false;
        self
    }

    /// Show or hide the hairline border below the header (default on).
    pub fn header_border(mut self, show: bool) -> Self {
        self.header_border = show;
        self
    }

    /// Reserve a balanced scrollbar gutter on the dialog's inline edges (default on).
    /// Set to `false` for dialogs matching Stable's `scrollbar-gutter: auto` (`OcrPopup.vue`).
    pub fn scrollbar_gutter(mut self, show: bool) -> Self {
        self.scrollbar_gutter = show;
        self
    }

    /// Override the body's top and bottom padding before UI scale (e.g. `(0.0, SPACE_3XL)`
    /// for dialogs whose first child draws its own top hairline).
    pub fn body_vertical_padding(mut self, top: f32, bottom: f32) -> Self {
        self.body_vertical_padding = Some((top, bottom));
        self
    }

    /// Override the header description font size before UI scale (default `FONT_SIZE_SM`).
    pub fn description_size(mut self, size: f32) -> Self {
        self.description_size = Some(size);
        self
    }

    /// Fill the covered view edge-to-edge, as Stable's modals do in its compact shell.
    pub fn fullscreen(mut self, fullscreen: bool) -> Self {
        self.fullscreen = fullscreen;
        self
    }

    /// Optional status or accessory element placed on the leading edge of the footer.
    pub fn footer_leading(mut self, element: impl IntoElement) -> Self {
        self.footer_leading = Some(element.into_any_element());
        self
    }

    /// Suppress the initial close outline when a body control has its own focus cue.
    pub fn close_ring(mut self, show: bool) -> Self {
        self.close_ring = show;
        self
    }

    /// The surface's width before UI scale, at most the window's.
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// Allow the caller to scroll the dialog body programmatically.
    pub fn body_scroll(mut self, scroll: &ScrollHandle) -> Self {
        self.body_scroll = Some(scroll.clone());
        self
    }

    /// The body runs edge to edge; its content owns its insets and its scrolling.
    pub fn flush_body(mut self) -> Self {
        self.flush_body = true;
        self
    }

    /// Turn the header button into Back while the scrim still dismisses the dialog.
    pub fn on_back(mut self, back: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_back = Some(Rc::new(back));
        self
    }

    /// Escape, the close button and a press on the scrim run `on_dismiss`. The
    /// close button shows only with a `close_label`, its accessible name.
    pub fn on_dismiss(
        mut self,
        close_label: impl Into<SharedString>,
        on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.close_label = Some(close_label.into());
        self.on_dismiss = Some(Rc::new(on_dismiss));
        self
    }

    /// The keys moved the selection to a button.
    pub fn on_select(mut self, on_select: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(on_select));
        self
    }

    /// The surface's bounds once laid out, for the diagnostic log.
    pub fn on_bounds(mut self, on_bounds: impl Fn(Bounds<Pixels>, &mut App) + 'static) -> Self {
        self.on_bounds = Some(Rc::new(on_bounds));
        self
    }
}

impl ParentElement for Dialog {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.body.extend(elements);
    }
}

/// The Enter target: the selected button, else the first primary one.
fn default_button(buttons: &[DialogButton], selected: Option<usize>) -> Option<usize> {
    selected
        .filter(|index| {
            buttons
                .get(*index)
                .is_some_and(|button| !button.press.refused())
        })
        .or_else(|| {
            buttons
                .iter()
                .position(|button| button.look == ButtonLook::Primary && !button.press.refused())
        })
}

/// The button the selection keys move to from `selected`.
fn step(buttons: &[DialogButton], selected: Option<usize>, back: bool) -> Option<usize> {
    let enabled: Vec<usize> = (0..buttons.len())
        .filter(|i| !buttons[*i].press.refused())
        .collect();
    if enabled.is_empty() {
        return None;
    }
    let at = selected.and_then(|s| enabled.iter().position(|i| *i == s));
    let next = match (at, back) {
        (None, false) => 0,
        (None, true) => enabled.len() - 1,
        (Some(at), false) => (at + 1) % enabled.len(),
        (Some(at), true) => (at + enabled.len() - 1) % enabled.len(),
    };
    Some(enabled[next])
}

fn shadows(list: &[tokens::Shadow]) -> Vec<BoxShadow> {
    list.iter()
        .map(|shadow| BoxShadow {
            color: rgba(shadow.color).into(),
            offset: point(px(shadow.x), px(shadow.y)),
            blur_radius: px(shadow.blur),
            spread_radius: px(shadow.spread),
            inset: false,
        })
        .collect()
}

/// Below this height a fixed header and footer would leave the body no room.
const WHOLE_SCROLL_HEIGHT: f32 = 360.;

/// The place of the footer in the scroll handle of a short dialog that has a body.
pub const FOOTER: usize = 2;

/// The one part of a dialog that scrolls: its body, or everything in a short window.
fn scrolling_section(
    section: gpui::Div,
    id: &'static str,
    scroll: Option<ScrollHandle>,
) -> AnyElement {
    let section = section.id(id).flex_1().min_h_0().lock_scroll_axis();
    match scroll {
        Some(handle) => super::scroll_area(section, &handle).into_any_element(),
        None => super::scroll_y(section).into_any_element(),
    }
}

#[derive(Clone, Copy)]
struct Placement {
    host: gpui::Size<Pixels>,
    scale: f32,
    top: Pixels,
    height: Pixels,
}

impl RenderOnce for Dialog {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // Keep the last presented top for this opening only. Measure and place
        // before hit testing, including when the host is just one split pane.
        let placement =
            window.use_keyed_state((ElementId::from(&self.focus), "dialog-top"), cx, |_, _| {
                Cell::new(None::<Placement>)
            });
        if let Some(host_area) = window_modal_area(window, cx) {
            let fullscreen = self.fullscreen;
            return deferred(
                gpui::canvas(
                    move |fallback, window, cx| {
                        let bounds = if fullscreen {
                            super::content_bounds(window)
                        } else {
                            host_area.get().unwrap_or(fallback)
                        };
                        let mut layer = self.into_layer(Some(bounds.size), placement, window, cx);
                        layer.prepaint_as_root(
                            bounds.origin,
                            size(
                                AvailableSpace::Definite(bounds.size.width),
                                AvailableSpace::Definite(bounds.size.height),
                            ),
                            window,
                            cx,
                        );
                        layer
                    },
                    |_, mut layer, window, cx| layer.paint(window, cx),
                )
                .absolute()
                .inset_0(),
            )
            .with_priority(MODAL_PRIORITY)
            .into_any_element();
        }
        self.into_layer(None, placement, window, cx)
    }
}

impl Dialog {
    fn into_layer(
        self,
        fixed: Option<Size<Pixels>>,
        placement: Entity<Cell<Option<Placement>>>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let focus = self.focus.clone();
        let dismiss = self.on_dismiss.clone();
        let on_bounds = self.on_bounds.clone();
        let look = Look::of(cx);
        let scale = look.scale(window);
        let scrim = look.theme().scrim;
        let backdrop = match fixed {
            Some(size) => div().w(size.width).h(size.height),
            None => div().absolute().inset_0(),
        };
        let layer = backdrop
            .debug_selector(|| "dialog-backdrop".into())
            .overflow_hidden()
            .occlude()
            .bg(scrim)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.prevent_default();
                if let Some(dismiss) = &dismiss {
                    dismiss(window, cx);
                }
            })
            .child(
                gpui::canvas(
                    move |host, window, cx| {
                        let mut area = host;
                        if !self.fullscreen {
                            let margin = px(tokens::SPACE_9XL).min(host.size.height / 2.);
                            area.origin.y += margin;
                            area.size.height -= margin * 2.;
                        }
                        let previous = placement
                            .read(cx)
                            .get()
                            .filter(|p| p.host == host.size && p.scale == scale);
                        // A confirmation can lose a line of live progress between
                        // mouse-down and mouse-up. Keep the space under its text
                        // so the pressed button stays at the same position.
                        let reserved = previous.map_or(px(0.), |p| p.height);
                        let mut surface =
                            self.surface(host.size, area.size.height, reserved, window, cx);
                        let measured = surface.layout_as_root(
                            size(area.size.width.into(), AvailableSpace::MaxContent),
                            window,
                            cx,
                        );
                        let mut bounds = Bounds::centered_at(area.center(), measured);
                        if let Some(previous) = previous {
                            bounds.origin.y = (host.top() + previous.top)
                                .min(area.bottom() - measured.height)
                                .max(area.top());
                        }
                        placement.read(cx).set(Some(Placement {
                            host: host.size,
                            scale,
                            top: bounds.top() - host.top(),
                            height: measured.height,
                        }));
                        surface.prepaint_at(bounds.origin, window, cx);
                        if let Some(report) = on_bounds {
                            report(bounds, cx);
                        }
                        surface
                    },
                    |_, mut surface, window, cx| surface.paint(window, cx),
                )
                .size_full(),
            );
        super::motion::overlay_in(layer, &focus).into_any_element()
    }
    fn surface(
        self,
        viewport: gpui::Size<Pixels>,
        height: Pixels,
        reserved: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let look = Look::of(cx);
        let (dark, scale) = (look.dark, look.scale(window));
        let theme = Theme::new(dark);
        let palette = crate::ui::contrast::palette(dark);

        let gutter = tokens::OVERLAY_VIEWPORT_GUTTER;
        let width = (self.width * scale)
            .min(f32::from(viewport.width) - gutter)
            .max(0.);
        let pad = |s: f32| px(s * scale);
        // AppModal.vue reserves a balanced scrollbar gutter on all three sections.
        let wide = viewport.width >= px(40. * tokens::FONT_SIZE_BASE);
        let whole_scroll = !self.fullscreen
            && !self.flush_body
            && viewport.height < px(WHOLE_SCROLL_HEIGHT * scale);
        let short = !self.panel_layout && viewport.height <= px(320.);
        let padding = if wide {
            tokens::SPACE_16XL
        } else {
            tokens::SPACE_12XL
        };
        let inline = if self.panel_layout {
            tokens::SPACE_16XL
        } else if !self.scrollbar_gutter {
            padding
        } else {
            padding + tokens::SCROLLBAR_SIZE
        };
        let chrome = if short {
            tokens::SPACE_3XL
        } else {
            tokens::SPACE_12XL
        };
        let body_padding = if self.panel_layout || short {
            chrome
        } else {
            padding
        };
        let (body_top, body_bottom) = self
            .body_vertical_padding
            .unwrap_or((body_padding, body_padding));
        let description_size = self.description_size.unwrap_or(tokens::FONT_SIZE_SM);
        let buttons = Rc::new(self.buttons);
        let selected = self.selected;
        let native_focus = !self.keyboard && !self.selected_managed;

        let compact_header = self.fullscreen && self.flush_body;
        let mut header = div()
            .debug_selector(|| "dialog-header".into())
            .flex()
            .flex_none()
            .items_start()
            .gap(pad(tokens::SPACE_LG))
            .min_h(pad(tokens::OVERLAY_HEADER_HEIGHT))
            .px(pad(inline))
            .py(pad(chrome))
            .when(self.header_border, |s| {
                s.border_b_1().border_color(theme.border)
            })
            .when(compact_header, |header| {
                header
                    .flex_row_reverse()
                    .items_center()
                    .min_h(pad(tokens::COMPACT_TOPBAR_HEIGHT))
                    .py_0()
                    .px(pad(tokens::COMPACT_PAGE_INSET + tokens::SPACE_XS))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(pad(tokens::SPACE_SM))
                    .child(
                        div()
                            .id("dialog-title")
                            .heading(2)
                            .aria_label(self.title.clone())
                            .font_family(look.display)
                            .text_size(pad(if compact_header {
                                tokens::COMPACT_TITLE_SIZE
                            } else {
                                tokens::TEXT_SIZE_DISPLAY
                            }))
                            .line_height(gpui::relative(tokens::LINE_HEIGHT_SNUG))
                            .text_color(theme.strong)
                            .whitespace_normal()
                            .child(self.title.clone()),
                    )
                    .when_some(
                        self.description.clone().filter(|_| !self.body_description),
                        |column, description| {
                            column.child(
                                div()
                                    .id("dialog-description")
                                    .role(Role::Label)
                                    .aria_label(description.clone())
                                    .aria_value(description.clone())
                                    .text_size(pad(description_size))
                                    .text_color(theme.muted)
                                    .whitespace_normal()
                                    .child(description),
                            )
                        },
                    ),
            );
        if let (Some(label), Some(dismiss)) = (self.close_label.clone(), self.on_dismiss.clone()) {
            let close_active = !native_focus
                && self.close_ring
                && selected.is_none()
                && self.focus.is_focused(window);
            let ring = close_active && window.last_input_was_keyboard();
            let back = self.on_back.is_some();
            let icon = if back { "ph:arrow-left" } else { "ph:x" };
            let close = self.on_back.unwrap_or(dismiss);
            header = header.child(
                div()
                    .id("dialog-close")
                    .debug_selector(|| "dialog-close".into())
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .when(close_active, |button| button.aria_active_descendant())
                    .app_tooltip(label, "")
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(pad(if compact_header {
                        tokens::COMPACT_TOUCH_TARGET
                    } else if self.panel_layout {
                        tokens::SPACE_17XL
                    } else {
                        tokens::CONTROL_HEIGHT_SM
                    }))
                    .rounded(pad(tokens::CONTROL_RADIUS))
                    .when(ring, |button| button.shadow(focus_ring(theme, scale, None)))
                    .when(native_focus, |button| {
                        button.keyboard_control(theme).keeps_press_keys()
                    })
                    .when(back, crate::ui::navigation_cursor)
                    .control_states(theme.raised, false)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(move |_: &ClickEvent, window, cx| close(window, cx))
                    .child(
                        svg()
                            .path(icon)
                            .size(pad(if self.panel_layout {
                                tokens::CONTROL_ICON_SM
                            } else {
                                tokens::CONTROL_ICON_MD
                            }))
                            .text_color(theme.text),
                    ),
            );
        }

        let has_body = self.body_description || !self.body.is_empty();
        let body = div()
            .debug_selector(|| "dialog-body".into())
            .flex()
            .flex_col()
            .gap(pad(tokens::SPACE_3XL))
            .px(pad(inline))
            .pt(pad(body_top))
            .pb(pad(body_bottom))
            .text_size(pad(tokens::FONT_SIZE_SM))
            .when(self.flush_body, |body| body.p_0().gap_0())
            .when_some(
                self.description.clone().filter(|_| self.body_description),
                |body, description| {
                    body.child(
                        div()
                            .id("dialog-description")
                            .role(Role::Label)
                            .aria_label(description.clone())
                            .aria_value(description.clone())
                            .line_height(gpui::relative(tokens::LINE_HEIGHT_SM))
                            .text_color(theme.muted)
                            .whitespace_normal()
                            .child(description),
                    )
                },
            )
            .children(self.body);
        let mut body_scroll = self.body_scroll;
        // The keys can select a button that is below the fold of a short window.
        let show_buttons = whole_scroll.then(|| {
            let scroll = body_scroll.get_or_insert_with(|| {
                window
                    .use_keyed_state("dialog-scroll", cx, |_, _| ScrollHandle::new())
                    .read(cx)
                    .clone()
            });
            (scroll.clone(), 1 + usize::from(has_body))
        });
        let body = if self.flush_body {
            body.flex_1().min_h_0().into_any_element()
        } else if whole_scroll {
            body.flex_none().into_any_element()
        } else {
            scrolling_section(body, "dialog-body", body_scroll.take())
        };

        let has_leading =
            self.footer_leading.is_some() || buttons.iter().any(|button| button.leading);
        let render_button = |(index, button): (usize, &DialogButton)| {
            let id = ("dialog-button", index);
            Button::new(button.look, id, button.label.clone(), theme, scale)
                .icon(button.icon)
                .stops(button.stops)
                .when(!native_focus, |el| el.hosted(Some(index) == selected))
                .press(button.press.clone())
        };
        let footer = (!buttons.is_empty() || self.footer_leading.is_some()).then(|| {
            let mut row = div()
                .relative()
                .child(super::toast::button_row())
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap(pad(tokens::SPACE_3XL))
                .px(pad(inline))
                .py(pad(chrome))
                .border_t_1()
                .border_color(theme.border);
            if has_leading {
                let leading_buttons: Vec<_> = buttons
                    .iter()
                    .enumerate()
                    .filter(|(_, button)| button.leading)
                    .map(render_button)
                    .collect();
                let trailing_buttons: Vec<_> = buttons
                    .iter()
                    .enumerate()
                    .filter(|(_, button)| !button.leading)
                    .map(render_button)
                    .collect();
                row = row.justify_between().child(
                    div()
                        .debug_selector(|| "dialog-footer-leading".into())
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(pad(tokens::SPACE_3XL))
                        .min_w_0()
                        .children(self.footer_leading)
                        .children(leading_buttons),
                );
                if !trailing_buttons.is_empty() {
                    row = row.child(
                        div()
                            .debug_selector(|| "dialog-footer-trailing".into())
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_end()
                            .gap(pad(tokens::SPACE_3XL))
                            .ml_auto()
                            .children(trailing_buttons),
                    );
                }
            } else {
                row = row
                    .justify_end()
                    .children(buttons.iter().enumerate().map(render_button));
            }
            row
        });

        let mut surface = div()
            .id(ElementId::from(SharedString::from("reader-dialog")))
            .debug_selector(|| "dialog-surface".into())
            .track_focus(&self.focus)
            .role(Role::Dialog)
            .aria_label(self.title.clone())
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .when_some(
                self.accessible_description.or(self.description),
                |s, description| s.aria_description(description),
            )
            .flex()
            .flex_col()
            .overflow_hidden()
            .w(px(width))
            .max_w_full()
            .max_h(height)
            .when(self.body_description, |surface| surface.min_h(reserved))
            .rounded(pad(tokens::RADIUS_3XL))
            .bg(theme.overlay)
            .text_color(theme.text)
            .border_1()
            .border_color(theme.border)
            .shadow(shadows(palette.shadow_lg))
            .when(self.fullscreen, |surface| {
                surface.w_full().h(height).rounded_none().border_0()
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .map(|surface| {
                let sections = std::iter::once(header.into_any_element())
                    .chain(has_body.then_some(body))
                    .chain(footer.map(IntoElement::into_any_element));
                if whole_scroll {
                    let content = div().flex().flex_col().children(sections);
                    surface.child(scrolling_section(content, "dialog-content", body_scroll))
                } else {
                    surface.children(sections)
                }
            });
        if self.keyboard {
            let buttons = buttons.clone();
            let dismiss = self.on_dismiss.clone();
            let select = self.on_select.clone();
            surface = surface.on_key_down(move |event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                let m = event.keystroke.modifiers;
                if m.control || m.platform || m.alt || event.is_held {
                    return;
                }
                match key {
                    "escape" => {
                        if let Some(dismiss) = &dismiss {
                            dismiss(window, cx);
                        }
                    }
                    "enter" => {
                        if let Some(button) = default_button(&buttons, selected) {
                            buttons[button].press.go(&ClickEvent::default(), window, cx);
                        }
                    }
                    "tab" | "left" | "right" => {
                        let back = key == "left" || (key == "tab" && m.shift);
                        if let (Some(next), Some(select)) =
                            (step(&buttons, selected, back), &select)
                        {
                            if let Some((scroll, footer)) = &show_buttons {
                                scroll.scroll_to_item(*footer);
                            }
                            select(next, window, cx);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            });
        }
        surface.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::settings::Settings;
    use gpui::{Context, Entity, Focusable as _, Render, TestAppContext, VisualTestContext};
    use std::cell::RefCell;

    struct Host {
        focus: FocusHandle,
        selected: Option<usize>,
        extra: f32,
        confirmation: Option<&'static str>,
        panel: bool,
        header_border: bool,
        leading_slot: bool,
        leading_button: bool,
        seen: Rc<RefCell<Vec<String>>>,
    }

    impl gpui::Focusable for Host {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus.clone()
        }
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let seen = self.seen.clone();
            let log = move |what: &'static str| {
                let seen = seen.clone();
                move |_: &mut Window, _: &mut App| seen.borrow_mut().push(what.into())
            };
            let host = cx.entity();
            let first = if self.leading_button {
                DialogButton::secondary("Remove", log("remove")).leading()
            } else {
                DialogButton::ghost("Cancel", log("cancel"))
            };
            let mut dialog = Dialog::new(&self.focus, "Close window with unsaved changes?")
                .when(self.panel, Dialog::panel_layout)
                .header_border(self.header_border)
                .description("There are unsaved changes.")
                .child(div().debug_selector(|| "content".into()).child("Changes"))
                .selected(self.selected)
                .on_dismiss("Close", log("dismiss"))
                .on_select(move |index, _, cx| {
                    host.update(cx, |host, cx| {
                        host.selected = Some(index);
                        cx.notify();
                    })
                })
                .button(first)
                .button(DialogButton::with(
                    ButtonLook::Danger,
                    "Discard",
                    Press::Refused(None),
                ))
                .button(DialogButton::primary("Save", log("save")).icon("ph:floppy-disk"));
            if let Some(message) = self.confirmation {
                dialog = dialog.body_description(message);
            }
            if self.extra > 0. {
                dialog = dialog.child(div().flex_none().h(px(self.extra)));
            }
            if self.leading_slot {
                dialog = dialog.footer_leading(
                    div()
                        .debug_selector(|| "leading-status".into())
                        .child("1 pack to download"),
                );
            }
            div().size_full().relative().child(dialog)
        }
    }

    fn setup(cx: &mut TestAppContext) -> (Entity<Host>, &mut VisualTestContext) {
        cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            crate::ui::install(cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            focus: cx.focus_handle(),
            selected: None,
            extra: 0.,
            confirmation: None,
            panel: false,
            header_border: true,
            leading_slot: false,
            leading_button: false,
            seen: Rc::default(),
        });
        cx.update(|window, cx| {
            let focus = host.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        });
        (host, cx)
    }

    fn press(cx: &mut VisualTestContext, keys: &str) {
        for key in keys.split(' ') {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.simulate_keystrokes(key);
        }
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_confirmation_keeps_the_pressed_button_when_progress_disappears(cx: &mut TestAppContext) {
        let (host, cx) = setup(cx);
        let draw = |message, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                host.update(cx, |host, cx| {
                    host.confirmation = Some(message);
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
            cx.debug_bounds("dialog-button-2").unwrap()
        };
        let button = draw("Stop recognition?\n120 of 500 pages", cx);
        cx.simulate_mouse_down(button.center(), MouseButton::Left, gpui::Modifiers::none());
        let after = draw("Stop recognition?", cx);
        cx.simulate_mouse_up(button.center(), MouseButton::Left, gpui::Modifiers::none());
        assert_eq!(*cx.read(|cx| host.read(cx).seen.clone()).borrow(), ["save"]);
        assert_eq!(button, after);
    }

    #[gpui::test]
    fn dialog_stays_put_until_growth_reaches_the_bottom(cx: &mut TestAppContext) {
        let (host, cx) = setup(cx);
        cx.simulate_resize(gpui::size(px(1000.), px(900.)));
        let draw = |extra, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                host.update(cx, |host, cx| {
                    host.extra = extra;
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
            cx.debug_bounds("dialog-surface").unwrap()
        };
        let first = draw(0., cx);
        let taller = draw(80., cx);
        assert!(taller.bottom() > first.bottom());
        assert_eq!(taller.top(), first.top());
        let full = draw(1000., cx);
        assert!(full.top() < first.top());
        assert_eq!(full.bottom(), px(900. - tokens::SPACE_9XL));
        assert_eq!(draw(0., cx).top(), full.top());
        cx.simulate_resize(gpui::size(px(1000.), px(800.)));
        assert_eq!(draw(0., cx).center().y, px(400.));
    }

    /// UIA offers Invoke only to a button without a selected state, so the
    /// keyboard ring must reach assistive technology as focus.
    #[gpui::test]
    fn footer_buttons_stay_invocable_and_the_ring_reports_focus(cx: &mut TestAppContext) {
        let (host, cx) = setup(cx);
        cx.simulate_accessibility_activation();
        host.update(cx, |host, cx| {
            host.selected = Some(2);
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
            let button = |name: &str| {
                tree["nodes"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .find(|(_, node)| {
                        node["aria"]["role"] == "Button" && node["aria"]["label"] == name
                    })
                    .unwrap_or_else(|| panic!("no {name} button in {tree}"))
            };
            for name in ["Cancel", "Discard", "Save"] {
                let (_, node) = button(name);
                assert!(node["aria"].get("selected").is_none(), "{name}: {node}");
            }
            let (save, node) = button("Save");
            let actions = node["aria"]["on_action"].as_array().unwrap();
            assert!(actions.contains(&"Click".into()), "{node}");
            assert_eq!(tree["active_descendant_focus"], save.as_str());
        });
    }

    #[gpui::test]
    fn the_dialog_its_title_and_its_description_are_readable(cx: &mut TestAppContext) {
        let (_, cx) = setup(cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let nodes = cx.update(|window, _| crate::ui::a11y_nodes(window));
        let title = "Close window with unsaved changes?";
        let text = "There are unsaved changes.";
        for (role, label) in [("Dialog", title), ("Heading", title), ("Label", text)] {
            assert!(
                nodes
                    .values()
                    .any(|node| { node["aria"]["role"] == role && node["aria"]["label"] == label }),
                "no {role} {label}: {nodes:#?}"
            );
        }
    }

    #[gpui::test]
    fn custom_panels_keep_their_original_padding_and_close_target(cx: &mut TestAppContext) {
        let (host, cx) = setup(cx);
        host.update(cx, |host, _| host.panel = true);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let close = cx.debug_bounds("dialog-close").unwrap();
        let body = cx.debug_bounds("dialog-body").unwrap();
        let content = cx.debug_bounds("content").unwrap();
        assert_eq!(close.size, gpui::size(px(28.), px(28.)));
        assert_eq!(content.origin - body.origin, point(px(24.), px(16.)));
        assert_eq!(content.right(), close.right());
    }

    #[gpui::test]
    fn app_modal_aligns_its_chrome_with_the_padded_body(cx: &mut TestAppContext) {
        let (host, cx) = setup(cx);
        cx.simulate_resize(gpui::size(px(1024.), px(684.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let close = cx.debug_bounds("dialog-close").unwrap();
        let body = cx.debug_bounds("dialog-body").unwrap();
        let content = cx.debug_bounds("content").unwrap();
        let save = cx.debug_bounds("dialog-button-2").unwrap();
        assert_eq!(close.size, gpui::size(px(32.), px(32.)));
        assert_eq!(content.top() - body.top(), px(24.));
        assert_eq!(
            content.left() - body.left(),
            px(24. + tokens::SCROLLBAR_SIZE)
        );
        assert_eq!(content.right(), close.right());
        assert_eq!(content.right(), save.right());
        cx.simulate_click(close.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            *cx.read(|cx| host.read(cx).seen.clone()).borrow(),
            ["dismiss"]
        );
    }

    /// Enter presses the primary button until the keys select another; the
    /// selection skips a disabled button and wraps; Escape dismisses.
    #[gpui::test]
    fn the_keyboard_stays_in_the_dialog_and_reaches_every_button(cx: &mut TestAppContext) {
        let (host, cx) = setup(cx);
        let seen = cx.read(|cx| host.read(cx).seen.clone());
        press(cx, "enter");
        assert_eq!(*seen.borrow(), ["save"]);
        press(cx, "tab");
        assert_eq!(cx.read(|cx| host.read(cx).selected), Some(0));
        press(cx, "tab");
        assert_eq!(
            cx.read(|cx| host.read(cx).selected),
            Some(2),
            "Discard is disabled"
        );
        press(cx, "tab");
        assert_eq!(
            cx.read(|cx| host.read(cx).selected),
            Some(0),
            "the selection wraps"
        );
        press(cx, "shift-tab enter");
        assert_eq!(*seen.borrow(), ["save", "save"]);
        press(cx, "left enter escape");
        assert_eq!(*seen.borrow(), ["save", "save", "cancel", "dismiss"]);
        let focus = cx.read(|cx| host.read(cx).focus.clone());
        cx.update(|window, _| assert!(focus.is_focused(window), "focus never left the dialog"));
    }

    #[gpui::test]
    fn header_border_can_be_hidden_and_footer_leading_aligns_opposite_trailing_buttons(
        cx: &mut TestAppContext,
    ) {
        let (host, cx) = setup(cx);
        cx.simulate_resize(gpui::size(px(1024.), px(684.)));

        // Borderless header omits the bottom hairline on the header quad.
        host.update(cx, |host, cx| {
            host.header_border = false;
            host.leading_slot = true;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let header = cx.debug_bounds("dialog-header").unwrap();
        cx.update(|window, _| {
            let scale = window.scale_factor();
            let has_bottom_border = window.painted_quads().iter().any(|quad| {
                quad.bounds == header.scale(scale)
                    && quad.border_widths.bottom > gpui::ScaledPixels(0.)
            });
            assert!(
                !has_bottom_border,
                "borderless header should not paint bottom border"
            );
        });
        let status = cx.debug_bounds("leading-status").unwrap();
        let save = cx.debug_bounds("dialog-button-2").unwrap();
        let content = cx.debug_bounds("content").unwrap();
        assert_eq!(status.left(), content.left());
        assert_eq!(save.right(), content.right());
        assert!(status.right() < save.left());

        // Leading button sits on the left and stays reachable by Tab and Enter.
        host.update(cx, |host, cx| {
            host.leading_slot = false;
            host.leading_button = true;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let remove = cx.debug_bounds("dialog-button-0").unwrap();
        let save = cx.debug_bounds("dialog-button-2").unwrap();
        assert_eq!(remove.left(), content.left());
        assert_eq!(save.right(), content.right());
        assert!(remove.right() < save.left());
        press(cx, "tab enter");
        let seen = cx.read(|cx| host.read(cx).seen.clone());
        assert_eq!(*seen.borrow(), ["remove"]);
    }

    /// A dialog mounted inside a pane below a tab bar (or in a 600px window or half-height
    /// split pane) must stay inside its container with visible top/bottom gutter, keep
    /// header and footer fixed inside bounds, scroll only the body with a visible scrollbar
    /// when overflowing, open at the top, and preserve natural height for short dialogs.
    #[gpui::test]
    fn dialog_fits_inset_container_short_window_and_split_pane_and_scrolls_body(
        cx: &mut TestAppContext,
    ) {
        // Judges the finished surface, not its fade.
        cx.update(|cx| cx.set_reduce_motion(true));
        struct InsetHost {
            focus: FocusHandle,
            body_height: f32,
            top_bar: f32,
            surface_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
        }
        impl Render for InsetHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let surface_bounds = self.surface_bounds.clone();
                let dialog = Dialog::new(&self.focus, "Convert DjVu to PDF")
                    .on_dismiss("Close", |_, _| {})
                    .on_bounds(move |bounds, _| {
                        *surface_bounds.borrow_mut() = Some(bounds);
                    })
                    .button(DialogButton::ghost("Cancel", |_, _| {}))
                    .button(DialogButton::primary("Convert", |_, _| {}))
                    .child(
                        div()
                            .debug_selector(|| "dialog-top-item".into())
                            .flex_none()
                            .h(px(32.))
                            .child("Top content"),
                    )
                    .when(self.body_height > 40., |d| {
                        d.child(
                            div()
                                .flex_none()
                                .h(px(self.body_height))
                                .child("Tall middle body"),
                        )
                    });
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().flex_none().h(px(self.top_bar)).child("Tab bar"))
                    .child(
                        div()
                            .debug_selector(|| "pane-container".into())
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(dialog),
                    )
            }
        }

        cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            crate::ui::install(cx);
        });
        let surface_bounds: Rc<RefCell<Option<Bounds<Pixels>>>> = Rc::default();
        let (host, cx) = cx.add_window_view(|_, cx| InsetHost {
            focus: cx.focus_handle(),
            body_height: 32.,
            top_bar: 40.,
            surface_bounds: surface_bounds.clone(),
        });

        // 1. Short dialog in a tall window keeps its natural height (does not stretch to full height).
        cx.simulate_resize(gpui::size(px(1200.), px(900.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let short_surface = surface_bounds
            .borrow()
            .expect("short dialog surface bounds");
        assert!(
            short_surface.size.height < px(320.),
            "short dialog must keep natural height in a tall window, got {:?}",
            short_surface.size.height
        );

        // 2. Tall dialog fits inside 1200x760 (inset below tab bar), 1024x600, half-height
        //    split pane (top_bar=380 in 760 -> 380px pane), and narrow 540x460.
        host.update(cx, |h, cx| {
            h.body_height = 1200.;
            cx.notify();
        });
        for (w, h, top_bar) in [
            (1200., 760., 40.),
            (1024., 600., 40.),
            (1024., 760., 380.),
            (540., 460., 40.),
        ] {
            let min_v_margin = px(12.);
            host.update(cx, |host, cx| {
                host.top_bar = top_bar;
                cx.notify();
            });
            cx.simulate_resize(gpui::size(px(w), px(h)));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let pane = cx.debug_bounds("pane-container").unwrap();
            let surface = surface_bounds.borrow().expect("tall dialog surface bounds");
            let header = cx.debug_bounds("dialog-header").unwrap();
            let top = cx.debug_bounds("dialog-top-item").unwrap();
            let cancel = cx.debug_bounds("dialog-button-0").unwrap();
            let apply = cx.debug_bounds("dialog-button-1").unwrap();
            assert!(
                surface.top() >= pane.top() + min_v_margin,
                "{w}x{h} (top_bar={top_bar}): surface top {:?} encroached pane top {:?}",
                surface.top(),
                pane.top()
            );
            assert!(
                surface.bottom() <= pane.bottom() - min_v_margin,
                "{w}x{h} (top_bar={top_bar}): surface bottom {:?} clipped near pane bottom {:?}",
                surface.bottom(),
                pane.bottom()
            );
            assert!(
                cancel.bottom() <= surface.bottom() && apply.bottom() <= surface.bottom(),
                "{w}x{h}: footer buttons must stay inside dialog surface"
            );
            assert!(
                top.top() >= header.bottom() && top.bottom() <= cancel.top(),
                "{w}x{h}: dialog must open at top of body (top={:?}, header={:?}, cancel={:?})",
                top,
                header,
                cancel
            );

            // Wheel scrolling over the middle body scrolls content while header & footer stay fixed.
            let mid = point(surface.center().x, (header.bottom() + cancel.top()) * 0.5);
            cx.simulate_event(gpui::ScrollEvent {
                position: mid,
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-160.))),
                modifiers: gpui::Modifiers::none(),
                touch_phase: gpui::TouchPhase::Moved,
                ..Default::default()
            });
            cx.run_until_parked();
            let top_after = cx.debug_bounds("dialog-top-item").unwrap();
            let header_after = cx.debug_bounds("dialog-header").unwrap();
            let apply_after = cx.debug_bounds("dialog-button-1").unwrap();
            assert!(
                top_after.top() < top.top() - px(40.),
                "{w}x{h}: wheel scroll must scroll dialog body (before={:?}, after={:?})",
                top.top(),
                top_after.top()
            );
            assert_eq!(
                header_after, header,
                "{w}x{h}: header must stay fixed on scroll"
            );
            assert_eq!(
                apply_after, apply,
                "{w}x{h}: footer must stay fixed on scroll"
            );

            // Visible scrollbar thumb is painted when the body overflows.
            cx.update(|window, cx| {
                let thumb: gpui::Hsla = rgba(if cx.global::<Settings>().active.dark {
                    tokens::DARK.scrollbar_thumb
                } else {
                    tokens::LIGHT.scrollbar_thumb
                })
                .into();
                let has_thumb = window
                    .painted_quads()
                    .iter()
                    .any(|quad| quad.background == gpui::solid_background(thumb));
                assert!(
                    has_thumb,
                    "{w}x{h}: overflowing dialog body must paint a visible scrollbar thumb"
                );
            });

            // Reset scroll to top before next size.
            cx.simulate_event(gpui::ScrollEvent {
                position: mid,
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(240.))),
                modifiers: gpui::Modifiers::none(),
                touch_phase: gpui::TouchPhase::Moved,
                ..Default::default()
            });
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn fullscreen_dialog_fills_viewport_and_custom_padding_scales_at_125(cx: &mut TestAppContext) {
        struct FlexHost {
            focus: FocusHandle,
            fullscreen: bool,
            surface_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
        }
        impl Render for FlexHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let surface_bounds = self.surface_bounds.clone();
                div().relative().size_full().child(
                    Dialog::new(&self.focus, "Recognize Text")
                        .description("sample.pdf")
                        .description_size(tokens::TEXT_SIZE_KICKER)
                        .scrollbar_gutter(false)
                        .body_vertical_padding(0.0, tokens::SPACE_3XL)
                        .fullscreen(self.fullscreen)
                        .on_bounds(move |bounds, _| *surface_bounds.borrow_mut() = Some(bounds))
                        .button(DialogButton::ghost("Cancel", |_, _| {}))
                        .button(DialogButton::primary("Run OCR", |_, _| {}))
                        .child(div().h(px(24.)).child("Body")),
                )
            }
        }

        cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            crate::ui::install(cx);
        });
        let surface_bounds: Rc<RefCell<Option<Bounds<Pixels>>>> = Rc::default();
        let (host, cx) = cx.add_window_view(|_, cx| FlexHost {
            focus: cx.focus_handle(),
            fullscreen: true,
            surface_bounds: surface_bounds.clone(),
        });
        cx.simulate_resize(gpui::size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let full = surface_bounds.borrow().expect("fullscreen surface bounds");
        assert_eq!(full.origin, point(px(0.), px(0.)));
        assert_eq!(full.size, gpui::size(px(800.), px(600.)));

        // Non-fullscreen at 100% vs 125% scales the footer button cleanly.
        host.update(cx, |h, cx| {
            h.fullscreen = false;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let btn_100 = cx.debug_bounds("dialog-button-1").unwrap();

        cx.update(|window, cx| {
            crate::shell::settings::Settings::set_preference(
                crate::shell::settings::PreferenceEdit::UiScale(4),
                cx,
            );
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let btn_125 = cx.debug_bounds("dialog-button-1").unwrap();
        assert!(
            btn_125.size.height > btn_100.size.height + px(4.),
            "dialog button height must scale at 125% ({btn_100:?} -> {btn_125:?})"
        );
        cx.update(|_, cx| {
            crate::shell::settings::Settings::set_preference(
                crate::shell::settings::PreferenceEdit::UiScale(2),
                cx,
            );
        });
    }

    #[gpui::test]
    fn tab_reveals_the_footer_in_a_short_split_of_a_tall_window(cx: &mut TestAppContext) {
        struct Pane(Entity<Host>);
        impl Render for Pane {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().w_full().h(px(160.)).child(self.0.clone())
            }
        }
        let (host, cx) = setup(cx);
        cx.simulate_resize(gpui::size(px(800.), px(900.)));
        cx.update(|window, cx| {
            window.replace_root(cx, |_, _| Pane(host.clone()));
            window.focus(&host.read(cx).focus.clone(), cx);
        });
        press(cx, "tab");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let button = cx.debug_bounds("dialog-button-0").unwrap();
        let header = cx.debug_bounds("dialog-header").unwrap();
        assert!(
            button.bottom() <= px(160. - tokens::SPACE_9XL) && header.top() < px(tokens::SPACE_9XL),
            "{header:?}, {button:?}"
        );
    }

    #[gpui::test]
    fn tab_brings_the_selected_button_into_a_short_window(cx: &mut TestAppContext) {
        let (host, cx) = setup(cx);
        cx.update(|_, cx| {
            crate::shell::settings::Settings::set_preference(
                crate::shell::settings::PreferenceEdit::UiScale(4),
                cx,
            );
        });
        cx.simulate_resize(gpui::size(px(480.), px(200.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let below = |cx: &mut VisualTestContext| {
            cx.debug_bounds("dialog-button-0").unwrap().bottom() > px(200.)
        };
        assert!(below(cx), "the window must be too short for this test");
        press(cx, "tab");
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        assert_eq!(cx.read(|cx| host.read(cx).selected), Some(0));
        assert!(!below(cx), "the selected button is out of sight");
    }

    #[gpui::test]
    fn dialog_body_has_no_sliver_scroll_when_window_has_room(cx: &mut TestAppContext) {
        struct ScrollHost {
            focus: FocusHandle,
            scroll: ScrollHandle,
            rows: usize,
        }

        impl Render for ScrollHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let mut dialog = Dialog::new(&self.focus, "Optimize PDF")
                    .description("Adjust compression settings before saving.")
                    .body_scroll(&self.scroll)
                    .button(DialogButton::secondary("Cancel", |_, _| {}))
                    .button(DialogButton::primary("Optimize", |_, _| {}));
                for i in 0..self.rows {
                    dialog = dialog.child(div().h(px(36.)).flex_none().child(format!("Row {i}")));
                }
                div().size_full().relative().child(dialog)
            }
        }

        cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            crate::ui::install(cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| ScrollHost {
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            rows: 10,
        });
        // Window with plenty of room: body must take full content height with zero scroll.
        cx.simulate_resize(gpui::size(px(1200.), px(900.)));
        for scale_pref in [2, 4, 6] {
            cx.update(|window, cx| {
                crate::shell::settings::Settings::set_preference(
                    crate::shell::settings::PreferenceEdit::UiScale(scale_pref),
                    cx,
                );
                window.refresh();
                window.draw(cx).clear(cx);
            });
            let max_y = cx.read(|cx| host.read(cx).scroll.max_offset().y);
            assert_eq!(
                max_y,
                px(0.),
                "dialog with room in window must not scroll by a sliver at scale pref {scale_pref}: max_offset.y={max_y:?}"
            );
        }
        // Short window where content genuinely exceeds height: must scroll.
        cx.update(|_, cx| {
            crate::shell::settings::Settings::set_preference(
                crate::shell::settings::PreferenceEdit::UiScale(2),
                cx,
            );
        });
        cx.simulate_resize(gpui::size(px(1200.), px(300.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let short_max_y = cx.read(|cx| host.read(cx).scroll.max_offset().y);
        assert!(
            short_max_y > px(0.),
            "dialog in a genuinely short window must scroll: {short_max_y:?}"
        );
        // The smallest window at the largest size: the buttons scroll into reach.
        cx.update(|_, cx| {
            crate::shell::settings::Settings::set_preference(
                crate::shell::settings::PreferenceEdit::UiScale(4),
                cx,
            );
        });
        cx.simulate_resize(gpui::size(px(480.), px(320.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let scroll = cx.read(|cx| host.read(cx).scroll.clone());
        let view = scroll.bounds();
        assert!(
            view.size.height > px(250.),
            "too little of the dialog is visible: {view:?}"
        );
        scroll.set_offset(gpui::point(px(0.), -scroll.max_offset().y));
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        for button in ["dialog-button-0", "dialog-button-1"] {
            let bounds = cx.debug_bounds(button).unwrap();
            assert!(
                bounds.top() >= view.top() && bounds.bottom() <= view.bottom(),
                "{button} {bounds:?} stays outside {view:?}"
            );
        }
    }

    #[gpui::test]
    fn keyboard_off_without_selected_lets_tab_and_enter_reach_close_and_footer_buttons(
        cx: &mut TestAppContext,
    ) {
        struct NativeHost {
            focus: FocusHandle,
            pass_selected: bool,
            seen: Rc<RefCell<Vec<String>>>,
            leaked_keys: Rc<RefCell<usize>>,
        }

        impl Render for NativeHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let seen = self.seen.clone();
                let log = move |what: &'static str| {
                    let seen = seen.clone();
                    move |_: &mut Window, _: &mut App| seen.borrow_mut().push(what.into())
                };
                let mut dialog = Dialog::new(&self.focus, "Equalize page sizes")
                    .keyboard(false)
                    .on_dismiss("Close", log("dismiss"))
                    .button(DialogButton::primary("Apply", log("apply")))
                    .button(DialogButton::with(
                        ButtonLook::Outline,
                        "Disabled",
                        Press::Refused(None),
                    ))
                    .button(DialogButton::secondary("Done", log("done")));
                if self.pass_selected {
                    dialog = dialog.selected(None);
                }
                let leaked = self.leaked_keys.clone();
                div()
                    .size_full()
                    .relative()
                    .on_key_down(move |_, _, _| *leaked.borrow_mut() += 1)
                    .child(dialog)
            }
        }

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let seen = Rc::new(RefCell::new(Vec::new()));
        let leaked_keys = Rc::new(RefCell::new(0));
        let (host, cx) = cx.add_window_view(|_, cx| NativeHost {
            focus: cx.focus_handle(),
            pass_selected: false,
            seen: seen.clone(),
            leaked_keys: leaked_keys.clone(),
        });
        cx.simulate_accessibility_activation();

        let focused_label = |cx: &mut VisualTestContext| -> Option<String> {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let tree = window.debug_a11y_tree_json().unwrap();
                let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
                let focus = tree["gpui_focus"].as_str()?;
                tree["nodes"][focus]["aria"]["label"]
                    .as_str()
                    .map(str::to_owned)
            })
        };
        let tap_key = |cx: &mut VisualTestContext, key: &str| {
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            cx.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
        };

        cx.update(|window, cx| {
            window.activate_window();
            window.focus(&host.read(cx).focus.clone(), cx);
            window.draw(cx).clear(cx);
        });

        // Tab reaches Close, Apply, and Done (skipping Disabled), and Enter/Space presses each
        // without leaking the key to the parent container.
        let mut visited = Vec::new();
        for _ in 0..8 {
            cx.update(|window, cx| window.focus_next(cx));
            if let Some(label) = focused_label(cx) {
                if !visited.contains(&label) {
                    visited.push(label.clone());
                    match label.as_str() {
                        "Close" => tap_key(cx, "enter"),
                        "Apply" => tap_key(cx, "enter"),
                        "Done" => tap_key(cx, "space"),
                        _ => {}
                    }
                }
            }
        }
        assert!(visited.contains(&"Close".to_owned()), "visited {visited:?}");
        assert!(visited.contains(&"Apply".to_owned()), "visited {visited:?}");
        assert!(visited.contains(&"Done".to_owned()), "visited {visited:?}");
        assert!(
            !visited.contains(&"Disabled".to_owned()),
            "disabled button must not be a Tab stop: {visited:?}"
        );
        assert_eq!(
            *seen.borrow(),
            vec!["dismiss", "apply", "done"],
            "Enter/Space must activate each focused button"
        );
        assert_eq!(*leaked_keys.borrow(), 0, "button press keys must not leak");

        // When the caller passes `.selected(..)`, footer buttons stay hosted (not Tab stops).
        host.update(cx, |host, cx| {
            host.pass_selected = true;
            cx.notify();
        });
        cx.update(|window, cx| {
            window.focus(&host.read(cx).focus.clone(), cx);
            window.draw(cx).clear(cx);
        });
        let mut hosted_visited = Vec::new();
        for _ in 0..8 {
            cx.update(|window, cx| window.focus_next(cx));
            if let Some(label) = focused_label(cx) {
                hosted_visited.push(label);
            }
        }
        for label in ["Close", "Apply", "Done"] {
            assert!(
                !hosted_visited.contains(&label.to_owned()),
                "hosted dialog must keep {label} out of Tab order: {hosted_visited:?}"
            );
        }
    }
}
