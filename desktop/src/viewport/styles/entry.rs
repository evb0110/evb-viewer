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

fn color_name_words(labels: &crate::shell::catalog::Strings) -> ui::ColorNameWords {
    let t = |key: &'static str| -> gpui::SharedString { labels.text(key).to_owned().into() };
    ui::ColorNameWords {
        black: t("annotationProperties.picker.colors.black"),
        white: t("annotationProperties.picker.colors.white"),
        gray: t("annotationProperties.picker.colors.gray"),
        medium_gray: t("annotationProperties.picker.colors.mediumGray"),
        red: t("annotationProperties.picker.colors.red"),
        orange: t("annotationProperties.picker.colors.orange"),
        yellow: t("annotationProperties.picker.colors.yellow"),
        green: t("annotationProperties.picker.colors.green"),
        cyan: t("annotationProperties.picker.colors.cyan"),
        blue: t("annotationProperties.picker.colors.blue"),
        purple: t("annotationProperties.picker.colors.purple"),
        pink: t("annotationProperties.picker.colors.pink"),
        shade_gray: t("annotationProperties.picker.shadeColors.gray"),
        shade_red: t("annotationProperties.picker.shadeColors.red"),
        shade_orange: t("annotationProperties.picker.shadeColors.orange"),
        shade_yellow: t("annotationProperties.picker.shadeColors.yellow"),
        shade_green: t("annotationProperties.picker.shadeColors.green"),
        shade_cyan: t("annotationProperties.picker.shadeColors.cyan"),
        shade_blue: t("annotationProperties.picker.shadeColors.blue"),
        shade_purple: t("annotationProperties.picker.shadeColors.purple"),
        shade_pink: t("annotationProperties.picker.shadeColors.pink"),
        very_dark: t("annotationProperties.picker.shades.veryDark"),
        dark: t("annotationProperties.picker.shades.dark"),
        bright: t("annotationProperties.picker.shades.bright"),
        light: t("annotationProperties.picker.shades.light"),
        pale: t("annotationProperties.picker.shades.pale"),
    }
}

fn selected_subtitle(count: usize, labels: &crate::shell::catalog::Strings) -> String {
    if count <= 1 {
        labels
            .text("annotationProperties.picker.appliesToSelectedOne")
            .to_owned()
    } else {
        labels.count("annotationProperties.picker.appliesToSelectedMany", count)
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
        if self.editor.sticky_draft().is_some() || self.editor.composing() || !self.editor.busy() {
            Settings::remember_annotation_color(color, cx);
        }
        match property {
            Property::Color => self.pick_color(color, cx),
            Property::Fill => self.pick_fill(Some(color), cx),
        }
    }

    /// Title and scope line for the colour picker, matching what `pick_color`
    /// or `pick_fill` will actually change.
    pub(super) fn color_picker_heading(
        &self,
        property: Property,
        labels: &crate::shell::catalog::Strings,
    ) -> (String, String) {
        if property == Property::Fill {
            let title = labels.text("annotations.fillColor").to_owned();
            let subtitle = if self.editor.tool.is_none() && !self.editor.selected.is_empty() {
                selected_subtitle(self.editor.selected.len(), labels)
            } else {
                labels
                    .text("annotationProperties.picker.appliesToNewShapes")
                    .to_owned()
            };
            return (title, subtitle);
        }
        if self.editor.sticky_draft().is_some() {
            return (
                labels
                    .text("annotationProperties.picker.noteColorTitle")
                    .to_owned(),
                labels
                    .text("annotationProperties.picker.appliesToThisNote")
                    .to_owned(),
            );
        }
        if self.editor.label_draft().is_some() {
            return (
                labels
                    .text("annotationProperties.picker.textColorTitle")
                    .to_owned(),
                labels
                    .text("annotationProperties.picker.appliesToSelectedOne")
                    .to_owned(),
            );
        }
        if self.editor.tool.is_none() && !self.editor.selected.is_empty() {
            let single_note = self.editor.selected.len() == 1
                && self
                    .document
                    .as_ref()
                    .and_then(|doc| doc.edits.as_ref())
                    .and_then(|edits| edits.get(&self.editor.selected[0]))
                    .is_some_and(|entity| entity.kind == Kind::Note);
            if single_note {
                return (
                    labels
                        .text("annotationProperties.picker.noteColorTitle")
                        .to_owned(),
                    labels
                        .text("annotationProperties.picker.appliesToThisNote")
                        .to_owned(),
                );
            }
            return (
                labels.text("annotationProperties.color").to_owned(),
                selected_subtitle(self.editor.selected.len(), labels),
            );
        }
        let (title_key, subtitle_key) = match self.editor.tool {
            Some(Tool::Note) => (
                "annotationProperties.picker.noteColorTitle",
                "annotationProperties.picker.appliesToNewNotes",
            ),
            Some(Tool::Highlight) => (
                "annotationProperties.picker.highlightColorTitle",
                "annotationProperties.picker.appliesToNewHighlights",
            ),
            Some(Tool::Underline) => (
                "annotationProperties.picker.underlineColorTitle",
                "annotationProperties.picker.appliesToNewUnderlines",
            ),
            Some(Tool::StrikeOut) => (
                "annotationProperties.picker.strikethroughColorTitle",
                "annotationProperties.picker.appliesToNewStrikethroughs",
            ),
            Some(Tool::Squiggly) => (
                "annotationProperties.picker.squigglyColorTitle",
                "annotationProperties.picker.appliesToNewSquigglies",
            ),
            Some(Tool::Text) => (
                "annotationProperties.picker.textColorTitle",
                "annotationProperties.picker.appliesToNewTextBoxes",
            ),
            Some(Tool::Draw) => (
                "annotationProperties.picker.drawingColorTitle",
                "annotationProperties.picker.appliesToNewDrawings",
            ),
            Some(Tool::Shape(_)) => (
                "annotationProperties.picker.shapeColorTitle",
                "annotationProperties.picker.appliesToNewShapes",
            ),
            None => (
                "annotationProperties.color",
                "annotationProperties.picker.appliesToNewAnnotations",
            ),
        };
        (
            labels.text(title_key).to_owned(),
            labels.text(subtitle_key).to_owned(),
        )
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
        let recent = cx
            .global::<Settings>()
            .active
            .recent_annotation_colors
            .clone();
        let picker = ui::ColorPicker::new(
            (!initial.is_empty()).then_some(initial),
            recent,
            window,
            cx,
        );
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
        window: &Window,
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
        let (title, subtitle) = self.color_picker_heading(property, &labels);
        div()
            .w(px(ui::tokens::CONTENT_WIDTH_XS * scale))
            .child(ui::color_picker(
                &entry.picker,
                ui::ColorPickerLabels {
                    title: title.into(),
                    subtitle: subtitle.into(),
                    used_lately: labels
                        .text("annotationProperties.picker.usedLately")
                        .to_owned()
                        .into(),
                    fine_tuning: labels
                        .text("annotationProperties.picker.fineTuning")
                        .to_owned()
                        .into(),
                    hue: labels
                        .text("annotationProperties.picker.hue")
                        .to_owned()
                        .into(),
                    saturation: labels
                        .text("annotationProperties.picker.saturation")
                        .to_owned()
                        .into(),
                    lightness: labels
                        .text("annotationProperties.picker.lightness")
                        .to_owned()
                        .into(),
                    apply: labels.text("mobile.modeDone").to_owned().into(),
                    cancel: labels.text("common.cancel").to_owned().into(),
                    colors: color_name_words(&labels),
                },
                window,
                cx,
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        pilot_edit::NoteDraft,
        viewport::tab::{Panel, tests::editable_tab},
    };
    use gpui::{TestAppContext, size};

    #[gpui::test]
    fn color_picker_heading_states_what_the_colour_changes(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("color-picker-heading", cx);
        cx.simulate_resize(size(px(1024.0), px(700.0)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();

        let (note_id, rect_id, text_id) = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let mut edits = viewer.edit_snapshot().unwrap().1;
                let note_id = edits
                    .create(
                        Kind::Note,
                        0,
                        json!({
                            "position": { "left": 0.2, "top": 0.2, "width": 0.04, "height": 0.04 },
                            "contents": "Keep this",
                            "color": "#f59e0b",
                        }),
                    )
                    .unwrap();
                let rect_id = edits
                    .create(
                        Kind::Shape,
                        0,
                        json!({
                            "tool": "rectangle",
                            "rect": { "left": 0.1, "top": 0.4, "width": 0.2, "height": 0.2 },
                            "strokeColor": "#ef4444",
                            "strokeWidth": 2.0,
                            "opacity": 1.0,
                            "fill": null,
                        }),
                    )
                    .unwrap();
                let text_id = edits
                    .create(
                        Kind::TextBox,
                        0,
                        json!({
                            "rect": { "left": 0.4, "top": 0.4, "width": 0.25, "height": 0.1 },
                            "text": "hello",
                            "color": "#111827",
                            "fontSize": 14.0,
                            "rotation": 0.0,
                        }),
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                (note_id, rect_id, text_id)
            })
        });

        let heading = |property: Property, cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| {
                let labels = &cx.global::<Settings>().active.strings;
                view.read(cx).color_picker_heading(property, labels)
            })
        };

        // 1. Single selected note -> Note color / Applies to this note.
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| viewer.editor.select(Some(note_id.clone())));
        });
        assert_eq!(
            heading(Property::Color, cx),
            ("Note color".into(), "Applies to this note".into())
        );

        // 2. Open sticky note draft -> Note color / Applies to this note.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().unwrap().pages[0];
                let draft = NoteDraft::sticky(0, page, [120., 620.], "#f59e0b");
                viewer.open_draft(draft, window, cx);
            });
        });
        assert_eq!(
            heading(Property::Color, cx),
            ("Note color".into(), "Applies to this note".into())
        );
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.escape_note(window, cx));
        });

        // 3. Single selected rectangle -> Color & Fill color both apply to selected annotation.
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| viewer.editor.select(Some(rect_id.clone())));
        });
        assert_eq!(
            heading(Property::Color, cx),
            (
                "Color".into(),
                "Applies to the selected annotation".into()
            )
        );
        assert_eq!(
            heading(Property::Fill, cx),
            (
                "Fill color".into(),
                "Applies to the selected annotation".into()
            )
        );

        // 4. Multiple selected annotations -> truthful plural count.
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                viewer.editor.selected = vec![rect_id.clone(), text_id.clone()];
            });
        });
        assert_eq!(
            heading(Property::Color, cx),
            (
                "Color".into(),
                "Applies to 2 selected annotations".into()
            )
        );

        // 5. Armed tools name what each tool's default actually changes.
        let tool_cases = [
            (Tool::Note, "Note color", "Applies to new notes"),
            (Tool::Highlight, "Highlight color", "Applies to new highlights"),
            (Tool::Underline, "Underline color", "Applies to new underlines"),
            (
                Tool::StrikeOut,
                "Strikethrough color",
                "Applies to new strikethroughs",
            ),
            (
                Tool::Squiggly,
                "Squiggly color",
                "Applies to new squiggly lines",
            ),
            (Tool::Text, "Text color", "Applies to new text boxes"),
            (Tool::Draw, "Drawing color", "Applies to new drawings"),
            (
                Tool::Shape(Figure::Rectangle),
                "Shape color",
                "Applies to new shapes",
            ),
            (
                Tool::Shape(Figure::Circle),
                "Shape color",
                "Applies to new shapes",
            ),
        ];
        for (tool, expected_title, expected_sub) in tool_cases {
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| viewer.arm(tool, cx));
            });
            assert_eq!(
                heading(Property::Color, cx),
                (expected_title.into(), expected_sub.into()),
                "mismatch for armed tool"
            );
        }
        assert_eq!(
            heading(Property::Fill, cx),
            ("Fill color".into(), "Applies to new shapes".into())
        );

        // 6. Unarmed with no selection -> default for new annotations.
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                viewer.editor.disarm();
                viewer.editor.select(None);
            });
        });
        assert_eq!(
            heading(Property::Color, cx),
            ("Color".into(), "Applies to new annotations".into())
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn committing_in_color_picker_populates_used_lately_while_escape_does_not(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("color-picker-used-lately", cx);
        cx.simulate_resize(size(px(1024.0), px(700.0)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.arm(Tool::Note, cx);
                viewer.open_style_color(Property::Color, "#f59e0b", window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("color-picker-used-lately").is_none(),
            "Used lately must stay hidden while empty"
        );

        // Escape cancels without remembering the colour.
        cx.simulate_input("#123456");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.read(|cx| cx
            .global::<Settings>()
            .active
            .recent_annotation_colors
            .is_empty()));

        // Committing remembers the colour and shows Used lately next time the picker opens.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_style_color(Property::Color, "#f59e0b", window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_input("#123456");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| cx
                .global::<Settings>()
                .active
                .recent_annotation_colors
                .clone()),
            vec!["#123456".to_owned()]
        );

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_style_color(Property::Color, "#123456", window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("color-picker-used-lately").is_some(),
            "Used lately must appear once a colour has been committed"
        );
        assert!(cx.debug_bounds("color-picker-recent-0").is_some());

        let _ = std::fs::remove_dir_all(dir);
    }
}
