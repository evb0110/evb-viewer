//! The style controls: stroke width or text size, opacity and fill, for the next creations of the armed
//! tool or for the selected annotation, as the predecessor's style editor offers them
//! (`PdfAnnotationStyleEditor.vue`), with its defaults and ranges (`annotationDefaults.ts`). They float over
//! the bottom of the pages, as the text status floats over their top, so arming a tool never moves the page.
//!
//! Tool defaults live in Settings. Restyling an existing selection instead edits only that document.
use super::{
    Viewer,
    editor::{SWATCHES, Tool},
    figures::Figure,
};
use crate::{
    history::annotations::Kind,
    pilot_edit::{
        AnnotationEdit,
        kinds::handles::{self, Frame},
    },
    shell::{
        settings::{AnnotationStyles, Settings},
        theme::{KeyboardControl, Theme},
    },
    ui,
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, Entity, MouseButton, MouseDownEvent, Pixels, Role,
    Subscription, Window, div, prelude::*, px,
};
use serde_json::{Value, json};

mod entry;
pub(super) use entry::{Property, StyleEntry};

/// The property a tool's control writes in the shared settings. Selected objects use history instead.
pub(super) type Setting = fn(&mut AnnotationStyles, f64);

/// One stepper: the field it changes, its labels and its range.
#[derive(Clone, Copy)]
pub(super) struct Stepper {
    pub(super) field: &'static str,
    pub(super) label: &'static str,
    pub(super) hint: Option<&'static str>,
    pub(super) less: (&'static str, &'static str),
    pub(super) more: (&'static str, &'static str),
    pub(super) min: f64,
    pub(super) max: f64,
    pub(super) step: f64,
    pub(super) percent: bool,
}

const WIDTH_LESS: (&str, &str) = ("style-width-less", "annotations.decreaseWidth");
const WIDTH_MORE: (&str, &str) = ("style-width-more", "annotations.increaseWidth");
pub(super) const TURN_LEFT: (&str, &str) =
    ("style-turn-left", "annotations.rotateCounterclockwise");
pub(super) const TURN_RIGHT: (&str, &str) = ("style-turn-right", "annotations.rotateClockwise");

/// Stable's presets change two properties. The active preset follows the edited values.
pub(super) const DRAW_PRESETS: [(&str, &str, f64, f64); 3] = [
    ("style-pen", "annotations.pen", 2., 0.95),
    ("style-pencil", "annotations.pencil", 1., 0.55),
    ("style-marker", "annotations.marker", 6., 0.42),
];

pub(super) fn draw_preset(width: f64, opacity: f64) -> &'static str {
    if width >= 5. || opacity <= 0.45 {
        "style-marker"
    } else if width <= 1.5 || opacity < 0.75 {
        "style-pencil"
    } else {
        "style-pen"
    }
}

/// `ANNOTATION_PROPERTY_RANGES.inkThickness`.
const INK_WIDTH: Stepper = Stepper {
    field: "strokeWidth",
    label: "annotations.drawThickness",
    hint: None,
    less: WIDTH_LESS,
    more: WIDTH_MORE,
    min: 1.,
    max: 24.,
    step: 1.,
    percent: false,
};

/// `ANNOTATION_PROPERTY_RANGES.shapeStrokeWidth`.
const SHAPE_WIDTH: Stepper = Stepper {
    label: "annotations.stroke",
    max: 10.,
    step: 0.5,
    ..INK_WIDTH
};

/// The width field on a selection accepts the full range for both figures and ink.
const SELECTED_WIDTH: Stepper = Stepper {
    min: 0.5,
    max: 24.,
    ..SHAPE_WIDTH
};

/// `ANNOTATION_PROPERTY_RANGES.textSize`.
const TEXT_SIZE: Stepper = Stepper {
    field: "fontSize",
    label: "annotations.textSize",
    min: 8.,
    max: 72.,
    ..INK_WIDTH
};

/// Selected FreeText boxes show the resize hint below the size field (`PdfAnnotationStyleEditor.vue`).
const SELECTED_TEXT_SIZE: Stepper = Stepper {
    hint: Some("annotations.textResizeHint"),
    ..TEXT_SIZE
};

const OPACITY: Stepper = Stepper {
    field: "opacity",
    label: "annotationProperties.opacity",
    hint: None,
    less: ("style-opacity-less", "annotations.decreaseOpacity"),
    more: ("style-opacity-more", "annotations.increaseOpacity"),
    min: 0.,
    max: 1.,
    step: 0.05,
    percent: true,
};

/// Stable uses a one-percent slider and nudges for tool defaults. Selected objects step by five.
const TOOL_OPACITY: Stepper = Stepper {
    step: 0.01,
    ..OPACITY
};

/// A control keeps its thumb and focus across frames. The thumb itself owns the preview
/// during a gesture. The settings writer only sees the final value.
pub(super) struct ToolSlider {
    tool: Tool,
    field: &'static str,
    entity: Entity<ui::Slider>,
    changing: bool,
    _subscriptions: [Subscription; 2],
}

#[cfg(test)]
impl ToolSlider {
    pub(super) fn mark_changing_for_test(&mut self) {
        self.changing = true;
    }
}

/// What the controls change: the selected annotation, or a tool's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Selected,
    Tool,
}

/// The controls in view: steppers with their current values and, for a figure with an inside, its fill.
pub(super) struct Controls {
    pub(super) target: Target,
    pub(super) read_only: bool,
    pub(super) has_color: bool,
    pub(super) steppers: Vec<(Stepper, Current<f64>, Option<Setting>)>,
    pub(super) fill: Option<Current<Option<String>>>,
    pub(super) turn: Option<Turn>,
}

/// A mixed property has no shared display value. Its last selected value remains
/// the starting point for the existing increase/decrease actions.
#[derive(Clone, Copy)]
pub(super) struct Current<T> {
    pub(super) value: T,
    pub(super) mixed: bool,
}

impl<T: PartialEq> Current<T> {
    fn new(value: T) -> Self {
        Self {
            value,
            mixed: false,
        }
    }

    fn include(&mut self, other: &T) {
        self.mixed |= self.value != *other;
    }
}

pub(super) struct Turn {
    pub(super) angle: Option<f64>,
    pub(super) fits: bool,
}

impl Viewer {
    pub(super) fn style_controls(&self, cx: &gpui::App) -> Option<Controls> {
        if let Some(image) = &self.editor.image {
            let frame = Frame::of(
                image,
                self.document.as_ref()?.pages[image.page_index as usize],
            )?;
            return Some(Controls {
                target: Target::Selected,
                read_only: false,
                has_color: false,
                steppers: vec![],
                fill: None,
                turn: Some(Turn {
                    angle: Some(frame.rotation),
                    fits: frame.turned(90.).is_some(),
                }),
            });
        }
        if self.editor.tool.is_none() && !self.editor.selected.is_empty() {
            let doc = self.document.as_ref()?;
            let edits = doc.edits.as_ref()?;
            let entities: Vec<_> = self
                .editor
                .selected
                .iter()
                .rev()
                .filter_map(|id| edits.get(id))
                .collect();
            if entities.is_empty() {
                return None;
            }
            if entities
                .iter()
                .any(|e| e.fields.get("readOnly") == Some(&Value::Bool(true)))
            {
                return Some(Controls {
                    target: Target::Selected,
                    read_only: true,
                    has_color: false,
                    steppers: vec![],
                    fill: None,
                    turn: None,
                });
            }
            let has_color = entities.iter().all(|e| e.kind != Kind::PlacedImage);
            let turn = entities
                .iter()
                .try_fold(None, |prior: Option<Turn>, entity| {
                    if !handles::rotatable(entity) {
                        return None;
                    }
                    let frame = Frame::of(entity, doc.pages[entity.page_index as usize])?;
                    let mut turn = prior.unwrap_or(Turn {
                        angle: Some(frame.rotation),
                        fits: true,
                    });
                    turn.angle = turn.angle.filter(|angle| *angle == frame.rotation);
                    turn.fits &= frame.turned(90.).is_some();
                    Some(Some(turn))
                })
                .flatten();
            let mut steppers: Vec<(Stepper, Current<f64>, Option<Setting>)> = Vec::new();
            let mut add_all = |control: Stepper, fallback: f64| {
                let mut current: Option<Current<f64>> = None;
                for entity in &entities {
                    let value = entity
                        .fields
                        .get(control.field)
                        .and_then(Value::as_f64)
                        .unwrap_or(fallback);
                    if let Some(c) = &mut current {
                        c.include(&value);
                    } else {
                        current = Some(Current::new(value));
                    }
                }
                if let Some(c) = current {
                    steppers.push((control, c, None));
                }
            };
            if entities.iter().all(|e| e.kind == Kind::TextBox) {
                add_all(SELECTED_TEXT_SIZE, 14.);
            } else if entities.iter().all(|e| e.kind == Kind::Shape) {
                add_all(SELECTED_WIDTH, 1.);
            }
            if entities
                .iter()
                .all(|e| matches!(e.kind, Kind::Shape | Kind::TextMarkup))
            {
                add_all(OPACITY, 1.);
            }
            let all_fillable = entities.iter().all(|e| {
                e.kind == Kind::Shape
                    && matches!(
                        e.fields.get("tool").and_then(Value::as_str),
                        Some("rectangle" | "circle")
                    )
            });
            let mut fill: Option<Current<Option<String>>> = None;
            if all_fillable {
                for entity in &entities {
                    let color = entity
                        .fields
                        .get("fill")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    if let Some(current) = &mut fill {
                        current.include(&color);
                    } else {
                        fill = Some(Current::new(color));
                    }
                }
            }
            return Some(Controls {
                target: Target::Selected,
                read_only: false,
                has_color,
                steppers,
                fill,
                turn,
            });
        }
        let styles = &cx.global::<Settings>().active.annotation_styles;
        let with = |stepper, value, set: Setting| (stepper, Current::new(value), Some(set));
        let (steppers, fill) = match self.editor.tool? {
            Tool::Draw => (
                vec![
                    with(INK_WIDTH, styles.ink_thickness, |s, v| s.ink_thickness = v),
                    with(TOOL_OPACITY, styles.ink_opacity, |s, v| s.ink_opacity = v),
                ],
                None,
            ),
            Tool::Shape(figure) => (
                vec![
                    with(SHAPE_WIDTH, styles.shape_stroke_width, |s, v| {
                        s.shape_stroke_width = v
                    }),
                    with(TOOL_OPACITY, styles.shape_opacity, |s, v| {
                        s.shape_opacity = v
                    }),
                ],
                matches!(figure, Figure::Rectangle | Figure::Circle)
                    .then(|| Current::new(styles.shape_fill_color.clone())),
            ),
            Tool::Text => (
                vec![with(TEXT_SIZE, styles.text_size, |s, v| s.text_size = v)],
                None,
            ),
            Tool::Highlight => (
                vec![with(TOOL_OPACITY, styles.highlight_opacity, |s, v| {
                    s.highlight_opacity = v
                })],
                None,
            ),
            Tool::Underline => (
                vec![with(TOOL_OPACITY, styles.underline_opacity, |s, v| {
                    s.underline_opacity = v
                })],
                None,
            ),
            Tool::StrikeOut => (
                vec![with(TOOL_OPACITY, styles.strikethrough_opacity, |s, v| {
                    s.strikethrough_opacity = v
                })],
                None,
            ),
            Tool::Squiggly => (
                vec![with(TOOL_OPACITY, styles.squiggly_opacity, |s, v| {
                    s.squiggly_opacity = v
                })],
                None,
            ),
            Tool::Note => (vec![], None),
        };
        Some(Controls {
            target: Target::Tool,
            read_only: false,
            has_color: true,
            steppers,
            fill,
            turn: None,
        })
    }

    fn rotate_selection(&mut self, degrees: f64, cx: &mut Context<Self>) {
        if let Some(draft) = self.editor.image.as_mut() {
            let page = self.document.as_ref().unwrap().pages[draft.page_index as usize];
            if let Some(patch) = Frame::of(draft, page).and_then(|frame| frame.turned(degrees)) {
                draft.fields.extend(patch);
                cx.notify();
            }
            return;
        }
        let Some((doc, mut edits)) = self.edit_snapshot() else {
            return;
        };
        let turns = self
            .editor
            .selected
            .iter()
            .map(|id| (id.as_str(), AnnotationEdit::Turn(&doc.pages, degrees)));
        match edits.change_selection(turns) {
            Ok(true) => {
                self.commit_edits(edits, cx);
                self.record(json!({"event":"annotation-rotated","degrees":degrees}));
            }
            Ok(false) => {}
            Err(error) => self.editor.feedback(error.message),
        }
        cx.notify();
    }

    /// A stepper's press: the selected annotation's field, else the tool's default, one step on.
    pub(super) fn step_style(&mut self, control: &'static str, cx: &mut Context<Self>) {
        if self.editor.image.is_none() && self.editor.blocked() {
            return;
        }
        let Some(controls) = self.style_controls(cx) else {
            return;
        };
        if control == TURN_LEFT.0 || control == TURN_RIGHT.0 {
            if controls.turn.is_some_and(|t| t.fits) {
                self.rotate_selection(if control == TURN_LEFT.0 { -90. } else { 90. }, cx);
            }
            return;
        }
        let Some((stepper, value, setting, sign)) =
            controls
                .steppers
                .iter()
                .find_map(|&(stepper, value, setting)| {
                    if stepper.less.0 == control {
                        Some((stepper, value, setting, -1.))
                    } else if stepper.more.0 == control {
                        Some((stepper, value, setting, 1.))
                    } else {
                        None
                    }
                })
        else {
            return;
        };
        let next = ((value.value + sign * stepper.step).clamp(stepper.min, stepper.max) * 100.)
            .round()
            / 100.;
        match (controls.target, setting) {
            (Target::Selected, _) => self.restyle(stepper.field, json!(next), cx),
            (Target::Tool, Some(setting)) => self.set_tool_value(stepper.field, setting, next, cx),
            (Target::Tool, None) => {}
        }
        cx.notify();
    }

    /// A fill swatch, or none: the selected figure's fill, else the shape tools' default.
    pub(super) fn pick_fill(&mut self, fill: Option<&str>, cx: &mut Context<Self>) {
        if self.editor.blocked() {
            return;
        }
        match self.style_controls(cx).map(|controls| controls.target) {
            Some(Target::Selected) => self.restyle("fill", json!(fill), cx),
            Some(Target::Tool) => {
                let mut styles = cx.global::<Settings>().active.annotation_styles.clone();
                styles.shape_fill_color = fill.map(str::to_owned);
                Settings::set_annotation_styles(styles, cx);
                self.record(json!({"event":"style","field":"fill","value":fill}));
            }
            None => {}
        }
        cx.notify();
    }

    fn restyle(&mut self, field: &'static str, value: Value, cx: &mut Context<Self>) {
        let Some(mut edits) = self.document.as_ref().and_then(|doc| doc.edits.clone()) else {
            return;
        };
        match edits.change_selection(self.editor.selected.iter().map(|id| {
            (
                id.as_str(),
                crate::pilot_edit::AnnotationEdit::Style(field, &value),
            )
        })) {
            Ok(true) => {
                self.commit_edits(edits, cx);
                self.record(json!({"event":"annotation-restyled","field":field,"value":value}));
            }
            Ok(false) => {}
            Err(error) => self.editor.feedback(error.message),
        }
    }

    pub(super) fn apply_draw_preset(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let Some((_, _, width, opacity)) = DRAW_PRESETS.into_iter().find(|p| p.0 == id) else {
            return;
        };
        let mut styles = cx.global::<Settings>().active.annotation_styles.clone();
        styles.ink_thickness = width;
        styles.ink_opacity = opacity;
        Settings::set_annotation_styles(styles, cx);
        self.record(json!({"event":"style","field":"preset","value":id}));
        cx.notify();
    }

    pub(super) fn retain_tool_sliders(&mut self) {
        let active_tool = self.editor.tool.filter(|_| {
            self.editor.selected.is_empty()
                && (self.editor.tools_shown() || self.annotations_panel_open())
        });
        self.editor
            .sliders
            .retain(|slider| Some(slider.tool) == active_tool);
    }

    /// Escape during an uncommitted slider preview restores the persisted tool value.
    pub(super) fn cancel_tool_sliders(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.editor.sliders.iter().any(|s| s.changing) {
            return false;
        }
        let Some(controls) = self.style_controls(cx) else {
            return false;
        };
        for slider in &mut self.editor.sliders {
            if !slider.changing {
                continue;
            }
            slider.changing = false;
            if let Some((stepper, current, _)) = controls
                .steppers
                .iter()
                .find(|(s, _, _)| s.field == slider.field)
            {
                let scale = if stepper.percent { 100. } else { 1. };
                let value = (current.value * scale) as f32;
                slider
                    .entity
                    .update(cx, |s, cx| s.set_value(value, window, cx));
            }
        }
        cx.notify();
        true
    }

    pub(super) fn tool_slider(
        &mut self,
        stepper: Stepper,
        value: f64,
        set: Setting,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ui::Slider> {
        let scale = if stepper.percent { 100. } else { 1. };
        let value = (value * scale) as f32;
        let field = stepper.field;
        if let Some(slider) = self.editor.sliders.iter().find(|s| s.field == field) {
            if !slider.changing && slider.entity.read(cx).value(cx) != value {
                slider
                    .entity
                    .update(cx, |s, cx| s.set_value(value, window, cx));
            }
            return slider.entity.clone();
        }
        let tool = self.editor.tool.expect("a slider has an armed tool");
        let range = ui::SliderRange {
            min: (stepper.min * scale) as f32,
            max: (stepper.max * scale) as f32,
            step: (stepper.step * scale) as f32,
        };
        let entity = ui::Slider::new(range, value, cx);
        let changed = cx.subscribe(&entity, |viewer, entity, _: &ui::SliderChanged, cx| {
            if let Some(slider) = viewer
                .editor
                .sliders
                .iter_mut()
                .find(|s| s.entity == entity)
            {
                slider.changing = true;
                cx.notify();
            }
        });
        let released = cx.subscribe(
            &entity,
            move |viewer, entity, ui::SliderReleased(value), cx| {
                if let Some(slider) = viewer
                    .editor
                    .sliders
                    .iter_mut()
                    .find(|s| s.entity == entity)
                {
                    slider.changing = false;
                    let value = f64::from(*value) / scale;
                    viewer.set_tool_value(field, set, value, cx);
                }
            },
        );
        self.editor.sliders.push(ToolSlider {
            tool,
            field,
            entity: entity.clone(),
            changing: false,
            _subscriptions: [changed, released],
        });
        entity
    }

    fn set_tool_value(
        &mut self,
        field: &'static str,
        set: Setting,
        value: f64,
        cx: &mut Context<Self>,
    ) {
        let mut styles = cx.global::<Settings>().active.annotation_styles.clone();
        set(&mut styles, value);
        Settings::set_annotation_styles(styles, cx);
        self.record(json!({"event":"style","field":field,"value":value}));
        cx.notify();
    }

    /// The floating style controls, while edit tools are out and something takes a style.
    pub(super) fn style_strip(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.retain_tool_sliders();
        if self.editor.image.is_none()
            && (self.annotations_panel_open()
                || !self.editor.tools_shown()
                || self.editor.blocked())
        {
            return None;
        }
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        if let Some(entry) = &self.editor.style_entry {
            return Some(Self::style_frame(theme, vec![entry.render(theme, cx)]));
        }
        let controls = self.style_controls(cx)?;
        if controls.read_only
            || (self.editor.image.is_none()
                && controls.steppers.is_empty()
                && controls.fill.is_none()
                && controls.turn.is_none())
        {
            return None;
        }
        let active = &cx.global::<Settings>().active;
        let labels = active.strings.clone();
        // Wrap between properties first, keeping each label beside its controls.
        let entity = cx.entity();
        let group = |ids: Vec<&'static str>, children: Vec<AnyElement>| {
            let entity = entity.clone();
            div()
                .flex()
                .flex_wrap()
                .max_w_full()
                .items_center()
                .justify_center()
                .gap_1()
                .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, cx| {
                    entity.update(cx, |viewer, _| {
                        viewer.style_buttons.extend(ids.iter().copied().zip(bounds));
                    });
                })
                .children(children)
        };
        let mut groups = Vec::new();
        if matches!(controls.target, Target::Tool) && self.editor.tool == Some(Tool::Draw) {
            let styles = &active.annotation_styles;
            let active = draw_preset(styles.ink_thickness, styles.ink_opacity);
            let mut ids = vec![""];
            let mut buttons = vec![
                div()
                    .text_color(theme.muted)
                    .child(labels.text("annotations.penType").to_owned())
                    .into_any_element(),
            ];
            for (id, key, _, _) in DRAW_PRESETS {
                ids.push(id);
                let label = labels.text(key).to_owned();
                buttons.push(
                    div()
                        .id(id)
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .aria_label(label.clone())
                        .aria_selected(active == id)
                        .when(active == id, |button| {
                            button.bg(theme.selected).text_color(theme.primary)
                        })
                        .cursor_pointer()
                        .rounded_md()
                        .px_2()
                        .py_1()
                        .child(label)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                            viewer.apply_draw_preset(id, cx);
                        }))
                        .into_any_element(),
                );
            }
            groups.push(group(ids, buttons));
        }
        let step = |(id, label): (&'static str, &'static str),
                    glyph: &'static str,
                    cx: &mut Context<Self>| {
            let enabled = (id != TURN_LEFT.0 && id != TURN_RIGHT.0)
                || controls.turn.as_ref().is_some_and(|t| t.fits);
            div()
                .id(id)
                .role(Role::Button)
                .when(enabled, |button| {
                    button.keyboard_control(theme).cursor_pointer()
                })
                .when(!enabled, |button| {
                    button
                        .opacity(0.45)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .aria_label(labels.text(label).replace("{degrees}", "90"))
                .flex_none()
                .px_1()
                .child(glyph)
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                    window.prevent_default()
                })
                .on_click(
                    cx.listener(move |viewer, _: &ClickEvent, _, cx| viewer.step_style(id, cx)),
                )
                .into_any_element()
        };
        for &(stepper, current, setting) in &controls.steppers {
            let value = current.value;
            let slider = setting.map(|set| self.tool_slider(stepper, value, set, window, cx));
            let value = slider.as_ref().map_or(value, |slider| {
                let v = f64::from(slider.read(cx).value(cx));
                if stepper.percent { v / 100. } else { v }
            });
            let shown = if current.mixed {
                labels.text("annotations.mixedValues").to_owned()
            } else if stepper.percent {
                format!("{}%", (value * 100.).round())
            } else if value.fract() == 0. {
                format!("{value:.0}")
            } else {
                format!("{value:.1}")
            };
            let name = labels
                .text(stepper.label)
                .trim_end_matches(", %")
                .to_owned();
            let mut ids = vec!["", stepper.less.0];
            let mut children = vec![
                div()
                    .text_color(theme.muted)
                    .child(name.clone())
                    .into_any_element(),
                step(stepper.less, "−", cx),
            ];
            let value_element = div().min_w(px(36.)).flex().justify_center().child(shown);
            if let Some(slider) = slider {
                ids.push(if stepper.percent {
                    "style-opacity-slider"
                } else {
                    "style-width-slider"
                });
                children.push(
                    div()
                        .w(px(112.))
                        .flex_none()
                        .child(ui::slider(&slider, name, cx))
                        .into_any_element(),
                );
                ids.push("");
                children.push(value_element.into_any_element());
            } else {
                let id = if stepper.percent {
                    "style-opacity-input"
                } else {
                    "style-width-input"
                };
                ids.push(id);
                children.push(
                    value_element
                        .id(stepper.field)
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .aria_label(name)
                        .cursor_text()
                        .border_b_1()
                        .border_color(theme.border)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                            viewer.edit_style_number(stepper, current, window, cx)
                        }))
                        .into_any_element(),
                );
            }
            ids.push(stepper.more.0);
            children.push(step(stepper.more, "+", cx));
            groups.push(group(ids, children));
        }
        if let Some(turn) = &controls.turn {
            let shown = turn
                .angle
                .map(|n| format!("{n}°"))
                .unwrap_or_else(|| labels.text("annotations.mixedValues").to_owned());
            groups.push(group(
                vec!["", TURN_LEFT.0, "", TURN_RIGHT.0],
                vec![
                    div()
                        .text_color(theme.muted)
                        .child(labels.text("annotations.rotation").to_owned())
                        .into_any_element(),
                    step(TURN_LEFT, "↶", cx),
                    div()
                        .min_w(px(28.))
                        .flex()
                        .justify_center()
                        .child(shown)
                        .into_any_element(),
                    step(TURN_RIGHT, "↷", cx),
                ],
            ));
        }
        if self.editor.image.is_some() {
            let mut buttons = Vec::new();
            for (id, key, apply) in [
                ("image-cancel", "annotations.cancelImagePlacement", false),
                ("image-apply", "annotations.embedImageToPage", true),
            ] {
                let label = labels.text(key).to_owned();
                buttons.push(
                    div()
                        .id(id)
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .aria_label(label.clone())
                        .child(label)
                        .rounded_md()
                        .px_2()
                        .py_1()
                        .when(apply, |button| button.bg(theme.selected))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                            window.prevent_default()
                        })
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                            viewer.finish_image(apply, cx)
                        }))
                        .into_any_element(),
                );
            }
            groups.push(group(vec!["image-cancel", "image-apply"], buttons));
        }
        if let Some(current) = &controls.fill {
            let mut ids = vec!["", "style-fill-none"];
            let mut children = Vec::new();
            children.push(
                div()
                    .text_color(theme.muted)
                    .child(labels.text("annotations.fillColor").to_owned())
                    .into_any_element(),
            );
            let none = !current.mixed && current.value.is_none();
            let selected = current.value.as_deref().filter(|_| !current.mixed);
            let no_fill_label = labels.text("annotations.noFill").to_owned();
            children.push(
                div()
                    .id("style-fill-none")
                    .role(Role::Button)
                    .keyboard_swatch(theme)
                    .aria_label(no_fill_label.clone())
                    .aria_selected(none)
                    .tooltip_show_delay(crate::ui::TOOLTIP_DELAY)
                    .tooltip(crate::ui::tooltip(no_fill_label, ""))
                    .flex_none()
                    .size(px(14.))
                    .rounded_full()
                    .border_2()
                    .border_color(if none { theme.text } else { theme.border })
                    .cursor_pointer()
                    .child(div().text_xs().text_color(theme.muted).child("∅"))
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    })
                    .on_click(
                        cx.listener(|viewer, _: &ClickEvent, _, cx| viewer.pick_fill(None, cx)),
                    )
                    .into_any_element(),
            );
            for (color, id) in SWATCHES.into_iter().zip(FILL_IDS) {
                let picked = selected == Some(color);
                let rgb = u32::from_str_radix(&color[1..], 16).unwrap_or_default();
                let swatch_label = format!("{} {color}", labels.text("annotations.fillColor"));
                ids.push(id);
                children.push(
                    div()
                        .id(id)
                        .role(Role::Button)
                        .keyboard_swatch(theme)
                        .aria_label(swatch_label.clone())
                        .aria_selected(picked)
                        .tooltip_show_delay(crate::ui::TOOLTIP_DELAY)
                        .tooltip(crate::ui::tooltip(swatch_label, ""))
                        .flex_none()
                        .size(px(14.))
                        .rounded_full()
                        .border_2()
                        .border_color(if picked { theme.text } else { theme.border })
                        .bg(gpui::rgb(rgb))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                            window.prevent_default()
                        })
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                            viewer.pick_fill(Some(color), cx)
                        }))
                        .into_any_element(),
                );
            }
            ids.push("style-fill-custom");
            children.push(Self::custom_swatch(true, selected, theme, cx));
            groups.push(group(ids, children));
        }
        Some(Self::style_frame(theme, groups))
    }

    fn style_frame(theme: Theme, groups: Vec<gpui::Div>) -> AnyElement {
        div()
            .absolute()
            .bottom_2()
            .left_0()
            .right_0()
            .px_2()
            .flex()
            .justify_center()
            .child(
                div()
                    .id("style-strip")
                    .flex()
                    .max_w_full()
                    .min_w_0()
                    .flex_wrap()
                    .justify_center()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(theme.overlay)
                    .border_1()
                    .border_color(theme.border)
                    .text_sm()
                    .occlude()
                    .children(groups),
            )
            .into_any_element()
    }
}

/// The fill swatches' control names, in `SWATCHES` order.
const FILL_IDS: [&str; 9] = [
    "style-fill-#111827",
    "style-fill-#ef4444",
    "style-fill-#f59e0b",
    "style-fill-#ffd400",
    "style-fill-#22c55e",
    "style-fill-#06b6d4",
    "style-fill-#3b82f6",
    "style-fill-#8b5cf6",
    "style-fill-#ec4899",
];
