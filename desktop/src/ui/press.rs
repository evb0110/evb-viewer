//! One answer to "may I do this now?". A control holds its action or the refusal of it, never
//! both, so what looks grey does nothing for the mouse, the keys and a screen reader alike.
use gpui::{
    App, ClickEvent, InteractiveElement, MouseButton, SharedString, StatefulInteractiveElement,
    Window,
};
use std::rc::Rc;

type Action<V> = Rc<dyn Fn(&V, &mut Window, &mut App)>;

/// What a press does. `V` is what the action gets: the click, or the new value of a switch.
pub enum Press<V = ClickEvent> {
    Run(Action<V>),
    /// With the reason, where the reader cannot see it.
    Refused(Option<SharedString>),
}

impl<V> Press<V> {
    pub fn run(action: impl Fn(&V, &mut Window, &mut App) + 'static) -> Self {
        Self::Run(Rc::new(action))
    }

    pub fn when(may: bool, action: impl Fn(&V, &mut Window, &mut App) + 'static) -> Self {
        if may {
            Self::run(action)
        } else {
            Self::Refused(None)
        }
    }

    /// [`Self::when`] for an action that does not ask how it was pressed.
    pub fn task(may: bool, action: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self::when(may, move |_, window, cx| action(window, cx))
    }

    pub fn refused(&self) -> bool {
        matches!(self, Self::Refused(_))
    }

    pub fn go(&self, value: &V, window: &mut Window, cx: &mut App) {
        if let Self::Run(action) = self {
            action(value, window, cx);
        }
    }
}

impl Press {
    /// [`Self::when`] for a button whose row disappears with the press: the rest of a double
    /// click must not reach the button that moves under the pointer.
    pub fn once(may: bool, action: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        Self::when(may, move |event, window, cx| {
            if super::icon_button::first_click(event.click_count()) {
                action(event, window, cx);
            } else {
                cx.stop_propagation();
            }
        })
    }
}

impl<V> Clone for Press<V> {
    fn clone(&self) -> Self {
        match self {
            Self::Run(action) => Self::Run(action.clone()),
            Self::Refused(reason) => Self::Refused(reason.clone()),
        }
    }
}

/// A grey control keeps the press of the mouse, so nothing behind it acts and the keyboard stays
/// where it is. The wheel, the hover and the tooltip go on.
pub(super) fn keep<E: InteractiveElement>(el: E) -> E {
    el.on_mouse_down(MouseButton::Left, |_, window, cx| {
        window.prevent_default();
        cx.stop_propagation();
    })
}

/// [`keep`] for a control that a screen reader hears as unavailable.
pub(super) fn refuse<E: StatefulInteractiveElement>(el: E) -> E {
    keep(el).a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
}

/// Whether a reader may change a field. What is read-only can still be selected and copied.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Access {
    #[default]
    Edit,
    ReadOnly,
}

impl Access {
    pub fn when(may: bool) -> Self {
        if may { Self::Edit } else { Self::ReadOnly }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        shell::{settings::Settings, theme::Theme},
        ui::{
            Button, Checkbox, ChoiceRow, Disclosure, IconButton, NumberField, NumberFieldConfig,
            RadioCard, RadioCardGroup, SegmentOption, SegmentedControl, Select, SelectOption,
            Switch, number_field, select, switch::tests::activate_key,
        },
    };
    use gpui::{
        AnyElement, Context, IntoElement, Modifiers, ParentElement as _, Render, TestAppContext,
        div,
    };

    type Draw = fn(Press, &mut App) -> AnyElement;

    struct Host {
        draw: Draw,
        may: bool,
        ran: usize,
        behind: usize,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let press = Press::when(self.may, cx.listener(|host, _, _, _| host.ran += 1));
            div()
                .id("row")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|host, _, _, _| host.behind += 1),
                )
                .on_click(cx.listener(|host, _, _, _| host.behind += 1))
                .child((self.draw)(press, cx))
        }
    }

    /// The press for a control that gives its new value.
    fn of<V: 'static>(press: Press) -> Press<V> {
        match press {
            Press::Run(action) => {
                Press::run(move |_, window, cx| action(&ClickEvent::default(), window, cx))
            }
            Press::Refused(reason) => Press::Refused(reason),
        }
    }

    /// Every control that takes a press: the mouse, Enter and Space each run it once, and none of
    /// them runs what is grey, nor the row behind it. A choice leaves the keys to its list, where
    /// the chosen one has them. A select and a number field are only asked here when grey.
    #[gpui::test]
    fn what_is_grey_does_nothing(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let controls: [(&str, usize, Draw); 10] = [
            ("words", 3, |press, _| {
                Button::outline("words", "Words", Theme::new(false), 1.)
                    .press(press)
                    .into_any_element()
            }),
            ("icon-button:icon", 3, |press, _| {
                IconButton::new("icon", "ph:x", "Icon")
                    .press(press)
                    .into_any_element()
            }),
            ("switch", 3, |press, _| {
                Switch::new("switch", false)
                    .label("Switch")
                    .press(of(press))
                    .into_any_element()
            }),
            ("check", 3, |press, _| {
                Checkbox::new("check", false)
                    .press(of(press))
                    .into_any_element()
            }),
            ("section-trigger", 3, |press, _| {
                Disclosure::with("section", "Section", false, of(press)).into_any_element()
            }),
            ("choice", 1, |press, _| {
                ChoiceRow::new("choice", "Choice", false, press).into_any_element()
            }),
            ("segments-1", 1, |press, _| {
                let options = [0, 1].map(|value| SegmentOption::new(value, "Segment"));
                SegmentedControl::new("segments", "Segments", options.into(), 0)
                    .press(of(press))
                    .into_any_element()
            }),
            ("cards-1", 1, |press, _| {
                let cards = [0, 1].map(|value| RadioCard::new(value, "Card"));
                RadioCardGroup::new("cards", "Cards", cards.into(), Some(0))
                    .press(of(press))
                    .into_any_element()
            }),
            ("select", 0, |press, cx| {
                let entity = Select::new(vec![SelectOption::new(0, "One")], Some(0), cx);
                let access = Access::when(!press.refused());
                div()
                    .debug_selector(|| "select".into())
                    .child(select(&entity, "select", "Select", cx).access(access))
                    .into_any_element()
            }),
            ("number", 0, |press, cx| {
                let config = NumberFieldConfig::default();
                let entity = NumberField::new(config, Some(1.), "Number", cx);
                number_field(&entity, "number", "Number", "Less", "More", cx)
                    .access(Access::when(!press.refused()))
                    .into_any_element()
            }),
        ];
        for (name, runs, draw) in controls {
            for may in [true, false] {
                let (host, cx) = cx.add_window_view(|_, _| Host {
                    draw,
                    may,
                    ran: 0,
                    behind: 0,
                });
                let show = |cx: &mut gpui::VisualTestContext| {
                    cx.update(|window, cx| window.draw(cx).clear(cx));
                };
                show(cx);
                let center = cx.debug_bounds(name).unwrap().center();
                cx.simulate_click(center, Modifiers::none());
                cx.update(|window, cx| window.focus_next(cx));
                for key in ["enter", "space"] {
                    show(cx);
                    activate_key(cx, key);
                }
                let ran = host.read_with(cx, |host, _| host.ran);
                assert_eq!(ran, if may { runs } else { 0 }, "{name}, may: {may}");
                let behind = host.read_with(cx, |host, _| host.behind);
                assert!(may || behind == 0, "{name} let the press through");
            }
        }
    }
}
