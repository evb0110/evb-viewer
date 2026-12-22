//! The last swatch accepts a custom colour via [`ui::ColorPicker`]. Numeric
//! fields edit the selection through the same history operation as the
//! adjacent step buttons.
use super::*;
use crate::field::{CancelSearch, CommitSearch, Field};
use crate::shell::theme::Theme;
use gpui::{ClickEvent, Focusable, MouseButton, Role, div, prelude::*};

#[derive(Clone, Copy)]
pub(in crate::viewport) enum Property {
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

enum NumberTarget {
    LabelDraft(String),
    Selected(Vec<String>),
}

enum EntryControl {
    Color(Entity<ui::ColorPicker>),
    Number {
        field: Entity<Field>,
        target: NumberTarget,
        invalid: bool,
    },
}

pub(in crate::viewport) struct StyleEntry {
    property: Property,
    control: EntryControl,
    _subscriptions: Vec<Subscription>,
}

impl Viewer {
    fn commit_open_style_number(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.editor.style_entry.take() else {
            return;
        };
        if matches!(entry.control, EntryControl::Number { .. }) {
            let _ = entry.apply_number(self, cx);
        }
    }

    pub(in crate::viewport) fn edit_style_number(
        &mut self,
        stepper: Stepper,
        current: Current<f64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_open_style_number(cx);
        let target = if let Some(draft) = self.editor.label_draft() {
            NumberTarget::LabelDraft(draft.id().to_owned())
        } else {
            NumberTarget::Selected(self.editor.selected.clone())
        };
        let initial = if current.mixed {
            String::new()
        } else if stepper.percent {
            (current.value * 100.).round().to_string()
        } else {
            current.value.to_string()
        };
        let label = cx
            .global::<Settings>()
            .active
            .strings
            .text(Property::Number(stepper).label())
            .to_owned();
        let field = cx.new(|cx| Field::range(label, cx));
        field.update(cx, |field, cx| {
            field.set_text(&initial, window, cx);
            field.select_everything(window, cx);
        });
        let focus = field.focus_handle(cx);
        let blur = cx.on_blur(&focus, window, |viewer, _, cx| {
            viewer.commit_open_style_number(cx);
            cx.notify();
        });
        self.editor.style_entry = Some(StyleEntry {
            property: Property::Number(stepper),
            control: EntryControl::Number {
                field,
                target,
                invalid: false,
            },
            _subscriptions: vec![blur],
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(in crate::viewport) fn open_style_color(
        &mut self,
        property: Property,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_open_style_number(cx);
        let picker = ui::ColorPicker::new((!initial.is_empty()).then_some(initial), window, cx);
        let container_focus = picker.focus_handle(cx);
        let focus_out = cx.on_focus_out(&container_focus, window, |viewer, _, _, cx| {
            viewer.editor.style_entry = None;
            cx.notify();
        });
        let committed = cx.subscribe_in(
            &picker,
            window,
            move |viewer, _, ui::ColorCommitted(color), window, cx| {
                viewer.editor.style_entry = None;
                if matches!(property, Property::Color) {
                    viewer.pick_color(color, cx);
                } else {
                    viewer.pick_fill(Some(color), cx);
                }
                let target = viewer.focus_handle(cx);
                window.focus(&target, cx);
                cx.notify();
            },
        );
        let changed = cx.subscribe(&picker, |_, _, _: &ui::ColorChanged, cx| {
            cx.notify();
        });
        let cancelled = cx.subscribe_in(
            &picker,
            window,
            |viewer, _, _: &ui::ColorCancelled, window, cx| {
                viewer.editor.style_entry = None;
                let target = viewer.focus_handle(cx);
                window.focus(&target, cx);
                cx.notify();
            },
        );
        picker.update(cx, |p, cx| p.focus_hex_input(window, cx));
        self.editor.style_entry = Some(StyleEntry {
            property,
            control: EntryControl::Color(picker),
            _subscriptions: vec![focus_out, changed, committed, cancelled],
        });
        cx.notify();
    }

    fn finish_style_entry(&mut self, apply: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut entry) = self.editor.style_entry.take() else {
            return;
        };
        if apply && !entry.apply_number(self, cx) {
            if let EntryControl::Number { field, invalid, .. } = &mut entry.control {
                *invalid = true;
                field.update(cx, |field, cx| field.select_everything(window, cx));
            }
            self.editor.style_entry = Some(entry);
        } else {
            let target = self.focus_handle(cx);
            window.focus(&target, cx);
        }
        cx.notify();
    }
}

impl StyleEntry {
    fn apply_number(&self, viewer: &mut Viewer, cx: &mut Context<Viewer>) -> bool {
        let (Property::Number(stepper), EntryControl::Number { field, target, .. }) =
            (self.property, &self.control)
        else {
            return true;
        };
        let text = field.read(cx).text().trim();
        let Some(value) = text.parse::<f64>().ok().filter(|v| v.is_finite()) else {
            return false;
        };
        let value = if stepper.percent { value / 100. } else { value };
        let clamped = json!(value.clamp(stepper.min, stepper.max));
        match target {
            NumberTarget::LabelDraft(id) => {
                if viewer
                    .editor
                    .label_draft()
                    .is_some_and(|draft| draft.id() == id)
                {
                    viewer.restyle_label(stepper.field, clamped, cx);
                }
            }
            NumberTarget::Selected(ids) => {
                viewer.restyle_ids(ids, stepper.field, clamped, cx);
            }
        }
        true
    }

    pub(in crate::viewport) fn render(&self, theme: Theme, cx: &mut Context<Viewer>) -> gpui::Div {
        let labels = cx.global::<Settings>().active.strings.clone();
        let label = labels.text(self.property.label()).to_owned();
        match &self.control {
            EntryControl::Color(picker) => div().child(ui::color_picker(
                picker,
                ui::ColorPickerLabels {
                    label: label.into(),
                    apply: labels.text("mobile.modeDone").to_owned().into(),
                    cancel: labels.text("common.cancel").to_owned().into(),
                },
                cx,
            )),
            EntryControl::Number { field, invalid, .. } => {
                let hint = match self.property {
                    Property::Number(stepper) if stepper.percent => "0–100".to_owned(),
                    Property::Number(stepper) => format!("{}–{}", stepper.min, stepper.max),
                    _ => String::new(),
                };
                div()
                    .flex()
                    .flex_wrap()
                    .max_w_full()
                    .items_center()
                    .gap_2()
                    .on_action(cx.listener(|v, _: &CommitSearch, window, cx| {
                        v.finish_style_entry(true, window, cx)
                    }))
                    .on_action(cx.listener(|v, _: &CancelSearch, window, cx| {
                        v.finish_style_entry(false, window, cx)
                    }))
                    .child(label)
                    .child(field.clone())
                    .child(
                        div()
                            .text_color(if *invalid { theme.error } else { theme.muted })
                            .child(hint),
                    )
                    .children([("common.cancel", false), ("mobile.modeDone", true)].map(
                        |(key, apply)| {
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
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default()
                                })
                                .on_click(cx.listener(move |v, _: &ClickEvent, window, cx| {
                                    v.finish_style_entry(apply, window, cx)
                                }))
                                .child(label)
                        },
                    ))
            }
        }
    }
}
