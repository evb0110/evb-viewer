//! The last swatch accepts a custom colour. Numeric fields edit the selection
//! through the same history operation as the adjacent step buttons.
use super::*;
use crate::{
    field::{CancelSearch, CommitSearch, Field},
    shell::settings::normalize_annotation_color,
};
use gpui::Focusable;

#[derive(Clone, Copy)]
enum Property {
    Color,
    Fill,
    Number(Stepper),
}

impl Property {
    fn label(self) -> &'static str {
        match self {
            Self::Color => "annotationProperties.color",
            Self::Fill => "annotations.fillColor",
            Self::Number(stepper) if stepper.percent => "annotations.opacity",
            Self::Number(stepper) => stepper.label,
        }
    }
}

pub(in crate::viewport) struct StyleEntry {
    property: Property,
    field: Entity<Field>,
    invalid: bool,
    _blur: Subscription,
}

impl Viewer {
    pub(in crate::viewport) fn custom_swatch(
        fill: bool,
        current: Option<&str>,
        theme: Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (id, property) = if fill {
            ("style-fill-custom", Property::Fill)
        } else {
            ("style-color-custom", Property::Color)
        };
        let color = current.filter(|c| !SWATCHES.contains(c));
        let rgb = color.and_then(|c| u32::from_str_radix(c.strip_prefix('#')?, 16).ok());
        let initial = current.unwrap_or_default().to_owned();
        let label = cx
            .global::<Settings>()
            .active
            .strings
            .text(property.label());
        div()
            .id(id)
            .role(Role::Button)
            .keyboard_swatch(theme)
            .aria_label(format!("{label} {}", color.unwrap_or("#rrggbb")))
            .aria_selected(color.is_some())
            .size(px(18.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border_2()
            .border_color(if color.is_some() {
                theme.text
            } else {
                theme.border
            })
            .when_some(rgb, |button, rgb| button.bg(gpui::rgb(rgb)))
            .when(rgb.is_none(), |button| button.child("…"))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                viewer.open_style_entry(property, &initial, window, cx)
            }))
            .into_any_element()
    }

    pub(super) fn edit_style_number(
        &mut self,
        stepper: Stepper,
        current: Current<f64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial = if current.mixed {
            String::new()
        } else if stepper.percent {
            (current.value * 100.).round().to_string()
        } else {
            current.value.to_string()
        };
        self.open_style_entry(Property::Number(stepper), &initial, window, cx);
    }

    fn open_style_entry(
        &mut self,
        property: Property,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = cx
            .global::<Settings>()
            .active
            .strings
            .text(property.label())
            .to_owned();
        let field = cx.new(|cx| Field::range(label, cx));
        field.update(cx, |field, cx| {
            field.set_text(initial, window, cx);
            field.select_everything(window, cx);
        });
        let focus = field.focus_handle(cx);
        self.editor.style_entry = Some(StyleEntry {
            property,
            field,
            invalid: false,
            _blur: cx.on_blur(&focus, window, |viewer, _, cx| {
                viewer.editor.style_entry = None;
                cx.notify();
            }),
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    fn finish_style_entry(&mut self, apply: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut entry) = self.editor.style_entry.take() else {
            return;
        };
        if apply && !entry.apply(self, cx) {
            entry.invalid = true;
            entry
                .field
                .update(cx, |field, cx| field.select_everything(window, cx));
            self.editor.style_entry = Some(entry);
        } else {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }
}

impl StyleEntry {
    fn apply(&self, viewer: &mut Viewer, cx: &mut Context<Viewer>) -> bool {
        let text = self.field.read(cx).text().trim();
        match self.property {
            Property::Color | Property::Fill => {
                let color = normalize_annotation_color(text);
                if !color.eq_ignore_ascii_case(text) {
                    return false;
                }
                if matches!(self.property, Property::Color) {
                    viewer.pick_color(&color, cx);
                } else {
                    viewer.pick_fill(Some(&color), cx);
                }
            }
            Property::Number(stepper) => {
                let Some(value) = text.parse::<f64>().ok().filter(|v| v.is_finite()) else {
                    return false;
                };
                let value = if stepper.percent { value / 100. } else { value };
                viewer.restyle(
                    stepper.field,
                    json!(value.clamp(stepper.min, stepper.max)),
                    cx,
                );
            }
        }
        true
    }

    pub(super) fn render(&self, theme: Theme, cx: &mut Context<Viewer>) -> gpui::Div {
        let labels = cx.global::<Settings>().active.strings.clone();
        let label = labels.text(self.property.label()).to_owned();
        let hint = match self.property {
            Property::Number(stepper) if stepper.percent => "0–100".to_owned(),
            Property::Number(stepper) => format!("{}–{}", stepper.min, stepper.max),
            _ => "#rrggbb".to_owned(),
        };
        div()
            .flex()
            .flex_wrap()
            .max_w_full()
            .items_center()
            .gap_2()
            .on_action(
                cx.listener(|v, _: &CommitSearch, window, cx| {
                    v.finish_style_entry(true, window, cx)
                }),
            )
            .on_action(cx.listener(|v, _: &CancelSearch, window, cx| {
                v.finish_style_entry(false, window, cx)
            }))
            .child(label)
            .child(self.field.clone())
            .child(
                div()
                    .text_color(if self.invalid {
                        theme.error
                    } else {
                        theme.muted
                    })
                    .child(hint),
            )
            .children(
                [("common.cancel", false), ("mobile.modeDone", true)].map(|(key, apply)| {
                    let label = labels.text(key).to_owned();
                    div()
                        .id(key)
                        .role(Role::Button)
                        .aria_label(label.clone())
                        .cursor_pointer()
                        .rounded_md()
                        .px_2()
                        .py_1()
                        .when(apply, |button| button.bg(theme.selected))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |v, _: &ClickEvent, window, cx| {
                            v.finish_style_entry(apply, window, cx)
                        }))
                        .child(label)
                }),
            )
    }
}
