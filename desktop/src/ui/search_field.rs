//! Search and icon-equipped text inputs: Stable's `AppSearchInput` / `AppInput`
//! built on Next's native [`Field`] (no `gpui_component::input`, keeping
//! `gdiplus.dll` out of the Windows executable).
//!
//! - Use [`SearchField`] + [`search_field`] when you want an owned search input
//!   with leading `ph:magnifying-glass`, dimmed placeholder, clear (`ph:x`)
//!   button, and [`SearchChanged`] / [`SearchCleared`] events.
//! - Use [`text_field`] when you already own an `Entity<Field>` (e.g.
//!   `Field::range(...).with_inline_style()` or an author-name field) and want
//!   the same 32 px bordered frame, optional leading icon, placeholder, and
//!   focus ring while keeping direct `Field` ownership.
use super::{
    Access,
    tokens::{
        COMPACT_TOUCH_TARGET, CONTROL_HEIGHT_SM, CONTROL_HEIGHT_XS, CONTROL_ICON_SM,
        CONTROL_LINE_HEIGHT_SM, CONTROL_LINE_HEIGHT_XS, CONTROL_RADIUS, FOCUS_RING_WIDTH,
        FONT_SIZE_BASE, FONT_SIZE_SM, FONT_SIZE_XS, OPACITY_DISABLED, SPACE_3XL, SPACE_3XS,
        SPACE_6XL, SPACE_SM, TEXT_SIZE_BODY_SM,
    },
    tooltip::TooltipExt as _,
};
use crate::ui::ControlStates as _;
use crate::{
    field::Field,
    shell::{settings::Settings, theme::Theme},
};
use gpui::{
    AnyElement, App, AppContext as _, BoxShadow, Context, ElementId, Entity, EventEmitter,
    FocusHandle, Focusable, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels,
    RenderOnce, Role, SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div,
    point, prelude::FluentBuilder, px, svg,
};
use std::rc::Rc;

/// Emitted whenever the text inside [`SearchField`] changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchChanged(pub String);

/// Emitted when the user activates the trailing clear (`×`) button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchCleared;

/// Owned search input built on Next's native [`Field`].
pub struct SearchField {
    field: Entity<Field>,
    last_text: String,
    _observe: Subscription,
}

impl EventEmitter<SearchChanged> for SearchField {}
impl EventEmitter<SearchCleared> for SearchField {}

impl Focusable for SearchField {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl SearchField {
    pub fn new(initial: &str, label: impl Into<String>, cx: &mut App) -> Entity<Self> {
        let label = label.into();
        let initial = initial.to_owned();
        cx.new(|cx| {
            let field = cx.new(|cx| Field::inline_search(&initial, label, cx));
            Self::attach(field, cx)
        })
    }

    /// Wraps an existing `Entity<Field>` (preferably built with
    /// [`Field::with_inline_style`]) so callers that keep direct `Field`
    /// ownership can still subscribe to [`SearchChanged`] / [`SearchCleared`].
    pub fn from_field(field: Entity<Field>, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self::attach(field, cx))
    }

    fn attach(field: Entity<Field>, cx: &mut Context<Self>) -> Self {
        let last_text = field.read(cx).text().to_owned();
        let observe = cx.observe(&field, |this, field, cx| {
            let next = field.read(cx).settled().to_owned();
            if next != this.last_text {
                this.last_text = next.clone();
                cx.emit(SearchChanged(next));
            }
            cx.notify();
        });
        Self {
            field,
            last_text,
            _observe: observe,
        }
    }

    pub fn field(&self) -> &Entity<Field> {
        &self.field
    }

    pub fn text<'a>(&self, cx: &'a App) -> &'a str {
        self.field.read(cx).settled()
    }

    pub fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.last_text = text.to_owned();
        self.field
            .update(cx, |field, cx| field.set_text(text, window, cx));
        cx.notify();
    }

    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_text = !self.field.read(cx).text().is_empty();
        self.last_text.clear();
        self.field.update(cx, |field, cx| {
            field.clear_text(cx);
        });
        window.focus(&self.field.focus_handle(cx), cx);
        if had_text {
            cx.emit(SearchChanged(String::new()));
            cx.emit(SearchCleared);
        }
        cx.notify();
    }
}

/// Focuses a field from the frame around it. A focusable parent takes the
/// focus of every press that is not prevented, so without that the field
/// would lose it again at once.
pub fn focus_on_press(field: &gpui::FocusHandle, window: &mut Window, cx: &mut App) {
    window.focus(field, cx);
    window.prevent_default();
}

/// Renders a [`SearchField`] with Stable's magnifier icon, placeholder, and
/// trailing clear button when non-empty.
pub fn search_field(
    search: &Entity<SearchField>,
    id: impl Into<ElementId>,
    placeholder: impl Into<SharedString>,
    clear_label: impl Into<SharedString>,
    cx: &App,
) -> FieldFrame {
    let clear_entity = search.clone();
    FieldFrame {
        id: id.into(),
        field: search.read(cx).field.clone(),
        placeholder: placeholder.into(),
        icon: Some("ph:magnifying-glass"),
        icon_size: CONTROL_ICON_SM,
        clear_label: Some(clear_label.into()),
        on_clear: Some(Rc::new(move |window, cx| {
            clear_entity.update(cx, |s, cx| s.clear(window, cx));
        })),
        trailing: Vec::new(),
        width: None,
        access: Access::Edit,
        invalid: false,
        height: CONTROL_HEIGHT_SM,
        touch: false,
        neutral: false,
    }
}

/// Renders a caller-owned inline [`Field`] (`Field::range(...).with_inline_style()`,
/// author input, etc.) inside Stable's 32 px `AppInput` frame with dimmed
/// placeholder and optional leading icon.
pub fn text_field(
    field: &Entity<Field>,
    id: impl Into<ElementId>,
    placeholder: impl Into<SharedString>,
    _cx: &App,
) -> FieldFrame {
    FieldFrame {
        id: id.into(),
        field: field.clone(),
        placeholder: placeholder.into(),
        icon: None,
        icon_size: CONTROL_ICON_SM,
        clear_label: None,
        on_clear: None,
        trailing: Vec::new(),
        width: None,
        access: Access::Edit,
        invalid: false,
        height: CONTROL_HEIGHT_SM,
        touch: false,
        neutral: false,
    }
}

type ClearHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Framed 32 px single-line input returned by [`search_field`] and [`text_field`].
#[derive(IntoElement)]
pub struct FieldFrame {
    id: ElementId,
    field: Entity<Field>,
    placeholder: SharedString,
    icon: Option<&'static str>,
    icon_size: f32,
    clear_label: Option<SharedString>,
    on_clear: Option<ClearHandler>,
    trailing: Vec<AnyElement>,
    width: Option<Pixels>,
    access: Access,
    invalid: bool,
    height: f32,
    touch: bool,
    neutral: bool,
}

impl FieldFrame {
    /// Stable's compact search box: touch height and body text.
    pub fn touch(mut self, touch: bool) -> Self {
        self.touch = touch;
        if touch {
            self.height = COMPACT_TOUCH_TARGET;
        }
        self
    }

    /// Stable's `size="xs"` input, for dense sidebar forms.
    pub fn compact(mut self) -> Self {
        self.height = CONTROL_HEIGHT_XS;
        self
    }

    /// Stable's neutral, 28 px Recent search input.
    pub fn neutral_small(mut self) -> Self {
        self.height = 28.0;
        self.neutral = true;
        self
    }

    /// Stable's `size="sm"` input, for rows of a settings form.
    pub fn small(mut self) -> Self {
        self.height = 28.0;
        self
    }

    /// Sets or removes the leading Phosphor icon (e.g. `Some("ph:user")` or `None`).
    pub fn icon(mut self, icon: Option<&'static str>) -> Self {
        self.icon = icon;
        self
    }

    pub fn icon_size(mut self, size: f32) -> Self {
        self.icon_size = size;
        self
    }

    /// Sets an explicit outer width (defaults to `w_full()`).
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }

    /// Whether the reader may change the text. It reaches the editor itself: a read-only field
    /// is grey, and its text can still be selected and copied. A field its owner switched off
    /// (`Field::set_disabled`) is grey by itself.
    pub fn access(mut self, access: Access) -> Self {
        self.access = access;
        self
    }

    /// Adds a trailing clear (`ph:x`) button with localized `label` and `on_clear`
    /// callback (shown whenever the underlying `Field` is non-empty and enabled).
    pub fn clear_button(
        mut self,
        label: impl Into<SharedString>,
        on_clear: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.clear_label = Some(label.into());
        self.on_clear = Some(Rc::new(on_clear));
        self
    }

    /// Draws the frame and focus ring in the error tone.
    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    /// Appends an inline trailing control (e.g. search previous/next carets)
    /// rendered inside the right end of the input frame immediately before the
    /// Clear (`×`) button, matching Stable's `AppSearchInput` `#actions` slot.
    pub fn trailing(mut self, element: impl IntoElement) -> Self {
        self.trailing.push(element.into_any_element());
        self
    }
}

impl RenderOnce for FieldFrame {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (dark, scale) = cx
            .try_global::<Settings>()
            .map_or((false, 1.0), |settings| {
                (settings.active.dark, settings.active.scale())
            });
        let theme = Theme::new(dark);
        let (text_size, line_height) = if self.height <= CONTROL_HEIGHT_XS {
            (FONT_SIZE_XS, CONTROL_LINE_HEIGHT_XS)
        } else if self.height < CONTROL_HEIGHT_SM {
            (TEXT_SIZE_BODY_SM, CONTROL_LINE_HEIGHT_SM)
        } else {
            (FONT_SIZE_SM, CONTROL_LINE_HEIGHT_SM)
        };
        let (is_empty, needs_layout) = {
            let read = self.field.read(cx);
            (
                read.text().is_empty() && !read.is_composing(),
                read.is_bare()
                    && read.needs_inline_text_layout(text_size * scale, line_height * scale),
            )
        };
        if needs_layout {
            self.field.update(cx, |field, cx| {
                field.set_inline_text_layout(text_size * scale, line_height * scale, cx);
            });
        }
        let read_only = self.access == Access::ReadOnly;
        if self.field.read(cx).is_read_only() != read_only {
            self.field
                .update(cx, |field, cx| field.set_read_only(read_only, cx));
        }
        let focus_handle = self.field.focus_handle(cx);
        let focused = focus_handle.is_focused(window);
        let focus_ink = if self.invalid {
            theme.error
        } else if self.neutral {
            let palette = crate::ui::contrast::palette(dark);
            gpui::rgba(palette.border_inverted).into()
        } else {
            theme.primary
        };
        let disabled = self.field.read(cx).is_disabled();
        let grey = disabled || read_only;
        let show_clear = !is_empty && !grey && self.clear_label.is_some();

        let focus_on_click = focus_handle.clone();
        let frame_id = self.id.to_string();
        let mut frame = div()
            .id(self.id.clone())
            .debug_selector(move || frame_id.clone())
            .flex()
            .items_center()
            .gap(px(SPACE_3XL * scale))
            .h(px(self.height * scale))
            .px(px(SPACE_6XL * scale))
            .rounded(px(CONTROL_RADIUS))
            .bg(theme.chrome)
            .border_1()
            .border_color(if self.invalid {
                theme.error
            } else if focused && !disabled {
                focus_ink
            } else {
                theme.strong_border
            })
            .when(focused && !disabled, |el| {
                el.shadow(vec![BoxShadow {
                    color: focus_ink.opacity(0.25),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(FOCUS_RING_WIDTH),
                    inset: false,
                }])
            })
            .when_some(self.width, |el, w| el.w(w))
            .when(self.width.is_none(), |el| el.w_full())
            .when(grey, |el| el.opacity(OPACITY_DISABLED))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if !disabled {
                    focus_on_press(&focus_on_click, window, cx);
                }
            });

        if let Some(icon) = self.icon {
            frame = frame.child(
                svg()
                    .path(icon)
                    .size(px(self.icon_size * scale))
                    .flex_none()
                    .text_color(theme.dimmed),
            );
        }

        let area_id = format!("{}-input-area", self.id);
        let placeholder_id = format!("{}-placeholder", self.id);
        let input_area = div()
            .debug_selector(move || area_id.clone())
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .when(is_empty && !self.placeholder.is_empty(), |el| {
                el.child(
                    div()
                        .debug_selector(move || placeholder_id.clone())
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .text_size(px(if self.touch {
                            FONT_SIZE_BASE
                        } else {
                            text_size
                        } * scale))
                        .text_color(theme.dimmed)
                        .whitespace_nowrap()
                        .child(self.placeholder.clone()),
                )
            })
            .child(self.field.clone());
        #[cfg(target_os = "linux")]
        let input_area = {
            let paste_field = self.field.clone();
            input_area.on_mouse_down(MouseButton::Middle, move |event, window, cx| {
                if !grey {
                    window.prevent_default();
                    cx.stop_propagation();
                    paste_field.update(cx, |field, cx| {
                        field.paste_primary_at(event.position, window, cx);
                    });
                }
            })
        };

        frame = frame.child(input_area);

        let has_trailing = !self.trailing.is_empty();
        if has_trailing || (show_clear && self.clear_label.is_some()) {
            let mut cluster = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(SPACE_3XS))
                .children(self.trailing);
            if show_clear && let Some(clear_label) = self.clear_label {
                let clear_id = format!("{}-clear", self.id);
                let field_for_clear = self.field.clone();
                let on_clear = self.on_clear;
                let focus_after_clear = focus_handle;
                cluster = cluster.child(
                    div()
                        .id((self.id, "clear"))
                        .debug_selector(move || clear_id.clone())
                        .role(Role::Button)
                        .aria_label(clear_label.clone())
                        .app_tooltip(clear_label, "")
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(CONTROL_HEIGHT_XS * scale))
                        .flex_none()
                        .rounded(px(SPACE_SM))
                        .control_states(theme.raised, false)
                        .child(
                            svg()
                                .path("ph:x")
                                .size(px(14. * scale))
                                .text_color(theme.dimmed),
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            // Prevent the parent FieldFrame from stealing the mouse-down
                            // before `on_click` completes; `on_click` owns the action so
                            // AT-SPI / UIA / AX expose Press/Invoke without double firing.
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            if let Some(handler) = &on_clear {
                                handler(window, cx);
                            } else {
                                field_for_clear.update(cx, |f, cx| f.clear_text(cx));
                                window.focus(&focus_after_clear, cx);
                            }
                        }),
                );
            }
            frame = frame.child(cluster);
        }

        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Render, TestAppContext, VisualTestContext, size};
    use std::cell::RefCell;

    struct SearchHarness {
        search: Entity<SearchField>,
        plain: Entity<Field>,
        changes: Rc<RefCell<Vec<String>>>,
        clears: Rc<RefCell<usize>>,
        parent: gpui::FocusHandle,
    }

    impl Render for SearchHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .track_focus(&self.parent)
                .flex()
                .flex_col()
                .gap(px(8.))
                .p(px(12.))
                .w(px(340.))
                .child(search_field(
                    &self.search,
                    "settings-search",
                    "Search settings",
                    "Clear search",
                    cx,
                ))
                .child(text_field(&self.plain, "print-range", "e.g. 1-3, 5", cx).width(px(288.)))
        }
    }

    #[gpui::test]
    fn search_field_updates_and_clears_and_plain_text_field_renders(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::field::install(cx);
            crate::ui::install(cx);
        });
        let changes = Rc::new(RefCell::new(Vec::new()));
        let clears = Rc::new(RefCell::new(0usize));
        let changes_sub = changes.clone();
        let clears_sub = clears.clone();
        let (search, plain) = cx.update(|cx| {
            let search = SearchField::new("", "Search settings", cx);
            cx.subscribe(&search, move |_, SearchChanged(text), _| {
                changes_sub.borrow_mut().push(text.clone());
            })
            .detach();
            cx.subscribe(&search, move |_, _: &SearchCleared, _| {
                *clears_sub.borrow_mut() += 1;
            })
            .detach();
            let plain = cx.new(|cx| Field::range("Pages".into(), cx).with_inline_style());
            (search, plain)
        });
        let search_view = search.clone();
        let plain_view = plain.clone();
        let handle = cx.open_window(size(px(380.), px(160.)), move |window, cx| {
            window.focus(&search_view.focus_handle(cx), cx);
            SearchHarness {
                search: search_view,
                plain: plain_view,
                changes,
                clears,
                parent: cx.focus_handle(),
            }
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Type into the focused SearchField.
        cx.simulate_input("theme");
        cx.run_until_parked();
        assert_eq!(
            search.read_with(&cx, |s, cx| s.text(cx).to_owned()),
            "theme"
        );
        // A list is not filtered by what the input method has not finished.
        cx.update(|window, cx| {
            use gpui::EntityInputHandler as _;
            let field = search.read(cx).field().clone();
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                assert_eq!(field.text(), "themeni");
            });
            assert_eq!(search.read(cx).text(cx), "theme");
            field.update(cx, |field, cx| {
                field.replace_text_in_range(None, "", window, cx)
            });
        });

        // Clear restores empty text and emits SearchCleared.
        cx.update(|window, cx| {
            search.update(cx, |s, cx| s.clear(window, cx));
        });
        cx.run_until_parked();
        assert_eq!(search.read_with(&cx, |s, cx| s.text(cx).to_owned()), "");
        let (seen_changes, seen_clears) = handle
            .entity(&cx)
            .unwrap()
            .read_with(&cx, |h, _| (h.changes.borrow().clone(), *h.clears.borrow()));
        assert_eq!(seen_changes.last().map(String::as_str), Some(""));
        assert_eq!(seen_clears, 1);

        // A press on the edge of a frame focuses its field, also inside a
        // focusable parent. Plain inline Field::range keeps its own text.
        let frame = cx.debug_bounds("print-range").unwrap();
        cx.simulate_click(
            frame.origin + point(px(3.), px(3.)),
            gpui::Modifiers::default(),
        );
        cx.run_until_parked();
        cx.simulate_input("1-3");
        cx.run_until_parked();
        assert_eq!(plain.read_with(&cx, |f, _| f.text().to_owned()), "1-3");
    }

    #[gpui::test]
    fn single_line_fields_never_clip_descenders_or_umlauts_across_scales(cx: &mut TestAppContext) {
        use crate::ui::{NumberField, NumberFieldConfig, number_field};

        struct ClipHarness {
            search: Entity<SearchField>,
            normal: Entity<Field>,
            compact: Entity<Field>,
            num_normal: Entity<NumberField>,
            num_compact: Entity<NumberField>,
        }

        impl Render for ClipHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(12.))
                    .w(px(360.))
                    .child(search_field(
                        &self.search,
                        "clip-search",
                        "e.g. 1-3, 7, 10-12 ÄÖÜgjpqy",
                        "Clear",
                        cx,
                    ))
                    .child(text_field(
                        &self.normal,
                        "clip-normal",
                        "e.g. 1-3, 7, 10-12 ÄÖÜgjpqy",
                        cx,
                    ))
                    .child(
                        text_field(
                            &self.compact,
                            "clip-compact",
                            "e.g. 1-3, 7, 10-12 ÄÖÜgjpqy",
                            cx,
                        )
                        .compact(),
                    )
                    .child(number_field(
                        &self.num_normal,
                        "clip-num-normal",
                        "DPI",
                        "Decrease",
                        "Increase",
                        cx,
                    ))
                    .child(
                        number_field(
                            &self.num_compact,
                            "clip-num-compact",
                            "Margin",
                            "Decrease",
                            "Increase",
                            cx,
                        )
                        .compact(),
                    )
            }
        }

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::field::install(cx);
            crate::ui::install(cx);
        });
        let (search, normal, compact, num_normal, num_compact) = cx.update(|cx| {
            let search = SearchField::new("", "Search", cx);
            let normal = cx.new(|cx| Field::range("Range".into(), cx).with_inline_style());
            let compact = cx.new(|cx| Field::range("Compact".into(), cx).with_inline_style());
            let num_normal = NumberField::new(
                NumberFieldConfig {
                    min: Some(0.0),
                    max: Some(9999.0),
                    step: 1.0,
                    precision: Some(0),
                    allow_empty: false,
                },
                Some(300.0),
                "DPI",
                cx,
            );
            let num_compact = NumberField::new(
                NumberFieldConfig {
                    min: Some(0.0),
                    max: Some(9999.0),
                    step: 1.0,
                    precision: Some(0),
                    allow_empty: false,
                },
                Some(12.0),
                "Margin",
                cx,
            );
            (search, normal, compact, num_normal, num_compact)
        });
        let harness = ClipHarness {
            search: search.clone(),
            normal: normal.clone(),
            compact: compact.clone(),
            num_normal: num_normal.clone(),
            num_compact: num_compact.clone(),
        };
        let handle = cx.open_window(size(px(420.), px(360.)), move |_, _| harness);
        let mut cx = VisualTestContext::from_window(handle.into(), cx);

        let sample = "ÄÖÜgjpqy e.g. 1-3, 7, 10-12";
        for &scale in &[1.0_f32, 1.25_f32, 1.5_f32] {
            // 1. Check empty placeholder clip bounds cover the full inner height inside borders.
            cx.update(|window, cx| {
                cx.global_mut::<Settings>()
                    .active
                    .set_scale_override_for_test(Some(scale));
                search.update(cx, |s, cx| s.clear(window, cx));
                normal.update(cx, |f, cx| f.sync_text("", false, Some(window), cx));
                compact.update(cx, |f, cx| f.sync_text("", false, Some(window), cx));
                window.refresh();
                window.draw(cx).clear(cx);
                // Second draw after layout sync settles field metrics at the new scale.
                window.draw(cx).clear(cx);
            });
            for (id, area_id, placeholder_id) in [
                (
                    "clip-search",
                    "clip-search-input-area",
                    "clip-search-placeholder",
                ),
                (
                    "clip-normal",
                    "clip-normal-input-area",
                    "clip-normal-placeholder",
                ),
                (
                    "clip-compact",
                    "clip-compact-input-area",
                    "clip-compact-placeholder",
                ),
            ] {
                let frame = cx.debug_bounds(id).unwrap();
                let area = cx.debug_bounds(area_id).unwrap();
                let placeholder = cx.debug_bounds(placeholder_id).unwrap();
                let inner_h = frame.size.height - px(2.0);
                assert!(
                    (f32::from(area.size.height) - f32::from(inner_h)).abs() <= 0.5,
                    "{id} at {scale}x: input_area height ({:?}) must match full inner height ({inner_h:?})",
                    area.size.height
                );
                assert!(
                    (f32::from(placeholder.size.height) - f32::from(inner_h)).abs() <= 0.5,
                    "{id} at {scale}x: placeholder height ({:?}) must match full inner height ({inner_h:?})",
                    placeholder.size.height
                );
            }

            // 2. Populate descenders ("gjpqy") and German uppercase umlauts ("ÄÖÜ")
            //    and verify real host-shaper ascent + descent sit strictly inside the
            //    full-height clip box while keeping horizontal clipping and centered y.
            cx.update(|window, cx| {
                search.update(cx, |s, cx| {
                    s.field()
                        .update(cx, |f, cx| f.sync_text(sample, false, Some(window), cx));
                });
                normal.update(cx, |f, cx| f.sync_text(sample, false, Some(window), cx));
                compact.update(cx, |f, cx| f.sync_text(sample, false, Some(window), cx));
                num_normal.update(cx, |n, cx| {
                    n.field()
                        .update(cx, |f, cx| f.sync_text(sample, false, Some(window), cx));
                });
                num_compact.update(cx, |n, cx| {
                    n.field()
                        .update(cx, |f, cx| f.sync_text(sample, false, Some(window), cx));
                });
                window.refresh();
                window.draw(cx).clear(cx);
                window.draw(cx).clear(cx);
            });

            let fields: [(&'static str, &'static str, Entity<Field>); 5] = [
                (
                    "clip-search",
                    "clip-search-input-area",
                    search.read_with(&cx, |s, _| s.field().clone()),
                ),
                ("clip-normal", "clip-normal-input-area", normal.clone()),
                ("clip-compact", "clip-compact-input-area", compact.clone()),
                (
                    "clip-num-normal",
                    "clip-num-normal-input-area",
                    num_normal.read_with(&cx, |n, _| n.field().clone()),
                ),
                (
                    "clip-num-compact",
                    "clip-num-compact-input-area",
                    num_compact.read_with(&cx, |n, _| n.field().clone()),
                ),
            ];
            for (id, area_id, field_entity) in fields {
                let frame = cx.debug_bounds(id).unwrap();
                let area = cx.debug_bounds(area_id).unwrap();
                let inner_h = frame.size.height - px(2.0);
                assert!(
                    (f32::from(area.size.height) - f32::from(inner_h)).abs() <= 0.5,
                    "{id} at {scale}x: clip height {:?} != full inner height {inner_h:?}",
                    area.size.height
                );
                assert!(
                    area.size.width < frame.size.width,
                    "{id} at {scale}x: horizontal clip must stay inside frame padding ({area:?} vs {frame:?})"
                );
                let (line_top, line_bottom, glyph_top, glyph_bottom) = field_entity
                    .read_with(&cx, |f, _| f.painted_glyph_vertical_span())
                    .expect("painted glyph metrics");
                assert!(
                    area.top() <= glyph_top + px(0.25) && area.bottom() >= glyph_bottom - px(0.25),
                    "{id} at {scale}x: glyphs [{glyph_top:?}, {glyph_bottom:?}] clipped by [{:?}, {:?}]",
                    area.top(),
                    area.bottom()
                );
                let line_mid = (f32::from(line_top) + f32::from(line_bottom)) * 0.5;
                let frame_mid = (f32::from(frame.top()) + f32::from(frame.bottom())) * 0.5;
                assert!(
                    (line_mid - frame_mid).abs() <= 0.75,
                    "{id} at {scale}x: text center {line_mid:.2} drifted from frame center {frame_mid:.2}"
                );
            }
        }

        cx.update(|_, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(None);
        });
    }
}
