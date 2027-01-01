//! A group of options of which one is chosen. It is one stop of Tab: the arrows, Home and End
//! choose another option, passing over the refused ones; Space and Enter choose the one that has
//! the focus. What an option looks like is left to its caller.
use crate::press::{Press, refuse};
use gpui::{
    App, Div, ElementId, FocusHandle, InteractiveElement, KeyDownEvent, MouseButton, Role,
    SharedString, Stateful, StatefulInteractiveElement, Toggled, Window, prelude::FluentBuilder,
};
use std::rc::Rc;

/// Who holds the focus of a group.
#[derive(Clone, Default)]
pub enum GroupFocus {
    /// Each option its own.
    #[default]
    Options,
    /// Each option one of these, because the caller moves the focus into the group itself.
    Given(Rc<[FocusHandle]>),
    /// A surface around the group, which also takes the keys. The chosen option shows the ring
    /// while this is true.
    Surface(FocusHandle, bool),
}

pub struct Radios<T> {
    values: Rc<[T]>,
    refused: Rc<[bool]>,
    handles: Rc<[FocusHandle]>,
    surface: Option<bool>,
    chosen: Option<usize>,
    /// The option Tab stops at: the chosen one, or else the first that can be chosen.
    pub(crate) stop: Option<usize>,
    press: Press<T>,
}

impl<T: 'static> Radios<T> {
    /// Each option with whether it is refused.
    pub fn new(
        id: &ElementId,
        options: impl IntoIterator<Item = (T, bool)>,
        chosen: Option<usize>,
        press: Press<T>,
        focus: GroupFocus,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let (values, mut refused): (Vec<T>, Vec<bool>) = options.into_iter().unzip();
        if press.refused() {
            refused.fill(true);
        }
        let open = |ix: &usize| refused.get(*ix) == Some(&false);
        let stop = (chosen.filter(open)).or_else(|| (0..refused.len()).find(open));
        let handles = (0..values.len()).map(|ix| {
            let handle = match &focus {
                GroupFocus::Surface(surface, _) => return surface.clone(),
                GroupFocus::Given(handles) => handles[ix].clone(),
                GroupFocus::Options => {
                    let key = (id.clone(), SharedString::from(format!("focus-{ix}")));
                    let state = window.use_keyed_state(key, cx, |_, cx| cx.focus_handle());
                    state.read(cx).clone()
                }
            };
            handle.tab_stop(stop == Some(ix))
        });
        Self {
            handles: handles.collect(),
            surface: match focus {
                GroupFocus::Surface(_, active) => Some(active),
                _ => None,
            },
            values: values.into(),
            refused: refused.into(),
            chosen,
            stop,
            press,
        }
    }

    pub fn refused(&self, ix: usize) -> bool {
        self.refused[ix]
    }

    /// Whether the option shows the ring of the keyboard.
    pub fn ring(&self, ix: usize, window: &Window) -> bool {
        self.surface
            .is_none_or(|active| active && self.chosen == Some(ix))
            && !self.refused[ix]
            && self.handles[ix].is_focused(window)
            && window.last_input_was_keyboard()
    }

    /// Makes `el` the option `ix`, called `label` by a screen reader.
    pub fn option(
        &self,
        ix: usize,
        label: impl Into<SharedString>,
        el: Stateful<Div>,
    ) -> Stateful<Div> {
        let (chosen, surface) = (self.chosen, self.surface);
        let (values, handles) = (self.values.clone(), self.handles.clone());
        let (refused, press) = (self.refused.clone(), self.press.clone());
        let el = el
            .role(Role::RadioButton)
            .aria_label(label)
            .aria_selected(chosen == Some(ix))
            .aria_toggled(Toggled::from(chosen == Some(ix)))
            .when(surface.is_none(), |el| el.track_focus(&self.handles[ix]));
        if refused[ix] {
            return refuse(el);
        }
        let choose = move |ix: usize, window: &mut Window, cx: &mut App| {
            window.focus(&handles[ix], cx);
            // A surface can hold another choice beside this one, such as a button.
            if chosen != Some(ix) || surface.is_some() {
                press.go(&values[ix], window, cx);
            }
        };
        let on_key = choose.clone();
        el.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(move |_, window, cx| choose(ix, window, cx))
            .when(surface == Some(true) && chosen == Some(ix), |el| {
                el.aria_active_descendant()
            })
            .when(surface.is_none(), |el| {
                el.on_key_down(move |event: &KeyDownEvent, window, cx| {
                    if event.keystroke.modifiers.modified() {
                        return;
                    }
                    let next = match event.keystroke.key.as_str() {
                        "space" | "enter" => Some(ix),
                        key => key_target(key, ix, &refused),
                    };
                    if let Some(next) = next {
                        cx.stop_propagation();
                        on_key(next, window, cx);
                    }
                })
            })
    }
}

/// The option a navigation key moves to in a list of options, passing over the refused ones.
fn key_target(key: &str, current: usize, refused: &[bool]) -> Option<usize> {
    let len = refused.len();
    let open = |index: &usize| !refused[*index];
    match key {
        "right" | "down" => (1..=len).map(|step| (current + step) % len).find(open),
        "left" | "up" => (1..=len)
            .map(|step| (current + len - step) % len)
            .find(open),
        "home" => (0..len).find(open),
        "end" => (0..len).rev().find(open),
        _ => None,
    }
}
