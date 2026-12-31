//! Controlled choices, badges, and radio cards (Stable's `AppRadioGroup` and `AppBadge`).
//!
//! - [`ChoiceRow`] + [`RadioGroup`] keep caller-owned keyboard cursor for dialog lists.
//! - [`RadioCardGroup`] + [`RadioCard`] render Stable's `variant="card"` and `variant="table"`
//!   radio cards with title, description, optional [`Badge`], trailing size/metadata text in
//!   fixed-width digits, roving focus, arrow-key navigation, and zero-shift borders/rings.

use super::tokens;
use crate::shell::{settings::Settings, theme::Theme};
use crate::ui::ControlStates as _;
use accesskit::Toggled;
use gpui::{
    App, BoxShadow, Div, ElementId, FocusHandle, FontWeight, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, RenderOnce, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, font, prelude::FluentBuilder, px, relative,
    rgba, svg,
};
use gpui_component::{ActiveTheme, h_flex, v_flex};
use std::rc::Rc;

/// Colour tone matching Stable's `AppBadge`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BadgeTone {
    #[default]
    Primary,
    Neutral,
    Success,
    Info,
    Warning,
    Error,
}

/// Visual treatment matching Stable's `AppBadge`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BadgeVariant {
    #[default]
    Subtle,
    Soft,
    Solid,
    Outline,
}

/// Compactness matching Stable's `AppBadge` (`xs`, `sm`, `md`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BadgeSize {
    #[default]
    Xs,
    Sm,
    Md,
}

/// Stable's `AppBadge`: compact pill/tag for radio cards, disclosures, and status rows.
#[allow(dead_code)]
#[derive(Clone, Debug, IntoElement)]
pub struct Badge {
    label: SharedString,
    tone: BadgeTone,
    variant: BadgeVariant,
    size: BadgeSize,
}

#[allow(dead_code)]
impl Badge {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            tone: BadgeTone::Primary,
            variant: BadgeVariant::Subtle,
            size: BadgeSize::Xs,
        }
    }

    pub fn tone(mut self, tone: BadgeTone) -> Self {
        self.tone = tone;
        self
    }

    pub fn variant(mut self, variant: BadgeVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn size(mut self, size: BadgeSize) -> Self {
        self.size = size;
        self
    }

    pub(super) fn colors(&self, dark: bool) -> (Hsla, Hsla, Hsla) {
        let theme = Theme::new(dark);
        let palette = crate::ui::contrast::palette(dark);

        let tone_color: Hsla = match self.tone {
            BadgeTone::Primary => theme.primary,
            BadgeTone::Neutral => theme.text,
            BadgeTone::Success => theme.success,
            BadgeTone::Info => theme.info,
            BadgeTone::Warning => theme.warning,
            BadgeTone::Error => theme.error,
        };

        let high_contrast = crate::ui::contrast::active();
        if self.tone == BadgeTone::Neutral {
            match self.variant {
                BadgeVariant::Solid => (
                    rgba(palette.bg_inverted).into(),
                    rgba(palette.text_inverted).into(),
                    gpui::transparent_black(),
                ),
                BadgeVariant::Outline => (theme.chrome, theme.text, theme.strong_border),
                BadgeVariant::Soft => (
                    if high_contrast {
                        theme.chrome
                    } else {
                        theme.elevated
                    },
                    theme.text,
                    if high_contrast {
                        theme.border
                    } else {
                        gpui::transparent_black()
                    },
                ),
                BadgeVariant::Subtle => (
                    if high_contrast {
                        theme.chrome
                    } else {
                        theme.elevated
                    },
                    theme.text,
                    theme.strong_border,
                ),
            }
        } else if high_contrast {
            match self.variant {
                BadgeVariant::Solid => (
                    tone_color,
                    rgba(palette.text_inverted).into(),
                    gpui::transparent_black(),
                ),
                BadgeVariant::Outline | BadgeVariant::Soft | BadgeVariant::Subtle => {
                    (theme.chrome, tone_color, tone_color)
                }
            }
        } else {
            match self.variant {
                BadgeVariant::Solid => (
                    tone_color,
                    rgba(palette.text_inverted).into(),
                    gpui::transparent_black(),
                ),
                BadgeVariant::Outline => (
                    gpui::transparent_black(),
                    tone_color,
                    tone_color.opacity(0.50),
                ),
                BadgeVariant::Soft => (
                    tone_color.opacity(0.10),
                    theme.text,
                    gpui::transparent_black(),
                ),
                BadgeVariant::Subtle => (
                    tone_color.opacity(0.10),
                    theme.text,
                    tone_color.opacity(0.25),
                ),
            }
        }
    }
}

impl RenderOnce for Badge {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (dark, scale) = cx
            .try_global::<Settings>()
            .map_or((false, 1.0), |settings| {
                (settings.active.dark, settings.active.scale())
            });
        let (bg, fg, border) = self.colors(dark);
        let s = |v: f32| px(v * scale);

        let (py, px_pad, radius, font_size) = match self.size {
            BadgeSize::Xs => (
                tokens::SPACE_3XS,
                tokens::SPACE_SM,
                tokens::RADIUS_XS,
                tokens::FONT_SIZE_3XS,
            ),
            BadgeSize::Sm => (
                tokens::SPACE_SM,
                tokens::SPACE_LG,
                tokens::RADIUS_XS,
                tokens::FONT_SIZE_2XS,
            ),
            BadgeSize::Md => (
                tokens::SPACE_SM,
                tokens::SPACE_3XL,
                tokens::RADIUS_MD,
                tokens::FONT_SIZE_XS,
            ),
        };

        div()
            .flex()
            .flex_none()
            .items_center()
            .px(s(px_pad))
            .py(s(py))
            .rounded(s(radius))
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(fg)
            .text_size(s(font_size))
            .when_else(
                matches!(self.size, BadgeSize::Xs | BadgeSize::Sm),
                |el| el.line_height(s(tokens::CONTROL_ICON_XS)),
                |el| el.line_height(relative(tokens::LINE_HEIGHT_XS)),
            )
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .child(self.label)
    }
}

/// Visual layout for [`RadioCardGroup`], matching Stable's `AppRadioGroup` variants.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RadioCardVariant {
    /// Separate rounded cards with spacing between options (`variant="card"`).
    Card,
    /// Contiguous hairline-bordered stack (`variant="table"` in Optimize and DjVu dialogs).
    #[default]
    Table,
}

/// Flow direction for [`RadioGroup`] and [`RadioCardGroup`] (`AppRadioGroup orientation`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RadioOrientation {
    #[default]
    Vertical,
    Horizontal,
}

/// Whether each [`RadioCard`] renders a leading radio circle.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RadioIndicator {
    #[default]
    Start,
    Hidden,
}

/// One option inside [`RadioCardGroup<T>`].
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct RadioCard<T> {
    pub value: T,
    pub title: SharedString,
    /// Optional inline secondary text next to `title` (e.g. `72 DPI`), rendered
    /// muted in `TEXT_SIZE_KICKER` before any [`Badge`].
    pub title_meta: Option<SharedString>,
    pub description: Option<SharedString>,
    pub badge: Option<Badge>,
    /// Trailing fixed-width metadata such as estimated size (`~1.2 MB`) or DPI (`300 DPI`).
    pub size_text: Option<SharedString>,
    pub icon: Option<&'static str>,
    pub disabled: bool,
    pub disabled_reason: Option<SharedString>,
}

#[allow(dead_code)]
impl<T> RadioCard<T> {
    pub fn new(value: T, title: impl Into<SharedString>) -> Self {
        Self {
            value,
            title: title.into(),
            title_meta: None,
            description: None,
            badge: None,
            size_text: None,
            icon: None,
            disabled: false,
            disabled_reason: None,
        }
    }

    pub fn title_meta(mut self, text: impl Into<SharedString>) -> Self {
        self.title_meta = Some(text.into());
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn badge(mut self, badge: Badge) -> Self {
        self.badge = Some(badge);
        self
    }

    pub fn size_text(mut self, text: impl Into<SharedString>) -> Self {
        self.size_text = Some(text.into());
        self
    }

    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn disabled_reason(mut self, reason: impl Into<SharedString>) -> Self {
        self.disabled_reason = Some(reason.into());
        self
    }
}

type CardChangeHandler<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;

/// Stable's framed radio card / table group (`AppRadioGroup variant="card" | "table"`).
///
/// Stateless `RenderOnce` control with roving focus, Up/Down/Left/Right/Home/End/Space/Enter
/// navigation, permanent 1 px borders, inset focus rings, and fixed-width trailing size text.
#[allow(dead_code)]
#[derive(IntoElement)]
pub struct RadioCardGroup<T: Clone + PartialEq + 'static> {
    id: ElementId,
    legend: SharedString,
    hide_legend: bool,
    options: Vec<RadioCard<T>>,
    selected: Option<T>,
    variant: RadioCardVariant,
    orientation: RadioOrientation,
    indicator: RadioIndicator,
    compact: bool,
    spaced: bool,
    disabled: bool,
    controlled_focus: Option<(FocusHandle, bool)>,
    reveal_selected: Option<gpui::ScrollHandle>,
    on_change: Option<CardChangeHandler<T>>,
}

#[allow(dead_code)]
impl<T: Clone + PartialEq + 'static> RadioCardGroup<T> {
    pub fn new(
        id: impl Into<ElementId>,
        legend: impl Into<SharedString>,
        options: Vec<RadioCard<T>>,
        selected: Option<T>,
    ) -> Self {
        Self {
            id: id.into(),
            legend: legend.into(),
            hide_legend: false,
            options,
            selected,
            variant: RadioCardVariant::Table,
            orientation: RadioOrientation::Vertical,
            indicator: RadioIndicator::Start,
            compact: false,
            spaced: false,
            disabled: false,
            controlled_focus: None,
            reveal_selected: None,
            on_change: None,
        }
    }

    pub fn hide_legend(mut self, hide: bool) -> Self {
        self.hide_legend = hide;
        self
    }

    pub fn variant(mut self, variant: RadioCardVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn orientation(mut self, orientation: RadioOrientation) -> Self {
        self.orientation = orientation;
        self
    }

    pub fn horizontal(mut self) -> Self {
        self.orientation = RadioOrientation::Horizontal;
        self
    }

    pub fn indicator(mut self, indicator: RadioIndicator) -> Self {
        self.indicator = indicator;
        self
    }

    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    /// Separates `Table` rows with `SPACE_3XL` (8 px) while keeping Stable's
    /// outer-only corner rounding (`DjvuConvertDialog.vue`'s `.convert-preset-group`).
    pub fn spaced(mut self, spaced: bool) -> Self {
        self.spaced = spaced;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Keeps focus on a caller-owned handle (such as a dialog surface) instead of creating
    /// per-card focus handles, reporting `aria_active_descendant` and painting the focus ring
    /// on the selected card whenever `active` is true.
    pub fn controlled_focus(mut self, focus: FocusHandle, active: bool) -> Self {
        self.controlled_focus = Some((focus, active));
        self
    }

    /// Reveal the selected row in an enclosing scrollable dialog after keyboard navigation.
    pub fn reveal_selected(mut self, scroll: Option<gpui::ScrollHandle>) -> Self {
        self.reveal_selected = scroll;
        self
    }

    pub fn on_change(mut self, handler: impl Fn(T, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

#[allow(dead_code)]
fn next_enabled_card<T>(
    options: &[RadioCard<T>],
    current: usize,
    delta: isize,
    group_disabled: bool,
) -> Option<usize> {
    if group_disabled || options.is_empty() {
        return None;
    }
    let len = options.len();
    for step in 1..=len {
        let idx = ((current as isize + delta * step as isize).rem_euclid(len as isize)) as usize;
        if !options[idx].disabled {
            return Some(idx);
        }
    }
    None
}

#[allow(dead_code)]
fn edge_enabled_card<T>(
    options: &[RadioCard<T>],
    last: bool,
    group_disabled: bool,
) -> Option<usize> {
    if group_disabled {
        return None;
    }
    if last {
        options.iter().rposition(|o| !o.disabled)
    } else {
        options.iter().position(|o| !o.disabled)
    }
}

impl<T: Clone + PartialEq + 'static> RenderOnce for RadioCardGroup<T> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (dark, scale) = cx
            .try_global::<Settings>()
            .map_or((false, 1.0), |settings| {
                (settings.active.dark, settings.active.scale())
            });
        let theme = Theme::new(dark);
        let palette = crate::ui::contrast::palette(dark);
        let s = |v: f32| px(v * scale);

        let field_border: Hsla = rgba(palette.field_border).into();
        let group_disabled = self.disabled;
        let selected_ix = self
            .selected
            .as_ref()
            .and_then(|sel| self.options.iter().position(|o| &o.value == sel))
            .or_else(|| self.options.iter().position(|o| !o.disabled))
            .unwrap_or(0);

        let controlled_focus = self.controlled_focus;
        let handles: Option<Vec<FocusHandle>> = controlled_focus.is_none().then(|| {
            (0..self.options.len())
                .map(|ix| {
                    let key = (self.id.clone(), SharedString::from(format!("card-{ix}")));
                    let is_tab_stop =
                        !group_disabled && !self.options[ix].disabled && ix == selected_ix;
                    window
                        .use_keyed_state(key, cx, |_, cx| cx.focus_handle())
                        .read(cx)
                        .clone()
                        .tab_stop(is_tab_stop)
                })
                .collect()
        });

        let is_table = self.variant == RadioCardVariant::Table;
        let compact_table = is_table && self.compact;
        let (pad_y, pad_x) = if compact_table {
            (tokens::SPACE_6XL, tokens::SPACE_9XL)
        } else if is_table {
            // Stable (`AppRadioGroup.vue` `.app-radio-group--table.app-radio-group--md`):
            // 4 px vertical, 10 px horizontal (~66 px for a 3-line card).
            (tokens::SPACE_SM, tokens::SPACE_6XL)
        } else if self.compact {
            (tokens::SPACE_6XL, tokens::SPACE_6XL)
        } else {
            (tokens::SPACE_10XL, tokens::SPACE_10XL)
        };
        let dot_size = if self.compact {
            tokens::ICON_SIZE_XS
        } else {
            tokens::CONTROL_ICON_SM
        };
        let inner_dot = if self.compact {
            tokens::SPACE_SM
        } else {
            tokens::SPACE_LG
        };

        let is_horizontal = self.orientation == RadioOrientation::Horizontal;
        let has_gap = !is_table || self.spaced;
        let mut list = div()
            .flex()
            .when(is_horizontal, |el| el.flex_row().flex_wrap())
            .when(!is_horizontal, |el| el.flex_col())
            .w_full()
            .min_w_0()
            .when(has_gap, |el| el.gap(s(tokens::SPACE_3XL)));

        if let Some(scroll) = self.reveal_selected {
            list = list.on_children_prepainted(move |rows, window, cx| {
                let Some(row) = rows.get(selected_ix) else {
                    return;
                };
                let viewport = scroll.bounds();
                let delta = (viewport.top() - row.top()).max(px(0.))
                    + (viewport.bottom() - row.bottom()).min(px(0.));
                if delta != px(0.) {
                    let scroll = scroll.clone();
                    window.defer(cx, move |window, _| {
                        let mut offset = scroll.offset();
                        offset.y += delta;
                        scroll.set_offset(offset);
                        window.refresh();
                    });
                }
            });
        }

        let count = self.options.len();
        let all_options = self.options;
        for (ix, opt) in all_options.iter().enumerate() {
            let is_selected = self.selected.as_ref() == Some(&opt.value);
            let item_disabled = group_disabled || opt.disabled;
            let (focused, active_descendant) = match (&controlled_focus, &handles) {
                (Some((owner, active)), _) => (
                    *active
                        && is_selected
                        && owner.is_focused(window)
                        && window.last_input_was_keyboard(),
                    *active && is_selected && !item_disabled,
                ),
                (None, Some(handles)) => (
                    handles[ix].is_focused(window) && window.last_input_was_keyboard(),
                    false,
                ),
                (None, None) => (false, false),
            };
            let value = opt.value.clone();
            let on_click = self.on_change.clone();
            let controlled_click_focus = controlled_focus.as_ref().map(|(owner, _)| owner.clone());
            let own_handle = handles.as_ref().map(|handles| handles[ix].clone());
            let own_key_state = handles
                .as_ref()
                .map(|handles| (self.on_change.clone(), all_options.clone(), handles.clone()));

            let (bg, border) = if is_selected {
                (
                    theme.raised.on,
                    if is_table {
                        field_border
                    } else {
                        theme.primary
                    },
                )
            } else {
                (
                    theme.chrome,
                    if is_table { field_border } else { theme.border },
                )
            };

            let mut a11y_desc_parts = Vec::new();
            if let Some(desc) = &opt.description {
                a11y_desc_parts.push(desc.as_ref());
            }
            if let Some(size_text) = &opt.size_text {
                a11y_desc_parts.push(size_text.as_ref());
            }
            if item_disabled && let Some(reason) = &opt.disabled_reason {
                a11y_desc_parts.push(reason.as_ref());
            }
            let a11y_desc = (!a11y_desc_parts.is_empty()).then(|| a11y_desc_parts.join(". "));

            let mut card = div()
                .id((self.id.clone(), SharedString::from(ix.to_string())))
                .debug_selector(|| format!("{}-{ix}", self.id))
                .role(Role::RadioButton)
                .aria_label(opt.title.clone())
                .aria_selected(is_selected)
                .aria_toggled(if is_selected {
                    Toggled::True
                } else {
                    Toggled::False
                })
                .when_some(a11y_desc, |el, desc| el.aria_description(desc))
                .when(active_descendant, |el| el.aria_active_descendant())
                .when(item_disabled, |el| {
                    el.a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .when_some(own_handle.clone(), |el, handle| el.track_focus(&handle))
                .relative()
                .flex()
                .when_else(
                    is_table && !compact_table,
                    |el| el.items_center(),
                    |el| el.items_start(),
                )
                .when(is_horizontal, |el| el.flex_1().min_w_0())
                .when(!is_horizontal, |el| el.w_full().min_w_0())
                .py(s(pad_y))
                .px(s(pad_x))
                .gap(s(tokens::SPACE_3XL))
                .border_1()
                .border_color(border)
                .bg(bg)
                .when(is_table && !self.spaced && !is_horizontal && ix > 0, |el| {
                    el.mt(px(-1.))
                })
                .when(is_table && !self.spaced && is_horizontal && ix > 0, |el| {
                    el.ml(px(-1.))
                })
                .when(is_table && !is_horizontal && ix == 0, |el| {
                    el.rounded_t(s(tokens::CONTROL_RADIUS))
                })
                .when(is_table && !is_horizontal && ix + 1 == count, |el| {
                    el.rounded_b(s(tokens::CONTROL_RADIUS))
                })
                .when(is_table && is_horizontal && ix == 0, |el| {
                    el.rounded_l(s(tokens::CONTROL_RADIUS))
                })
                .when(is_table && is_horizontal && ix + 1 == count, |el| {
                    el.rounded_r(s(tokens::CONTROL_RADIUS))
                })
                .when(!is_table, |el| el.rounded(s(tokens::RADIUS_2XL)))
                .when(item_disabled, |el| el.opacity(tokens::OPACITY_DISABLED))
                // Its own ink: the card holds more than its title.
                .when(!item_disabled, |el| {
                    el.control_states(theme.raised, is_selected)
                        .text_color(theme.text)
                })
                .when(focused && !item_disabled, |el| {
                    el.shadow(vec![
                        BoxShadow::new(px(0.), px(0.), theme.primary)
                            .spread_radius(s(tokens::DROP_INDICATOR_HEIGHT))
                            .inset(),
                    ])
                })
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_, window, cx| {
                    if item_disabled {
                        return;
                    }
                    if let Some(owner) = &controlled_click_focus {
                        window.focus(owner, cx);
                        if let Some(handler) = &on_click {
                            handler(value.clone(), window, cx);
                        }
                        return;
                    }
                    if let Some(click_focus) = &own_handle {
                        window.focus(click_focus, cx);
                    }
                    if !is_selected && let Some(handler) = &on_click {
                        handler(value.clone(), window, cx);
                    }
                })
                .when_some(own_key_state, |el, (on_key, nav_options, nav_handles)| {
                    el.on_key_down(move |event: &KeyDownEvent, window, cx| {
                        if group_disabled {
                            return;
                        }
                        if matches!(event.keystroke.key.as_str(), "space" | "enter") {
                            if !item_disabled {
                                cx.stop_propagation();
                                if !is_selected && let Some(handler) = &on_key {
                                    handler(nav_options[ix].value.clone(), window, cx);
                                }
                            }
                            return;
                        }
                        let target = match event.keystroke.key.as_str() {
                            "down" | "right" => {
                                next_enabled_card(&nav_options, ix, 1, group_disabled)
                            }
                            "up" | "left" => {
                                next_enabled_card(&nav_options, ix, -1, group_disabled)
                            }
                            "home" => edge_enabled_card(&nav_options, false, group_disabled),
                            "end" => edge_enabled_card(&nav_options, true, group_disabled),
                            _ => None,
                        };
                        if let Some(next_ix) = target {
                            cx.stop_propagation();
                            window.focus(&nav_handles[next_ix], cx);
                            if (next_ix != ix || !is_selected)
                                && let Some(handler) = &on_key
                            {
                                handler(nav_options[next_ix].value.clone(), window, cx);
                            }
                        }
                    })
                });

            if self.indicator == RadioIndicator::Start {
                let circle = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(s(dot_size))
                    .rounded_full()
                    .border_1()
                    .border_color(if is_selected {
                        theme.primary
                    } else {
                        theme.strong_border
                    })
                    .bg(if is_selected {
                        theme.primary
                    } else {
                        rgba(palette.surface_overlay).into()
                    })
                    .when(is_selected, |el| {
                        el.child(div().size(s(inner_dot)).rounded_full().bg(rgba(palette.bg)))
                    });
                card = card.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(s(if compact_table {
                            tokens::CONTROL_LINE_HEIGHT_XS
                        } else {
                            tokens::CONTROL_ICON_MD
                        }))
                        .child(circle),
                );
            }

            let mut header = div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .min_w_0()
                .gap(s(tokens::SPACE_SM));

            let mut title_group = div()
                .flex()
                .flex_wrap()
                .items_center()
                .flex_1()
                .min_w_0()
                .gap(s(tokens::SPACE_LG));

            if let Some(icon) = opt.icon {
                title_group = title_group.child(
                    svg()
                        .path(icon)
                        .size(s(tokens::CONTROL_ICON_SM))
                        .flex_none()
                        .text_color(if is_selected {
                            theme.strong
                        } else {
                            theme.text
                        }),
                );
            }

            title_group = title_group.child(
                div()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                    .line_height(relative(if compact_table {
                        tokens::LINE_HEIGHT_XS
                    } else {
                        tokens::LINE_HEIGHT_SM
                    }))
                    .font_weight(if compact_table {
                        FontWeight::NORMAL
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if item_disabled {
                        theme.muted
                    } else if is_selected {
                        theme.strong
                    } else if is_table {
                        theme.text
                    } else {
                        theme.muted
                    })
                    .child(opt.title.clone()),
            );

            if let Some(meta) = &opt.title_meta {
                title_group = title_group.child(
                    div()
                        .flex_none()
                        .text_size(s(tokens::TEXT_SIZE_KICKER))
                        .line_height(relative(tokens::LINE_HEIGHT_XS))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme.muted)
                        .whitespace_nowrap()
                        .child(meta.clone()),
                );
            }

            if let Some(badge) = opt.badge.clone() {
                title_group = title_group.child(badge);
            }

            header = header.child(title_group);

            if let Some(size_text) = &opt.size_text {
                header = header.child(
                    div()
                        .flex_none()
                        .font(font(tokens::FONT_MONO[0]))
                        .text_size(s(tokens::TEXT_SIZE_KICKER))
                        .line_height(relative(tokens::LINE_HEIGHT_SM))
                        .text_color(theme.muted)
                        .whitespace_nowrap()
                        .child(size_text.clone()),
                );
            }

            let mut body = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .when(!compact_table, |el| el.gap(s(tokens::SPACE_3XS)))
                .child(header);

            if let Some(desc) = &opt.description {
                body = body.child(
                    div()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(s(tokens::TEXT_SIZE_KICKER))
                        .line_height(relative(if is_table {
                            tokens::LINE_HEIGHT_XS
                        } else {
                            tokens::LINE_HEIGHT_BODY
                        }))
                        .text_color(theme.muted)
                        .child(desc.clone()),
                );
            }

            if item_disabled && let Some(reason) = &opt.disabled_reason {
                body = body.child(
                    div()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(s(tokens::TEXT_SIZE_CAPTION))
                        .line_height(relative(tokens::LINE_HEIGHT_BODY))
                        .text_color(theme.dimmed)
                        .child(reason.clone()),
                );
            }

            card = card.child(body);
            list = list.child(card);
        }

        div()
            .id(self.id)
            .role(Role::RadioGroup)
            .aria_label(self.legend.clone())
            .when(group_disabled, |el| {
                el.a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_SM))
            .when(!self.hide_legend, |el| {
                el.child(
                    div()
                        .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                        .line_height(relative(tokens::LINE_HEIGHT_SM))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(self.legend),
                )
            })
            .child(list)
    }
}

type Press = Box<dyn Fn(&mut Window, &mut App)>;

/// A wrapping choice row that shows selection with the raised `on` state fill.
/// Pass it to a RadioGroup to display the same option as a labelled radio.
#[derive(IntoElement)]
pub struct ChoiceRow {
    id: ElementId,
    label: SharedString,
    selected: bool,
    disabled: bool,
    keyboard_focus: bool,
    press: Press,
}

impl ChoiceRow {
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        selected: bool,
        press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            selected,
            disabled: false,
            keyboard_focus: false,
            press: Box::new(press),
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Mark the standalone row under the caller's keyboard cursor. The caller keeps focus.
    pub fn keyboard_focus(mut self, active: bool) -> Self {
        self.keyboard_focus = active;
        self
    }

    fn control(self, role: Role) -> Stateful<Div> {
        h_flex()
            .debug_selector(|| self.id.to_string())
            .id(self.id)
            .role(role)
            .aria_label(self.label)
            .aria_toggled(if self.selected {
                Toggled::True
            } else {
                Toggled::False
            })
            .flex_none()
            .min_w_0()
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(move |_, window, cx| (self.press)(window, cx))
    }
}

impl RenderOnce for ChoiceRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let scale = cx.global::<Settings>().active.scale();
        let pad = |size: f32| px(size * scale);
        let theme = cx.theme();
        let states = Theme::new(theme.is_dark()).raised;
        let label = self.label.clone();
        let selected = self.selected;
        let active = self.keyboard_focus;
        let focused = active && window.last_input_was_keyboard();
        self.control(Role::Button)
            .rounded(pad(tokens::CONTROL_RADIUS))
            .px(pad(tokens::SPACE_6XL))
            .py(pad(tokens::SPACE_LG))
            .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
            .line_height(relative(tokens::LINE_HEIGHT_SM))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.foreground)
            .when(selected, |row| row.font_weight(FontWeight::SEMIBOLD))
            .control_states(states, selected)
            .when(active, |row| row.aria_active_descendant())
            .when(focused, |row| {
                // Reserve the outline inside the padding so focus cannot reflow the label.
                row.border(pad(tokens::DROP_INDICATOR_HEIGHT))
                    .border_color(theme.primary)
                    .px(pad(tokens::SPACE_6XL - tokens::DROP_INDICATOR_HEIGHT))
                    .py(pad(tokens::SPACE_LG - tokens::DROP_INDICATOR_HEIGHT))
            })
            .child(div().min_w_0().whitespace_normal().child(label))
    }
}

/// An AppRadioGroup list (`vertical` by default, or `horizontal`), with its
/// legend and fully clickable labels.
#[derive(IntoElement)]
pub struct RadioGroup {
    id: ElementId,
    legend: SharedString,
    hide_legend: bool,
    orientation: RadioOrientation,
    disabled: bool,
    active: Option<usize>,
    options: Vec<ChoiceRow>,
}

impl RadioGroup {
    pub fn new(
        id: impl Into<ElementId>,
        legend: impl Into<SharedString>,
        active: Option<usize>,
    ) -> Self {
        Self {
            id: id.into(),
            legend: legend.into(),
            hide_legend: false,
            orientation: RadioOrientation::Vertical,
            disabled: false,
            active,
            options: Vec::new(),
        }
    }

    #[allow(dead_code)]
    pub fn orientation(mut self, orientation: RadioOrientation) -> Self {
        self.orientation = orientation;
        self
    }

    #[allow(dead_code)]
    pub fn horizontal(mut self) -> Self {
        self.orientation = RadioOrientation::Horizontal;
        self
    }

    #[allow(dead_code)]
    pub fn hide_legend(mut self, hide: bool) -> Self {
        self.hide_legend = hide;
        self
    }

    #[allow(dead_code)]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn option(mut self, row: ChoiceRow) -> Self {
        self.options.push(row);
        self
    }
}

impl RenderOnce for RadioGroup {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let scale = cx.global::<Settings>().active.scale();
        let pad = |size: f32| px(size * scale);
        let theme = cx.theme();
        let colors = crate::ui::contrast::palette(theme.is_dark());
        let disabled = self.disabled;
        let is_horizontal = self.orientation == RadioOrientation::Horizontal;
        let keyboard_ring = window.last_input_was_keyboard();
        let items = self.options.into_iter().enumerate().map(|(index, option)| {
            let row_disabled = disabled || option.disabled;
            let active = !row_disabled && self.active == Some(index);
            let label = option.label.clone();
            let circle = h_flex()
                .debug_selector(|| format!("{}-indicator", option.id))
                .flex_none()
                .justify_center()
                .rounded_full()
                .size(pad(tokens::CONTROL_ICON_SM))
                .when_else(
                    option.selected,
                    |circle| {
                        circle.bg(theme.primary).child(
                            div()
                                .size(pad(tokens::SPACE_LG))
                                .rounded_full()
                                .bg(rgba(colors.bg)),
                        )
                    },
                    |circle| {
                        circle
                            .bg(rgba(colors.surface_overlay))
                            .border_1()
                            .border_color(theme.input)
                    },
                )
                .when(active && keyboard_ring, |circle| {
                    circle.shadow(vec![
                        BoxShadow::new(px(0.), px(0.), theme.primary.opacity(0.25))
                            .spread_radius(pad(tokens::FOCUS_RING_WIDTH)),
                    ])
                });
            let row = if row_disabled {
                h_flex()
                    .debug_selector(|| option.id.to_string())
                    .id(option.id)
                    .role(Role::RadioButton)
                    .aria_label(option.label)
                    .aria_toggled(if option.selected {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                    .flex_none()
                    .min_w_0()
                    .opacity(tokens::OPACITY_DISABLED)
            } else {
                option.control(Role::RadioButton)
            };
            row.when(active, |row| row.aria_active_descendant())
                .gap(pad(if is_horizontal {
                    tokens::SPACE_SM
                } else {
                    tokens::SPACE_3XL
                }))
                .child(circle)
                .child(div().min_w_0().whitespace_normal().child(label))
        });

        let options_container = if is_horizontal {
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_x(pad(tokens::SPACE_9XL))
                .gap_y(pad(tokens::SPACE_SM))
                .children(items)
        } else {
            v_flex().gap(pad(tokens::SPACE_3XL)).children(items)
        };

        v_flex()
            .id(self.id)
            .role(Role::RadioGroup)
            .aria_label(self.legend.clone())
            .when(disabled, |el| {
                el.a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .flex_none()
            .gap(pad(tokens::SPACE_3XL))
            .text_size(pad(tokens::TEXT_SIZE_BODY))
            .text_color(theme.foreground)
            .line_height(pad(tokens::CONTROL_LINE_HEIGHT_SM))
            .when(!self.hide_legend, |el| {
                el.child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(relative(tokens::LINE_HEIGHT_XS))
                        .text_color(rgba(colors.text_highlighted))
                        .child(self.legend),
                )
            })
            .child(options_container)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        shell::settings::Settings,
        ui::{self, ChoiceRow, RadioGroup},
    };
    use gpui::{
        App, Context, IntoElement, Modifiers, ParentElement, Render, Styled, TestAppContext,
        Window, div, point, px, size,
    };
    use std::{cell::RefCell, rc::Rc};

    #[derive(Default)]
    struct Host(Rc<RefCell<Vec<usize>>>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let option = |index| {
                let events = self.0.clone();
                ChoiceRow::new(
                    ("choice", index),
                    "Option",
                    index != 1,
                    move |_, _: &mut App| {
                        events.borrow_mut().push(index);
                    },
                )
            };
            div()
                .flex()
                .flex_col()
                .w(px(240.))
                .child(
                    RadioGroup::new("choices", "Choices", Some(1))
                        .option(option(0))
                        .option(option(1)),
                )
                .child(option(2).keyboard_focus(true))
                .child(option(3))
        }
    }

    #[gpui::test]
    fn keyboard_outline_is_opt_in_and_click_clears_it(cx: &mut TestAppContext) {
        use crate::shell::theme::Theme;
        use gpui::{Background, Edges, ScaledPixels, VisualTestContext};
        use gpui_component::ActiveTheme;

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            ui::install(cx);
        });
        let (_, cx) = cx.add_window_view(|_, _| Host::default());
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let active = cx.debug_bounds("choice-2").unwrap();
        let other = cx.debug_bounds("choice-3").unwrap();
        let check = |cx: &mut VisualTestContext, keyboard| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let scale = window.scale_factor();
                let width = ScaledPixels(2. * scale);
                let states = Theme::new(cx.theme().is_dark()).raised;
                let active_fill: Background =
                    if keyboard { states.on } else { states.on_hover }.into();
                let other_fill: Background = states.on.into();
                let quads = window.painted_quads();
                for (bounds, fill, outlined) in
                    [(active, active_fill, keyboard), (other, other_fill, false)]
                {
                    let scaled = bounds.scale(scale);
                    assert!(
                        quads.iter().any(|quad| {
                            quad.bounds == scaled
                                && quad.background == fill
                                && quad.border_widths == Edges::default()
                        }),
                        "expected state fill {fill:?} at {bounds:?}"
                    );
                    let border_quad = quads.iter().find(|quad| {
                        quad.bounds == scaled && quad.border_widths != Edges::default()
                    });
                    if outlined {
                        let quad = border_quad.expect("missing keyboard outline quad");
                        assert_eq!(quad.border_color, cx.theme().primary);
                        assert_eq!(quad.border_widths, Edges::all(width));
                    } else {
                        assert!(
                            border_quad.is_none(),
                            "expected no border quad at {bounds:?}, got {border_quad:?}"
                        );
                    }
                }
            });
        };
        cx.simulate_keystrokes("tab");
        check(cx, true);
        cx.simulate_click(active.center(), Modifiers::none());
        check(cx, false);
    }

    #[gpui::test]
    fn radio_dots_labels_and_choice_rows_dispatch_one_press_each(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            ui::install(cx);
        });
        let (host, cx) = cx.add_window_view(|_, _| Host::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let dot = cx.debug_bounds("choice-0-indicator").unwrap();
        let second = cx.debug_bounds("choice-1").unwrap();
        let button = cx.debug_bounds("choice-2").unwrap();
        assert_eq!(dot.size, size(px(16.), px(16.)));
        assert_eq!(second.center().y - dot.center().y, px(28.));
        cx.simulate_click(dot.center(), Modifiers::none());
        cx.simulate_click(
            second.left_center() + point(px(40.), px(0.)),
            Modifiers::none(),
        );
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(*cx.read(|cx| host.read(cx).0.clone()).borrow(), [0, 1, 2]);
    }

    #[gpui::test]
    fn radio_card_group_navigates_with_keys_and_never_shifts_bounds(cx: &mut TestAppContext) {
        use super::{Badge, BadgeTone, RadioCard, RadioCardGroup, RadioCardVariant};
        use gpui::VisualTestContext;

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Preset {
            Balanced,
            Compact,
            Lossless,
        }

        struct CardHost {
            selected: Preset,
        }

        impl Render for CardHost {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let view = cx.entity();
                div().p(px(12.)).w(px(360.)).child(
                    RadioCardGroup::new(
                        "presets",
                        "Optimization preset",
                        vec![
                            RadioCard::new(Preset::Balanced, "Balanced")
                                .description("Good quality at smaller size")
                                .badge(Badge::new("Recommended").tone(BadgeTone::Primary))
                                .size_text("~1.4 MB"),
                            RadioCard::new(Preset::Compact, "Compact")
                                .description("Smaller file for sharing")
                                .size_text("~680 KB"),
                            RadioCard::new(Preset::Lossless, "Lossless")
                                .description("No image recompression")
                                .disabled(true)
                                .disabled_reason("Already minimal"),
                        ],
                        Some(self.selected),
                    )
                    .variant(RadioCardVariant::Table)
                    .on_change(move |next, _, cx| {
                        view.update(cx, |this, cx| {
                            this.selected = next;
                            cx.notify();
                        });
                    }),
                )
            }
        }

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            ui::install(cx);
        });
        let handle = cx.open_window(size(px(400.), px(320.)), |_, _| CardHost {
            selected: Preset::Balanced,
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        let first = cx.debug_bounds("presets-0").unwrap();
        let second = cx.debug_bounds("presets-1").unwrap();

        // Click selects Compact without shifting either card.
        cx.simulate_click(second.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |h, _| h.selected), Preset::Compact);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.debug_bounds("presets-0").unwrap(), first);
        assert_eq!(cx.debug_bounds("presets-1").unwrap(), second);

        // Down skips the disabled Lossless card and wraps back to Balanced.
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |h, _| h.selected), Preset::Balanced);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.debug_bounds("presets-0").unwrap(), first);
        assert_eq!(cx.debug_bounds("presets-1").unwrap(), second);
    }

    #[gpui::test]
    fn horizontal_radio_group_lays_out_options_side_by_side(cx: &mut TestAppContext) {
        use gpui::VisualTestContext;

        struct UnitHost {
            unit: usize,
        }

        impl Render for UnitHost {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let view = cx.entity();
                let make = |ix: usize, id: &'static str, label: &'static str| {
                    let view = view.clone();
                    ChoiceRow::new(id, label, self.unit == ix, move |_, cx| {
                        view.update(cx, |this, cx| {
                            this.unit = ix;
                            cx.notify();
                        });
                    })
                };
                div().p(px(12.)).w(px(320.)).child(
                    RadioGroup::new("units", "Units", None)
                        .horizontal()
                        .option(make(0, "unit-pt", "pt"))
                        .option(make(1, "unit-mm", "mm"))
                        .option(make(2, "unit-in", "in")),
                )
            }
        }

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            ui::install(cx);
        });
        let handle = cx.open_window(size(px(360.), px(120.)), |_, _| UnitHost { unit: 0 });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        let pt = cx.debug_bounds("unit-pt").unwrap();
        let mm = cx.debug_bounds("unit-mm").unwrap();
        let inch = cx.debug_bounds("unit-in").unwrap();
        // Horizontal row: same baseline y, strictly left-to-right x.
        assert!((f32::from(pt.origin.y) - f32::from(mm.origin.y)).abs() < 1.0);
        assert!((f32::from(mm.origin.y) - f32::from(inch.origin.y)).abs() < 1.0);
        assert!(pt.right() < mm.left());
        assert!(mm.right() < inch.left());

        cx.simulate_click(mm.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |h, _| h.unit), 1);
    }

    #[gpui::test]
    fn spaced_radio_card_table_matches_stable_height_and_scales_at_125(cx: &mut TestAppContext) {
        use super::{Badge, BadgeSize, RadioCard, RadioCardGroup, RadioCardVariant};
        use crate::shell::settings::PreferenceEdit;
        use crate::ui::tokens;
        use gpui::VisualTestContext;

        struct SpacedHost;
        impl Render for SpacedHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().p(px(12.)).w(px(400.)).child(
                    RadioCardGroup::new(
                        "djvu",
                        "Preset",
                        vec![
                            RadioCard::new(0usize, "Compact")
                                .title_meta("72 DPI")
                                .badge(Badge::new("Recommended").size(BadgeSize::Xs))
                                .description(
                                    "Balanced quality for reading and archiving.\nKeeps text crisp with smaller file size.",
                                ),
                            RadioCard::new(1usize, "Full quality")
                                .title_meta("150 DPI")
                                .description("Original resolution.\nLargest file size."),
                        ],
                        Some(0usize),
                    )
                    .variant(RadioCardVariant::Table)
                    .spaced(true),
                )
            }
        }

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            ui::install(cx);
        });
        let handle = cx.open_window(size(px(440.), px(320.)), |_, _| SpacedHost);
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        let first_100 = cx.debug_bounds("djvu-0").unwrap();
        let second_100 = cx.debug_bounds("djvu-1").unwrap();
        let gap_100 = f32::from(second_100.top() - first_100.bottom());
        assert!(
            (gap_100 - tokens::SPACE_3XL).abs() <= 1.5,
            "spaced Table group must separate rows by SPACE_3XL (8px), got {gap_100}"
        );
        let h_100 = f32::from(first_100.size.height);
        assert!(
            (54.0..=76.0).contains(&h_100),
            "3-line Table card should be ~66px tall at 100%, got {h_100}"
        );

        cx.update(|window, cx| {
            Settings::set_preference(PreferenceEdit::UiScale(4), cx);
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let first_125 = cx.debug_bounds("djvu-0").unwrap();
        assert!(
            first_125.size.height > first_100.size.height + px(8.),
            "RadioCardGroup must scale at 125% ({first_100:?} -> {first_125:?})"
        );
        cx.update(|_, cx| {
            Settings::set_preference(PreferenceEdit::UiScale(2), cx);
        });
    }
}
