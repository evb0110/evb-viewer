//! A continuous slider: Stable's `AppSlider` on the library's slider.
//!
//! Feature code keeps an `Entity<Slider>`, renders it with [`slider`] and
//! subscribes to [`SliderChanged`] for live updates and [`SliderReleased`]
//! for the one undoable commit at the end of a gesture.

use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, IntoElement, SharedString, Styled as _,
    Subscription, Window,
};
use gpui_component::slider::{Slider as Base, SliderEvent, SliderState};

/// The bounds and step grid; values land on the grid counted from `min`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliderRange {
    pub min: f32,
    pub max: f32,
    pub step: f32,
}

/// The value moved. Emitted continuously during a drag, as Stable's
/// `update:modelValue`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliderChanged(pub f32);

/// A gesture ended: the pointer was released, or a key or an assistive
/// technology stepped the value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliderReleased(pub f32);

pub struct Slider {
    state: Entity<SliderState>,
    _events: Subscription,
}

impl EventEmitter<SliderChanged> for Slider {}
impl EventEmitter<SliderReleased> for Slider {}

impl Slider {
    pub fn new(range: SliderRange, value: f32, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let state = cx.new(|_| {
                SliderState::new()
                    .min(range.min)
                    .max(range.max)
                    .step(range.step)
                    .default_value(value.clamp(range.min, range.max))
            });
            let events = cx.subscribe(&state, |_, _, event: &SliderEvent, cx| match event {
                SliderEvent::Change(value) => cx.emit(SliderChanged(value.end())),
                SliderEvent::Release(value) => cx.emit(SliderReleased(value.end())),
            });
            Self {
                state,
                _events: events,
            }
        })
    }

    pub fn value(&self, cx: &App) -> f32 {
        self.state.read(cx).value().end()
    }

    /// Show a value set elsewhere, such as the selected annotation's. Emits
    /// nothing.
    pub fn set_value(&mut self, value: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            let value = value.clamp(state.min_value(), state.max_value());
            state.set_value(value, window, cx);
        });
    }

    #[cfg(test)]
    pub(super) fn step_for_test(
        &mut self,
        delta: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state
            .update(cx, |state, cx| state.step_thumb(false, delta, window, cx));
    }
}

/// The slider element. `label` is its localized accessible name.
pub fn slider(
    slider: &Entity<Slider>,
    label: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    let theme = Theme::new(
        cx.try_global::<Settings>()
            .is_some_and(|settings| settings.active.dark),
    );
    // Stable: the fill and the thumb in the text colour over a pale track.
    Base::new(&slider.read(cx).state)
        .accessibility_label(label)
        .bg(theme.text)
        .text_color(theme.text)
}

/// Renders a slider with a transparent fill over a custom track (e.g. HSL
/// gradient bars inside [`super::color_picker`]).
pub(super) fn slider_over_track(
    slider: &Entity<Slider>,
    label: impl Into<SharedString>,
    thumb: gpui::Hsla,
    cx: &App,
) -> impl IntoElement {
    Base::new(&slider.read(cx).state)
        .accessibility_label(label)
        .flex_1()
        .bg(gpui::transparent_black())
        .text_color(thumb)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, div};
    use std::{cell::RefCell, rc::Rc};

    #[gpui::test]
    fn a_key_step_changes_then_releases_on_the_grid(cx: &mut TestAppContext) {
        let range = SliderRange {
            min: 0.5,
            max: 12.0,
            step: 0.5,
        };
        let slider = cx.update(|cx| Slider::new(range, 20.0, cx));
        assert_eq!(cx.read(|cx| slider.read(cx).value(cx)), 12.0);

        let seen = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let changed = seen.clone();
            cx.subscribe(&slider, move |_, SliderChanged(v), _| {
                changed.borrow_mut().push(("change", *v))
            })
            .detach();
            let released = seen.clone();
            cx.subscribe(&slider, move |_, SliderReleased(v), _| {
                released.borrow_mut().push(("release", *v))
            })
            .detach();
        });

        let (_, cx) = cx.add_window_view(|_, _| EmptyView);
        let state = cx.read(|cx| slider.read(cx).state.clone());
        cx.update(|window, cx| {
            slider.update(cx, |slider, cx| slider.set_value(3.0, window, cx));
            state.update(cx, |state, cx| state.step_thumb(false, -0.5, window, cx));
        });
        assert_eq!(cx.read(|cx| slider.read(cx).value(cx)), 2.5);
        assert_eq!(*seen.borrow(), [("change", 2.5), ("release", 2.5)]);
    }

    struct EmptyView;

    impl gpui::Render for EmptyView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }
}
