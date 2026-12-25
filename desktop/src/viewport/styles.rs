//! The style controls: stroke width or text size, opacity and fill, for the next creations of the armed
//! tool or for the selected annotation, as the predecessor's style editor offers them
//! (`PdfAnnotationStyleEditor.vue`), with its defaults and ranges (`annotationDefaults.ts`).
//!
//! Tool defaults live in Settings. Restyling an existing selection instead edits only that document.
use super::{Viewer, editor::Tool, figures::Figure};
use crate::{
    history::annotations::Kind,
    pilot_edit::{
        AnnotationEdit,
        kinds::handles::{self, Frame},
    },
    shell::settings::{
        AnnotationStyles, STROKE_WIDTH_MAX, STROKE_WIDTH_MIN, Settings, TEXT_SIZE_MAX,
        TEXT_SIZE_MIN,
    },
    ui,
};
use gpui::{Context, Entity, Subscription, Window};
use serde_json::{Value, json};

mod entry;
pub(super) use entry::{Property, StyleEntry, StyleNumberField};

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

/// Ink draw thickness stepper sharing [`STROKE_WIDTH_MIN`]..=[`STROKE_WIDTH_MAX`].
const INK_WIDTH: Stepper = Stepper {
    field: "strokeWidth",
    label: "annotations.drawThickness",
    hint: None,
    less: WIDTH_LESS,
    more: WIDTH_MORE,
    min: STROKE_WIDTH_MIN,
    max: STROKE_WIDTH_MAX,
    step: 1.,
    percent: false,
};

/// Shape stroke width stepper sharing [`STROKE_WIDTH_MIN`]..=[`STROKE_WIDTH_MAX`].
const SHAPE_WIDTH: Stepper = Stepper {
    label: "annotations.stroke",
    step: 0.5,
    ..INK_WIDTH
};

/// The width field on a selection accepts the full range for both figures and ink.
const SELECTED_WIDTH: Stepper = Stepper { ..SHAPE_WIDTH };

/// Text size stepper sharing [`TEXT_SIZE_MIN`]..=[`TEXT_SIZE_MAX`] (`native/pdf-page-ops` bounds).
pub(super) const TEXT_SIZE: Stepper = Stepper {
    field: "fontSize",
    label: "annotations.textSize",
    min: TEXT_SIZE_MIN,
    max: TEXT_SIZE_MAX,
    ..INK_WIDTH
};

/// Selected FreeText boxes show the resize hint below the size field (`PdfAnnotationStyleEditor.vue`).
const SELECTED_TEXT_SIZE: Stepper = Stepper {
    hint: Some("annotations.textResizeHint"),
    ..TEXT_SIZE
};

const OPACITY: Stepper = Stepper {
    field: "opacity",
    label: "annotations.opacity",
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
        if let Some(note) = self.editor.label_draft() {
            let size = note.label_field("fontSize")?.as_f64()?;
            return Some(Controls {
                target: Target::Selected,
                read_only: false,
                has_color: true,
                steppers: vec![(SELECTED_TEXT_SIZE, Current::new(size), None)],
                fill: None,
                turn: None,
            });
        }
        if let Some(note) = self.editor.sticky_draft() {
            let read_only = note.annotation().fields.get("readOnly") == Some(&Value::Bool(true));
            return Some(Controls {
                target: Target::Selected,
                read_only,
                has_color: !read_only,
                steppers: vec![],
                fill: None,
                turn: None,
            });
        }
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

    /// Rotates the active image placement draft or selected rotatable annotations.
    pub(crate) fn rotate_selection(&mut self, degrees: f64, cx: &mut Context<Self>) {
        if let Some(draft) = self.editor.image.as_mut() {
            let page = self.document.as_ref().unwrap().pages[draft.page_index as usize];
            if let Some(patch) = Frame::of(draft, page).and_then(|frame| frame.turned(degrees)) {
                draft.fields.extend(patch);
                self.sync_picture(cx);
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
            Err(error) => self
                .editor
                .feedback_error("errors.annotation.update", &error),
        }
        cx.notify();
    }

    /// A stepper's press: the selected annotation's field, else the tool's default, one step on.
    pub(super) fn step_style(&mut self, control: &'static str, cx: &mut Context<Self>) {
        if self.editor.busy() && self.editor.label_draft().is_none() {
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
        if self.editor.busy() {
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
        if self.editor.composing() {
            self.restyle_label(field, value, cx);
            return;
        }
        let ids = self.editor.selected.clone();
        self.restyle_ids(&ids, field, value, cx);
    }

    fn restyle_ids(
        &mut self,
        ids: &[String],
        field: &'static str,
        value: Value,
        cx: &mut Context<Self>,
    ) {
        if ids.is_empty() {
            return;
        }
        let Some(mut edits) = self.document.as_ref().and_then(|doc| doc.edits.clone()) else {
            return;
        };
        match edits.change_selection(ids.iter().map(|id| {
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
            Err(error) => self
                .editor
                .feedback_error("errors.annotation.update", &error),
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
        let active_tool = self.editor.tool;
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
}

#[cfg(test)]
mod tests {
    use crate::{
        history::annotations::Kind,
        shell::settings::Settings,
        viewport::{
            editor::Tool,
            tab::{Panel, tests::editable_tab},
        },
    };
    use gpui::{Modifiers, MouseButton, point, px, size};
    use serde_json::json;

    #[gpui::test]
    fn an_armed_tools_slider_drags_while_an_annotation_is_selected(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("armed-tool-slider", cx);
        cx.simulate_resize(size(px(1024.), px(700.)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                let mut edits = viewer.edit_snapshot().unwrap().1;
                let rectangle = json!({
                    "tool": "rectangle",
                    "rect": { "left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2 },
                    "strokeColor": "#ef4444",
                    "strokeWidth": 2.0,
                    "opacity": 1.0,
                    "fill": null,
                });
                let id = edits.create(Kind::Shape, 0, rectangle).unwrap();
                viewer.commit_edits(edits, cx);
                viewer.arm(Tool::Draw, cx);
                viewer.editor.select(Some(id));
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let (bounds, before) = cx.read(|cx| {
            let (_, bounds) = view
                .read(cx)
                .style_buttons
                .iter()
                .find(|(id, _)| *id == "style-width-slider")
                .copied()
                .expect("the tool's width slider is shown");
            let styles = &cx.global::<Settings>().active.annotation_styles;
            (bounds, styles.ink_thickness)
        });
        let at = |share: f32| point(bounds.left() + bounds.size.width * share, bounds.center().y);
        cx.simulate_mouse_down(at(0.3), MouseButton::Left, Modifiers::none());
        for share in [0.5, 0.7, 0.9] {
            cx.simulate_mouse_move(at(share), MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        cx.simulate_mouse_up(at(0.9), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let width = cx
                .global::<Settings>()
                .active
                .annotation_styles
                .ink_thickness;
            assert!(width > 150., "dragged from {before} to {width}");
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}
