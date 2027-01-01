//! One answer to "may I do this now?". A control holds its action or the refusal of it, never
//! both, so what looks grey does nothing for the mouse, the keys and a screen reader alike.
use gpui::{App, ClickEvent, SharedString, Window};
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
        ui::{Button, IconButton, switch::tests::activate_key},
    };
    use gpui::{
        AnyElement, Context, IntoElement, Modifiers, ParentElement as _, Render, TestAppContext,
        div,
    };

    type Draw = fn(Press) -> AnyElement;

    struct Host {
        draw: Draw,
        may: bool,
        ran: usize,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let press = Press::when(self.may, cx.listener(|host, _, _, _| host.ran += 1));
            div().child((self.draw)(press))
        }
    }

    /// Every control that takes a press: the mouse, Enter and Space each run it once, and none of
    /// them runs what is grey.
    #[gpui::test]
    fn what_is_grey_does_nothing(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let controls: [(&str, Draw); 2] = [
            ("words", |press| {
                Button::outline("words", "Words", Theme::new(false), 1.)
                    .press(press)
                    .into_any_element()
            }),
            ("icon-button:icon", |press| {
                IconButton::new("icon", "ph:x", "Icon")
                    .press(press)
                    .into_any_element()
            }),
        ];
        for (name, draw) in controls {
            for may in [true, false] {
                let (host, cx) = cx.add_window_view(|_, _| Host { draw, may, ran: 0 });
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
                assert_eq!(ran, if may { 3 } else { 0 }, "{name}, may: {may}");
            }
        }
    }
}
