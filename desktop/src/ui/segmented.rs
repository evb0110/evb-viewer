#![allow(dead_code)] // Track D wires ui::SegmentedControl into settings_page.rs.
//! Segmented control: Stable's `AppRadioGroup variant="table" indicator="hidden"`
//! / `.app-segmented` (Theme with icon + label segments; Interface Size with
//! equal-width text segments).
//!
//! Stateless `RenderOnce` control: the caller owns the selected value `T`,
//! passes localized labels and optional `ph:` icon names, and handles updates
//! in [`SegmentedControl::on_change`].
use super::tokens::{
    self, CONTROL_HEIGHT_SM, CONTROL_ICON_SM, CONTROL_RADIUS, DROP_INDICATOR_HEIGHT,
    LINE_HEIGHT_TEXT, OPACITY_DISABLED, SPACE_3XL, SPACE_LG, SPACE_SM, TEXT_SIZE_BODY_SM,
};
use crate::shell::{settings::Settings, theme::Theme};
use crate::ui::ControlStates as _;
use gpui::{
    App, ElementId, FocusHandle, FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, RenderOnce, Role, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px, relative, rgba, svg,
};
use std::rc::Rc;

/// One option inside [`SegmentedControl`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentOption<T> {
    pub value: T,
    pub label: SharedString,
    pub icon: Option<&'static str>,
    pub disabled: bool,
}

impl<T> SegmentOption<T> {
    pub fn new(value: T, label: impl Into<SharedString>) -> Self {
        Self {
            value,
            label: label.into(),
            icon: None,
            disabled: false,
        }
    }

    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

type ChangeHandler<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;

/// Presentation matching Stable's `AppSegmentedControl` (`group` or `tabs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SegmentedVariant {
    /// Framed pill/segmented value group (`AppSegmentedControl` default).
    #[default]
    Group,
    /// Borderless tab strip with a raised pill on the active tab (`.app-segmented--tabs`).
    Tabs,
}

/// Continuous horizontal segmented choice bar matching Stable's `.app-segmented`
/// / `.app-choice--table.app-choice--segment` (and `.app-segmented--tabs`).
#[derive(IntoElement)]
pub struct SegmentedControl<T: Clone + PartialEq + 'static> {
    id: ElementId,
    label: SharedString,
    options: Vec<SegmentOption<T>>,
    selected: T,
    variant: SegmentedVariant,
    equal_widths: bool,
    single_row: bool,
    stacked: bool,
    disabled: bool,
    focus_handles: Option<Vec<FocusHandle>>,
    on_change: Option<ChangeHandler<T>>,
}

impl<T: Clone + PartialEq + 'static> SegmentedControl<T> {
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        options: Vec<SegmentOption<T>>,
        selected: T,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            options,
            selected,
            variant: SegmentedVariant::Group,
            equal_widths: false,
            single_row: false,
            stacked: false,
            disabled: false,
            focus_handles: None,
            on_change: None,
        }
    }

    pub fn variant(mut self, variant: SegmentedVariant) -> Self {
        self.variant = variant;
        self
    }

    /// Convenience for `.variant(SegmentedVariant::Tabs)` (Stable's `.app-segmented--tabs`).
    pub fn tabs(mut self) -> Self {
        self.variant = SegmentedVariant::Tabs;
        self
    }

    /// Forces equal-width non-wrapping segments (`flex: 1 1 0%`, matching
    /// Stable's `.settings-theme-options`). By default segments use
    /// content-aware proportional sizing with wrapping (`flex: 1 0 auto`,
    /// matching Stable's `.settings-choice-group`) so long translations never
    /// overflow segment borders.
    pub fn equal_widths(mut self, equal_widths: bool) -> Self {
        self.equal_widths = equal_widths;
        self
    }

    /// Keeps segments on one non-wrapping row with natural label widths and crisp interior
    /// dividers (no negative border-collapse margins, suitable for single-row toolbars).
    pub fn single_row(mut self) -> Self {
        self.single_row = true;
        self
    }

    /// One compact full-width row per option, as Stable's card radio group.
    pub fn stacked(mut self) -> Self {
        self.stacked = true;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Uses caller-owned per-segment focus handles so parent layout transitions can
    /// focus the active segment directly without colliding across panes.
    pub fn focus_handles(mut self, handles: Vec<FocusHandle>) -> Self {
        self.focus_handles = Some(handles);
        self
    }

    pub fn on_change(mut self, handler: impl Fn(T, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

fn next_enabled<T>(
    options: &[SegmentOption<T>],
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

fn edge_enabled<T>(
    options: &[SegmentOption<T>],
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

impl<T: Clone + PartialEq + 'static> RenderOnce for SegmentedControl<T> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (dark, scale) = cx
            .try_global::<Settings>()
            .map_or((false, 1.0), |settings| {
                (settings.active.dark, settings.active.scale())
            });
        let theme = Theme::new(dark);
        let palette = crate::ui::contrast::palette(dark);
        let field_border: Hsla = rgba(palette.field_border).into();
        let group_disabled = self.disabled;
        let selected_ix = self.options.iter().position(|o| o.value == self.selected);

        let handles: Vec<FocusHandle> = (0..self.options.len())
            .map(|ix| {
                let is_tab_stop = !group_disabled && ix == selected_ix.unwrap_or(0);
                let handle = self
                    .focus_handles
                    .as_ref()
                    .and_then(|supplied| supplied.get(ix))
                    .cloned()
                    .unwrap_or_else(|| {
                        let key = (self.id.clone(), SharedString::from(ix.to_string()));
                        let state = window.use_keyed_state(key, cx, |_, cx| cx.focus_handle());
                        state.read(cx).clone()
                    });
                handle.tab_stop(is_tab_stop)
            })
            .collect();

        let equal_widths = self.equal_widths;
        let is_tabs = self.variant == SegmentedVariant::Tabs;
        let stacked = self.stacked && !is_tabs;
        let single_row = self.single_row && !is_tabs && !stacked && !equal_widths;
        let mut row = div()
            .id(self.id.clone())
            .role(if is_tabs {
                Role::TabList
            } else {
                Role::RadioGroup
            })
            .aria_label(self.label)
            .flex()
            .when(!equal_widths && !is_tabs && !single_row, |el| {
                el.flex_wrap()
            })
            .w_full()
            .min_h(px(CONTROL_HEIGHT_SM * scale))
            .overflow_hidden()
            .when(!is_tabs && !stacked, |el| {
                el.border_1()
                    .border_color(field_border)
                    .rounded(px(CONTROL_RADIUS))
                    .bg(theme.chrome)
            })
            .when(stacked, |el| {
                el.flex_col()
                    .flex_nowrap()
                    .gap(px(SPACE_SM * scale))
                    .border_0()
                    .bg(gpui::transparent_black())
            })
            .when(group_disabled, |el| {
                el.opacity(OPACITY_DISABLED)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            });

        let option_count = self.options.len();
        let all_options = self.options;
        for (ix, option) in all_options.iter().enumerate() {
            let is_selected = option.value == self.selected;
            let item_disabled = group_disabled || option.disabled;
            let handle = handles[ix].clone();
            let focused = handle.is_focused(window);
            let value = option.value.clone();
            let on_click = self.on_change.clone();
            let on_key_change = self.on_change.clone();
            let nav_options = all_options.clone();
            let nav_handles = handles.clone();

            let fg = if is_selected {
                theme.primary
            } else if is_tabs || item_disabled {
                theme.muted
            } else {
                theme.text
            };

            let mut segment = div()
                .id((self.id.clone(), SharedString::from(ix.to_string())))
                .debug_selector(|| format!("{}-{ix}", self.id))
                .role(if is_tabs {
                    Role::Tab
                } else {
                    Role::RadioButton
                })
                .aria_label(option.label.clone())
                .aria_selected(is_selected)
                .aria_toggled(if is_selected {
                    gpui::Toggled::True
                } else {
                    gpui::Toggled::False
                })
                .when(item_disabled, |el| {
                    el.a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .track_focus(&handle)
                .relative()
                .flex()
                .when(is_tabs, |el| {
                    el.flex_1()
                        .min_w_0()
                        .px(px(SPACE_SM * scale))
                        .rounded(px(CONTROL_RADIUS))
                })
                .when(!is_tabs && equal_widths, |el| {
                    el.flex_1().min_w_0().px(px(SPACE_LG * scale))
                })
                .when(single_row, |el| {
                    el.flex_grow(1.0)
                        .flex_shrink_0()
                        .min_h(px((CONTROL_HEIGHT_SM * scale - 2.).max(20.)))
                        .px(px(SPACE_3XL * scale))
                        .when(ix > 0, |el| el.border_l_1().border_color(field_border))
                })
                .when(!is_tabs && !equal_widths && !single_row, |el| {
                    el.max_w_full()
                        .flex_grow(1.0)
                        .flex_shrink_0()
                        .min_h(px((CONTROL_HEIGHT_SM * scale - 2.).max(20.)))
                        .px(px(SPACE_3XL * scale))
                        .ml(px(-1.))
                        .mt(px(-1.))
                        .border_l_1()
                        .border_t_1()
                        .border_color(field_border)
                })
                .items_center()
                .justify_center()
                .gap(px(SPACE_LG * scale))
                .py(px(SPACE_SM * scale))
                .text_color(fg)
                .text_size(px(TEXT_SIZE_BODY_SM * scale))
                .line_height(relative(LINE_HEIGHT_TEXT))
                .font_weight(segment_label_weight(self.variant, is_selected))
                .when(equal_widths || is_tabs, |el| {
                    el.whitespace_normal().text_center()
                })
                .when(single_row || stacked, |el| el.whitespace_nowrap())
                .when(!single_row && !stacked && !is_tabs && !equal_widths, |el| {
                    el.whitespace_normal().text_center()
                })
                .when(!is_tabs && equal_widths && ix > 0, |el| {
                    el.border_l_1().border_color(field_border)
                })
                .when(stacked, |el| {
                    el.w_full()
                        .ml(px(0.))
                        .mt(px(0.))
                        .min_h(px(tokens::CONTROL_HEIGHT_XS * scale))
                        .py(px(0.))
                        .border_1()
                        .border_color(field_border)
                        .rounded(px(CONTROL_RADIUS))
                        .text_size(px(tokens::FONT_SIZE_XS * scale))
                        .when(!is_selected, |el| {
                            el.bg(rgba(palette.bg_elevated)).text_color(theme.muted)
                        })
                })
                .when(item_disabled && is_selected, |el| theme.raised.mark_on(el))
                .when(!item_disabled, |el| {
                    el.control_states(theme.raised.lifting(theme.text), is_selected)
                })
                .when(!is_tabs && equal_widths && ix == 0, |el| {
                    el.rounded_l(px((CONTROL_RADIUS - 1.).max(0.)))
                })
                .when(!is_tabs && equal_widths && ix + 1 == option_count, |el| {
                    el.rounded_r(px((CONTROL_RADIUS - 1.).max(0.)))
                })
                .on_click(move |_, window, cx| {
                    if item_disabled {
                        return;
                    }
                    window.focus(&handle, cx);
                    if !is_selected && let Some(handler) = &on_click {
                        handler(value.clone(), window, cx);
                    }
                })
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    if group_disabled {
                        return;
                    }
                    let target = match event.keystroke.key.as_str() {
                        "right" | "down" => next_enabled(&nav_options, ix, 1, group_disabled),
                        "left" | "up" => next_enabled(&nav_options, ix, -1, group_disabled),
                        "home" => edge_enabled(&nav_options, false, group_disabled),
                        "end" => edge_enabled(&nav_options, true, group_disabled),
                        "space" | "enter" if !item_disabled => Some(ix),
                        _ => None,
                    };
                    if let Some(next_ix) = target {
                        cx.stop_propagation();
                        window.focus(&nav_handles[next_ix], cx);
                        if Some(next_ix) != selected_ix
                            && let Some(handler) = &on_key_change
                        {
                            handler(nav_options[next_ix].value.clone(), window, cx);
                        }
                    }
                });

            if let Some(icon) = option.icon {
                segment = segment.child(
                    svg()
                        .path(icon)
                        .size(px(CONTROL_ICON_SM * scale))
                        .flex_none()
                        .text_color(fg),
                );
            }
            segment = segment.child(
                div()
                    .debug_selector(|| format!("{}-{ix}-label", self.id))
                    .when(!single_row, |el| el.min_w_0())
                    .child(option.label.clone()),
            );
            // Inset focus outline matching Stable (`main.css:1078-1094`, `:focus-visible`):
            // drawn as an overlay on keyboard focus only so mouse clicks stay clean and
            // keyboard focus never shifts the segment's inner content.
            if focused && !item_disabled && window.last_input_was_keyboard() {
                let (ring, inset) = if is_selected && !is_tabs {
                    (theme.raised.on_ink, px(DROP_INDICATOR_HEIGHT))
                } else {
                    (theme.primary, px(0.))
                };
                segment = segment.child(
                    div()
                        .absolute()
                        .inset(inset)
                        .border(px(DROP_INDICATOR_HEIGHT))
                        .border_color(ring)
                        .when(!is_tabs && ix == 0, |el| {
                            el.rounded_l(px((CONTROL_RADIUS - 2.).max(0.)))
                        })
                        .when(!is_tabs && ix + 1 == option_count, |el| {
                            el.rounded_r(px((CONTROL_RADIUS - 2.).max(0.)))
                        }),
                );
            }
            row = row.child(segment);
        }

        row
    }
}

fn segment_label_weight(variant: SegmentedVariant, is_selected: bool) -> FontWeight {
    if variant == SegmentedVariant::Tabs && is_selected {
        FontWeight::SEMIBOLD
    } else {
        FontWeight::MEDIUM
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        Context, Edges, Render, Rgba, ScaledPixels, TestAppContext, VisualTestContext, size,
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Choice {
        Light,
        Dark,
    }

    struct SegmentedHarness {
        selected: Choice,
    }

    impl Render for SegmentedHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let view = cx.entity();
            div().p(px(12.)).w(px(360.)).child(
                SegmentedControl::new(
                    "theme-segmented",
                    "Theme",
                    vec![
                        SegmentOption::new(Choice::Light, "Light").icon("ph:sun"),
                        SegmentOption::new(Choice::Dark, "Dark").icon("ph:moon"),
                    ],
                    self.selected,
                )
                .on_change(move |next, _, cx| {
                    view.update(cx, |this, cx| {
                        this.selected = next;
                        cx.notify();
                    });
                }),
            )
        }
    }

    #[gpui::test]
    fn segmented_control_switches_selection_with_arrow_keys(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let handle = cx.open_window(size(px(400.), px(100.)), |_, _| SegmentedHarness {
            selected: Choice::Light,
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        cx.update(|window, cx| {
            window.focus_next(cx);
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |h, _| h.selected), Choice::Dark);

        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("left");
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |h, _| h.selected), Choice::Light);

        // The left arrow moved keyboard focus and selection back to the first segment.
        for dark in [false, true] {
            cx.update(|window, cx| {
                cx.global_mut::<Settings>().active.dark = dark;
                window.refresh();
                window.draw(cx).clear(cx);
            });
            let bounds = cx.debug_bounds("theme-segmented-0").unwrap();
            cx.update(|window, _| {
                let scale = window.scale_factor();
                let quads = window.painted_quads();
                let fill = quads
                    .iter()
                    .filter(|q| q.bounds == bounds.scale(scale))
                    .find_map(|q| q.background.as_solid())
                    .expect("selected segment fill");
                let ring = quads
                    .iter()
                    .find(|q| {
                        q.bounds.is_contained_within(&bounds.scale(scale))
                            && q.border_widths
                                == Edges::all(ScaledPixels(DROP_INDICATOR_HEIGHT * scale))
                    })
                    .unwrap_or_else(|| {
                        panic!("no inset focus border in {bounds:?}, dark={dark}, quads={quads:?}")
                    });
                assert_eq!(fill, Theme::new(dark).raised.on);
                assert_eq!(ring.border_color.a, 1.);
                let ratio = crate::ui::contrast::ratio(
                    Rgba::from(ring.border_color).into(),
                    Rgba::from(fill).into(),
                );
                assert!(ratio >= 3., "dark={dark}, focus contrast {ratio}:1");
            });
        }
    }

    #[gpui::test]
    fn segmented_control_click_and_proportional_spanish_layout(cx: &mut TestAppContext) {
        use gpui::{Modifiers, point};
        use std::cell::Cell;

        struct ScaleHarness {
            selected: &'static str,
            changes: Rc<Cell<usize>>,
            equal: bool,
        }

        impl Render for ScaleHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let view = cx.entity();
                let changes = self.changes.clone();
                div().p(px(12.)).w(px(460.)).child(
                    SegmentedControl::new(
                        "scale-es",
                        "Tamaño de la interfaz",
                        vec![
                            SegmentOption::new("auto", "Automático"),
                            SegmentOption::new("compact", "Compacto"),
                            SegmentOption::new("default", "Predeterminado"),
                            SegmentOption::new("comfortable", "Cómodo"),
                            SegmentOption::new("large", "Grande"),
                        ],
                        self.selected,
                    )
                    .equal_widths(self.equal)
                    .on_change(move |next, _, cx| {
                        changes.set(changes.get() + 1);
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
            crate::ui::install(cx);
        });
        let changes = Rc::new(Cell::new(0));
        let changes_init = changes.clone();
        let handle = cx.open_window(size(px(500.), px(120.)), move |_, _| ScaleHarness {
            selected: "auto",
            changes: changes_init,
            equal: false,
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Clicking near the right edge hits "Grande" via `on_click` exactly once.
        cx.simulate_click(point(px(430.), px(28.)), Modifiers::default());
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |h, _| h.selected), "large");
        assert_eq!(changes.get(), 1);

        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("space enter");
        assert_eq!(changes.get(), 1);

        // Equal-width mode also renders and switches cleanly.
        view.update(&mut cx, |h, cx| {
            h.equal = true;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_click(point(px(40.), px(28.)), Modifiers::default());
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |h, _| h.selected), "auto");
        assert_eq!(changes.get(), 2);
    }

    #[gpui::test]
    fn segmented_tabs_variant_switches_without_layout_shift(cx: &mut TestAppContext) {
        use gpui::Modifiers;

        assert_eq!(
            segment_label_weight(SegmentedVariant::Tabs, true),
            FontWeight::SEMIBOLD
        );
        assert_eq!(
            segment_label_weight(SegmentedVariant::Tabs, false),
            FontWeight::MEDIUM
        );
        assert_eq!(
            segment_label_weight(SegmentedVariant::Group, true),
            FontWeight::MEDIUM
        );
        assert_eq!(
            segment_label_weight(SegmentedVariant::Group, false),
            FontWeight::MEDIUM
        );

        struct TabHarness {
            tab: &'static str,
            first: &'static str,
            second: &'static str,
            width: f32,
        }

        impl Render for TabHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let view = cx.entity();
                div().p(px(12.)).w(px(self.width)).child(
                    SegmentedControl::new(
                        "scan-tabs",
                        "Settings",
                        vec![
                            SegmentOption::new("document", self.first),
                            SegmentOption::new("page", self.second),
                        ],
                        self.tab,
                    )
                    .tabs()
                    .on_change(move |next, _, cx| {
                        view.update(cx, |this, cx| {
                            this.tab = next;
                            cx.notify();
                        });
                    }),
                )
            }
        }

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let handle = cx.open_window(size(px(340.), px(100.)), |_, _| TabHarness {
            tab: "document",
            first: "Document",
            second: "Page 1",
            width: 300.,
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        for (first, second, width) in [
            ("Document", "Page 1", 300.),
            ("Dokument", "Aktuelle Seite", 240.),
        ] {
            view.update(&mut cx, |h, cx| {
                h.tab = "document";
                h.first = first;
                h.second = second;
                h.width = width;
                cx.notify();
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let tab0 = cx.debug_bounds("scan-tabs-0").unwrap();
            let tab1 = cx.debug_bounds("scan-tabs-1").unwrap();
            cx.simulate_click(tab1.center(), Modifiers::none());
            cx.run_until_parked();
            assert_eq!(view.read_with(&cx, |h, _| h.tab), "page");
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(cx.debug_bounds("scan-tabs-0").unwrap(), tab0);
            assert_eq!(cx.debug_bounds("scan-tabs-1").unwrap(), tab1);
        }
    }
}
