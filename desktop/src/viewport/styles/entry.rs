//! Inline numeric style fields (`ui::NumberField`) and floating colour picker
//! popovers (`ui::Popover` + `ui::ColorPicker`) for the Annotations style
//! inspector (`PdfAnnotationStyleEditor.vue`).
//!
//! Neither numeric editing nor colour picking ever replaces the inspector:
//! numeric values edit in place in their own row, and custom/fill colours open
//! inside an anchored popover beside their swatch or fill well.
use super::*;
use gpui::{AnyElement, Focusable, div, prelude::*, px};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::viewport) enum Property {
    Color,
    Fill,
}

impl Property {
    fn label(self) -> &'static str {
        match self {
            Self::Color => "annotationProperties.color",
            Self::Fill => "annotations.fillColor",
        }
    }
}

#[derive(Clone)]
enum NumberTarget {
    LabelDraft(String),
    Selected(Vec<String>),
}

/// Owned inline numeric field for a selected annotation property (`fontSize`,
/// `strokeWidth`, or `opacity`). Kept across frames so focus, caret, and
/// selection persist in place without replacing the inspector.
pub(in crate::viewport) struct StyleNumberField {
    pub(super) field: &'static str,
    stepper: Stepper,
    pub(super) entity: Entity<ui::NumberField>,
    target: Option<NumberTarget>,
    _subscriptions: [Subscription; 3],
}

/// Active colour picker mounted inside its anchored `ui::Popover`.
pub(in crate::viewport) struct StyleEntry {
    property: Property,
    picker: Entity<ui::ColorPicker>,
    _subscriptions: Vec<Subscription>,
}

fn number_config_for(stepper: Stepper) -> ui::NumberFieldConfig {
    if stepper.percent {
        ui::NumberFieldConfig::range(0.0, 100.0, 5.0)
            .precision(0)
            .allow_empty(true)
    } else {
        ui::NumberFieldConfig::range(stepper.min, stepper.max, 0.5)
            .precision(2)
            .allow_empty(true)
    }
}

fn display_value_for(stepper: Stepper, current: Current<f64>) -> Option<f64> {
    if current.mixed {
        None
    } else if stepper.percent {
        Some((current.value * 100.0).round())
    } else {
        Some((current.value * 100.0).round() / 100.0)
    }
}

impl Viewer {
    /// Whether the user is actively editing a style number field or colour
    /// picker popover so blurring an inline text-box draft does not close it.
    pub(in crate::viewport) fn is_style_editing(&self, window: &Window, cx: &gpui::App) -> bool {
        self.editor.style_entry.is_some()
            || self
                .editor
                .style_numbers
                .iter()
                .any(|entry| entry.entity.focus_handle(cx).is_focused(window))
    }

    pub(in crate::viewport) fn ensure_style_popover(
        &mut self,
        property: Property,
        cx: &mut Context<Self>,
    ) -> Entity<ui::Popover> {
        let slot = match property {
            Property::Color => &mut self.editor.color_popover,
            Property::Fill => &mut self.editor.fill_popover,
        };
        slot.get_or_insert_with(|| ui::Popover::new(cx)).clone()
    }

    /// Returns the persistent inline `ui::NumberField` for `stepper`, syncing
    /// its config and displayed value from `current` whenever it is not focused.
    pub(in crate::viewport) fn style_number_field(
        &mut self,
        stepper: Stepper,
        current: Current<f64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ui::NumberField> {
        let config = number_config_for(stepper);
        let displayed = display_value_for(stepper, current);
        if let Some(existing) = self
            .editor
            .style_numbers
            .iter()
            .find(|entry| entry.field == stepper.field)
        {
            let entity = existing.entity.clone();
            if entity.read(cx).config() != config {
                entity.update(cx, |n, cx| n.set_config(config, Some(window), cx));
            }
            if existing.target.is_none()
                && !entity.focus_handle(cx).is_focused(window)
                && entity.read(cx).value() != displayed
            {
                entity.update(cx, |n, cx| n.set_value(displayed, Some(window), cx));
            }
            return entity;
        }

        let label = cx
            .global::<Settings>()
            .active
            .strings
            .text(stepper.label)
            .to_owned();
        let entity = ui::NumberField::new(config, displayed, label, cx);
        let focus_handle = entity.focus_handle(cx);
        let field_entity = entity.read(cx).field().clone();
        let on_focus = cx.on_focus(&focus_handle, window, move |viewer, window, cx| {
            let target = if let Some(draft) = viewer.editor.label_draft() {
                NumberTarget::LabelDraft(draft.id().to_owned())
            } else {
                NumberTarget::Selected(viewer.editor.selected.clone())
            };
            if let Some(entry) = viewer
                .editor
                .style_numbers
                .iter_mut()
                .find(|entry| entry.field == stepper.field)
            {
                entry.target = Some(target);
            }
            let field = field_entity.clone();
            cx.defer_in(window, move |_, window, cx| {
                if field.focus_handle(cx).is_focused(window) {
                    field.update(cx, |f, cx| f.select_everything(window, cx));
                }
            });
        });
        let committed = cx.subscribe_in(
            &entity,
            window,
            move |viewer, _, ui::NumberCommitted(value), _, cx| {
                viewer.apply_style_number(stepper, *value, cx);
            },
        );
        // The inspector can disappear on the same click that blurs its input.
        // Commit before a render can remove the field and its subscription.
        let on_blur = cx.on_blur(&focus_handle, window, {
            let entity = entity.clone();
            move |viewer, window, cx| {
                if let Some(value) = entity.update(cx, |field, cx| field.commit_value(cx)) {
                    viewer.apply_style_number(stepper, value, cx);
                }
                cx.defer_in(window, move |viewer, _, cx| {
                    if let Some(entry) = viewer
                        .editor
                        .style_numbers
                        .iter_mut()
                        .find(|entry| entry.field == stepper.field)
                    {
                        entry.target = None;
                        cx.notify();
                    }
                });
            }
        });
        self.editor.style_numbers.push(StyleNumberField {
            field: stepper.field,
            stepper,
            entity: entity.clone(),
            target: None,
            _subscriptions: [on_focus, on_blur, committed],
        });
        entity
    }

    /// Writes a committed number to the annotations its field was focused for.
    fn apply_style_number(&mut self, stepper: Stepper, value: Option<f64>, cx: &mut Context<Self>) {
        let Some(value) = value else {
            return;
        };
        let raw = if stepper.percent {
            value / 100.0
        } else {
            value
        };
        let value = json!(raw.clamp(stepper.min, stepper.max));
        let target = self
            .editor
            .style_numbers
            .iter()
            .find(|entry| entry.field == stepper.field)
            .and_then(|entry| entry.target.clone());
        match target {
            Some(NumberTarget::LabelDraft(id)) => {
                if self
                    .editor
                    .label_draft()
                    .is_some_and(|draft| draft.id() == id)
                {
                    self.restyle_label(stepper.field, value, cx);
                }
            }
            Some(NumberTarget::Selected(ids)) => {
                self.restyle_ids(&ids, stepper.field, value, cx);
            }
            None => self.restyle(stepper.field, value, cx),
        }
    }

    fn apply_style_color(&mut self, property: Property, color: &str, cx: &mut Context<Self>) {
        match property {
            Property::Color => self.pick_color(color, cx),
            Property::Fill => self.pick_fill(Some(color), cx),
        }
    }

    /// Applies what the style fields hold before this returns: the caller may be a Save, or may
    /// change the selection next.
    pub(in crate::viewport) fn commit_style_inline_editors(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fields: Vec<_> = self
            .editor
            .style_numbers
            .iter()
            .map(|entry| (entry.stepper, entry.entity.clone()))
            .collect();
        for (stepper, field) in fields {
            if !field.read(cx).field().read(cx).is_composing()
                && let Some(value) = field.update(cx, |field, cx| field.commit_value(cx))
            {
                self.apply_style_number(stepper, value, cx);
            }
        }
        if self.editor.style_entry.is_some() {
            self.commit_style_color(window, cx);
            self.close_style_color(window, cx);
        }
    }

    pub(in crate::viewport) fn has_typed_style(&self, cx: &gpui::App) -> bool {
        self.editor
            .style_numbers
            .iter()
            .any(|entry| entry.entity.read(cx).typed(cx))
            || self
                .editor
                .style_entry
                .as_ref()
                .is_some_and(|entry| entry.picker.read(cx).typed(cx).is_some())
    }

    /// Closes the open colour picker. Focus goes to the page only when the picker held it.
    fn close_style_color(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.editor.style_entry.take() else {
            return;
        };
        let held_focus = entry.picker.focus_handle(cx).contains_focused(window, cx);
        let popover = self.ensure_style_popover(entry.property, cx);
        popover.update(cx, |popover, cx| popover.close(false, window, cx));
        if held_focus {
            let page = self.focus_handle(cx);
            window.focus(&page, cx);
        }
        cx.notify();
    }

    fn commit_style_color(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((property, picker)) = self
            .editor
            .style_entry
            .as_ref()
            .map(|entry| (entry.property, entry.picker.clone()))
        else {
            return;
        };
        if let Some(color) = picker.update(cx, |picker, cx| picker.commit_value(window, cx)) {
            self.apply_style_color(property, &color, cx);
        }
    }

    pub(in crate::viewport) fn retain_style_numbers(&mut self, fields: &[&'static str]) {
        self.editor
            .style_numbers
            .retain(|entry| fields.contains(&entry.field) || entry.target.is_some());
    }

    /// Focuses and selects the inline numeric input for `stepper` right in its
    /// own inspector row without replacing the rest of the inspector.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::viewport) fn edit_style_number(
        &mut self,
        stepper: Stepper,
        current: Current<f64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entity = self.style_number_field(stepper, current, window, cx);
        let focus = entity.focus_handle(cx);
        let field = entity.read(cx).field().clone();
        window.focus(&focus, cx);
        field.update(cx, |f, cx| f.select_everything(window, cx));
        cx.notify();
    }

    /// Opens the custom or fill `ui::ColorPicker` inside its anchored
    /// `ui::Popover` beside the swatch or fill well without replacing the
    /// inspector.
    pub(in crate::viewport) fn open_style_color(
        &mut self,
        property: Property,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let other = match property {
            Property::Color => self.editor.fill_popover.clone(),
            Property::Fill => self.editor.color_popover.clone(),
        };
        if let Some(other_popover) = other {
            other_popover.update(cx, |p, cx| p.close(false, window, cx));
        }

        let popover = self.ensure_style_popover(property, cx);
        let picker = ui::ColorPicker::new((!initial.is_empty()).then_some(initial), window, cx);
        let popover_for_commit = popover.clone();
        let committed = cx.subscribe_in(
            &picker,
            window,
            move |viewer, _, ui::ColorCommitted(color), window, cx| {
                viewer.editor.style_entry = None;
                popover_for_commit.update(cx, |p, cx| p.close(false, window, cx));
                viewer.apply_style_color(property, color, cx);
                let target = viewer.focus_handle(cx);
                window.focus(&target, cx);
                cx.notify();
            },
        );
        let changed = cx.subscribe(&picker, |_, _, _: &ui::ColorChanged, cx| {
            cx.notify();
        });
        let popover_for_cancel = popover.clone();
        let cancelled = cx.subscribe_in(
            &picker,
            window,
            move |viewer, _, _: &ui::ColorCancelled, window, cx| {
                viewer.editor.style_entry = None;
                popover_for_cancel.update(cx, |p, cx| p.close(false, window, cx));
                let target = viewer.focus_handle(cx);
                window.focus(&target, cx);
                cx.notify();
            },
        );
        let closed = cx.subscribe_in(
            &popover,
            window,
            move |viewer, _, _: &ui::PopoverClosed, window, cx| {
                if viewer
                    .editor
                    .style_entry
                    .as_ref()
                    .is_some_and(|e| e.property == property)
                {
                    viewer.commit_style_color(window, cx);
                    viewer.close_style_color(window, cx);
                }
            },
        );
        self.editor.style_entry = Some(StyleEntry {
            property,
            picker: picker.clone(),
            _subscriptions: vec![committed, changed, cancelled, closed],
        });
        popover.update(cx, |p, cx| p.open(window, cx));
        picker.update(cx, |p, cx| p.focus_hex_input(window, cx));
        cx.notify();
    }

    /// Renders the colour picker body for `property` when its popover is active.
    pub(in crate::viewport) fn style_color_popover_content(
        &self,
        property: Property,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entry) = self
            .editor
            .style_entry
            .as_ref()
            .filter(|e| e.property == property)
        else {
            return div().into_any_element();
        };
        let active = &cx.global::<Settings>().active;
        let scale = active.scale();
        let labels = active.strings.clone();
        let label = labels.text(property.label()).to_owned();
        div()
            .p(px(ui::tokens::SPACE_6XL * scale))
            .w(px(236.0 * scale))
            .child(ui::color_picker(
                &entry.picker,
                ui::ColorPickerLabels {
                    label: label.into(),
                    apply: labels.text("mobile.modeDone").to_owned().into(),
                    cancel: labels.text("common.cancel").to_owned().into(),
                },
                cx,
            ))
            .into_any_element()
    }
}
