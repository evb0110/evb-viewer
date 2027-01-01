//! One answer to "may I do this now?". A control holds its action or the refusal of it, never
//! both, so what looks grey does nothing for the mouse, the keys and a screen reader alike.
use gpui::{
    App, ClickEvent, Global, InteractiveElement, MouseButton, SharedString,
    StatefulInteractiveElement, Window,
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
            if first_click(event.click_count()) {
                action(event, window, cx);
            } else {
                cx.stop_propagation();
            }
        })
    }
}

/// A replacement under the pointer must not inherit the rest of a multi-click.
pub fn first_click(count: usize) -> bool {
    count < 2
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
pub fn keep<E: InteractiveElement>(el: E) -> E {
    el.on_mouse_down(MouseButton::Left, |_, window, cx| {
        window.prevent_default();
        cx.stop_propagation();
    })
}

/// [`keep`] for a control that a screen reader hears as unavailable.
pub fn refuse<E: StatefulInteractiveElement>(el: E) -> E {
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

/// Application-supplied predicate checked before text fields accept edits (for example
/// while an update restart is sealing the session).
struct InputGate(fn(&App) -> bool);

impl Global for InputGate {}

/// Registers the application-wide input seal predicate checked by text fields.
pub fn set_input_gate(sealed: fn(&App) -> bool, cx: &mut App) {
    cx.set_global(InputGate(sealed));
}

/// True when the application has sealed text input globally.
pub fn input_sealed(cx: &App) -> bool {
    cx.try_global::<InputGate>()
        .is_some_and(|gate| (gate.0)(cx))
}

/// The hand cursor, for a control that leads to another page or program.
pub fn navigation_cursor<E: gpui::Styled>(element: E) -> E {
    element.cursor_pointer()
}

/// A whole key press: `simulate_keystrokes` never releases the key.
#[cfg(any(test, feature = "test-support"))]
pub fn activate_key(cx: &mut gpui::VisualTestContext, key: &str) {
    let keystroke =
        cx.update(|_, cx| gpui::Keystroke::parse_with_os(key, cx.platform_info().os).unwrap());
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
}
