//! The one button with words on it. Its look, sizes, states and ring are here and nowhere else;
//! the caller says what it is for and gives the theme and the scale.
//!
//! The dialog's footer buttons are the model, since readers meet them most.
use super::{ControlStates as _, Held, Press, TooltipExt as _, motion, state::focus_ring, tokens};
use crate::shell::theme::{KeyboardControl as _, Theme};
use gpui::{
    App, ClickEvent, ElementId, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Pixels, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
    relative,
};

/// Height, side padding, text and icon.
const NORMAL: (f32, f32, f32, f32) = (
    tokens::CONTROL_HEIGHT_SM,
    tokens::SPACE_6XL,
    tokens::FONT_SIZE_SM,
    tokens::CONTROL_ICON_SM,
);
const SMALL: (f32, f32, f32, f32) = (
    tokens::CONTROL_HEIGHT_XS,
    tokens::SPACE_3XL,
    tokens::FONT_SIZE_XS,
    tokens::ICON_SIZE_XS,
);
const GAP: f32 = tokens::SPACE_LG;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ButtonLook {
    /// What the page or dialog is for.
    Primary,
    Outline,
    /// Words alone until the pointer comes.
    Quiet,
    /// Loses work or data.
    Danger,
    /// The same as a side choice, such as Don't Save.
    QuietDanger,
}

impl ButtonLook {
    fn weight(self) -> FontWeight {
        match self {
            Self::Primary | Self::Danger => FontWeight::SEMIBOLD,
            Self::Outline | Self::Quiet | Self::QuietDanger => FontWeight::MEDIUM,
        }
    }
}

#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: SharedString,
    look: ButtonLook,
    theme: Theme,
    scale: f32,
    small: bool,
    wide: bool,
    icon: Option<&'static str>,
    trailing: Option<&'static str>,
    icon_only: bool,
    truncated: bool,
    aria_label: Option<SharedString>,
    tooltip: Option<SharedString>,
    opens: Option<bool>,
    focus: Option<FocusHandle>,
    hosted: Option<bool>,
    navigates: bool,
    stops: bool,
    place: bool,
    press: Press,
}

impl Button {
    /// The id is also the selector of tests.
    pub fn new(
        look: ButtonLook,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        theme: Theme,
        scale: f32,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            look,
            theme,
            scale,
            small: false,
            wide: false,
            icon: None,
            trailing: None,
            icon_only: false,
            truncated: false,
            aria_label: None,
            tooltip: None,
            opens: None,
            focus: None,
            hosted: None,
            navigates: false,
            stops: false,
            place: false,
            press: Press::Refused(None),
        }
    }

    pub fn primary(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        theme: Theme,
        scale: f32,
    ) -> Self {
        Self::new(ButtonLook::Primary, id, label, theme, scale)
    }

    pub fn outline(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        theme: Theme,
        scale: f32,
    ) -> Self {
        Self::new(ButtonLook::Outline, id, label, theme, scale)
    }

    pub fn quiet(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        theme: Theme,
        scale: f32,
    ) -> Self {
        Self::new(ButtonLook::Quiet, id, label, theme, scale)
    }

    /// How wide a button of the normal size gets, for a bar that decides what fits.
    /// `words` measures its label.
    pub fn width(
        look: ButtonLook,
        icons: u8,
        scale: f32,
        words: impl FnOnce(Pixels, FontWeight) -> f32,
    ) -> f32 {
        let (_, side, text, icon) = NORMAL;
        let rest = 2. * side + f32::from(icons) * (icon + GAP);
        2. + rest * scale + words(px(text * scale), look.weight())
    }

    /// 24 px high instead of 32.
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    /// Takes the whole width of its place.
    pub fn wide(mut self) -> Self {
        self.wide = true;
        self
    }

    /// Before the words.
    pub fn icon(mut self, icon: impl Into<Option<&'static str>>) -> Self {
        self.icon = icon.into();
        self
    }

    /// After the words.
    pub fn trailing(mut self, icon: &'static str) -> Self {
        self.trailing = Some(icon);
        self
    }

    /// In a narrow place the icon stays and the words move to the tooltip.
    pub fn icon_only(mut self, icon_only: bool) -> Self {
        self.icon_only = icon_only;
        self
    }

    /// Cuts the words off instead of wrapping them: for a name of any length.
    pub fn truncated(mut self) -> Self {
        self.truncated = true;
        self
    }

    /// The spoken name, where the words alone are too short.
    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    /// It opens a menu or a panel, which is open now or not.
    pub fn opens(mut self, open: bool) -> Self {
        self.opens = Some(open);
        self
    }

    pub fn focus_handle(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    /// The dialog or panel around it keeps the focus and says which button Enter presses. The
    /// ring shows it only to a reader who uses the keyboard.
    pub fn hosted(mut self, ringed: bool) -> Self {
        self.hosted = Some(ringed);
        self
    }

    /// It leads to another page or program.
    pub fn navigates(mut self) -> Self {
        self.navigates = true;
        self
    }

    /// It stops a running task: see [`super::stop_place`].
    pub fn stops(mut self, stops: bool) -> Self {
        self.stops = stops;
        self
    }

    /// Only holds the place of a button that comes later, so that nothing moves then.
    pub fn place(mut self) -> Self {
        self.place = true;
        self
    }

    /// For the pointer, Enter, Space and screen readers alike. A refused press is grey in its
    /// place; without one the button is grey.
    pub fn press(mut self, press: Press) -> Self {
        self.press = press;
        self
    }

    pub fn on_click(self, action: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.press(Press::run(action))
    }
}

impl RenderOnce for Button {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let s = |value: f32| px(value * self.scale);
        let (fill, ink, hover) = match self.look {
            ButtonLook::Primary => (Some(theme.primary), theme.on_primary, theme.primary_hover),
            ButtonLook::Danger => (Some(theme.error), theme.on_error, theme.error.opacity(0.9)),
            ButtonLook::QuietDanger => (None, theme.error, theme.error.opacity(0.1)),
            ButtonLook::Outline | ButtonLook::Quiet => (None, theme.text, theme.row.hover),
        };
        let edge = if self.look == ButtonLook::Outline {
            theme.strong_border
        } else {
            gpui::transparent_black()
        };
        let (height, side, text, icon_size) = if self.small { SMALL } else { NORMAL };
        let ring = focus_ring(theme, self.scale, fill.map(|_| ink));
        let held = match self.opens {
            Some(true) => Held::Open,
            _ => Held::Off,
        };
        let refused = self.press.refused();
        let name = self.aria_label.unwrap_or_else(|| self.label.clone());
        let reason = match &self.press {
            Press::Refused(reason) => reason.clone(),
            Press::Run(_) => None,
        };
        let tooltip = reason.or(self.tooltip);
        let description = tooltip.clone().filter(|text| *text != name);
        let tooltip = tooltip.or_else(|| self.icon_only.then(|| name.clone()));
        let icon = |name| motion::icon(name, s(icon_size), ink);
        let selector = self.id.to_string();
        let el = div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(s(GAP))
            .max_w_full()
            .min_h(s(height))
            .when(self.wide, |el| el.w_full())
            .map(|el| match self.icon_only {
                true => el.w(s(height)),
                false => el.px(s(side)).py(s(tokens::SPACE_3XS)),
            })
            .rounded(s(tokens::CONTROL_RADIUS))
            .border_1()
            .border_color(edge)
            .text_size(s(text))
            .line_height(relative(tokens::LINE_HEIGHT_TEXT))
            .font_weight(self.look.weight())
            .text_color(ink)
            .children(self.icon.map(icon))
            .when(!self.icon_only, |el| {
                let words = div().min_w_0().text_center();
                let words = words.when(self.truncated, |words| words.truncate());
                el.child(words.child(self.label))
            })
            .children(self.trailing.map(icon));
        if self.place {
            return el.invisible();
        }
        let el = el
            .debug_selector(|| selector)
            .role(Role::Button)
            .aria_label(name)
            .when_some(description, |el, text| el.aria_description(text))
            .when_some(self.opens, |el, open| el.aria_expanded(open))
            .when(self.hosted == Some(true), |el| el.aria_active_descendant())
            .when(self.navigates && !refused, super::navigation_cursor)
            .when_some(fill, |el, fill| el.bg(fill))
            .children(self.stops.then_some(super::stop_place::StopPlace))
            .when_some(tooltip, |el, tooltip| el.app_tooltip(tooltip, ""));
        let el = match self.hosted {
            // A press on the panel around it may move that choice before the click comes.
            Some(ringed) => el
                .when(ringed && window.last_input_was_keyboard(), |el| {
                    el.shadow(ring)
                })
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            // A focused button that turns grey keeps the focus; Tab skips it from then on.
            None => el
                .when_some(self.focus, |el, focus| el.track_focus(&focus))
                .focusable()
                .tab_stop(!refused)
                .focus_visible(move |style| style.shadow(ring)),
        };
        let Press::Run(action) = self.press else {
            return el
                .opacity(tokens::OPACITY_DISABLED)
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
        };
        match self.look {
            ButtonLook::Outline | ButtonLook::Quiet => el.control_states(theme.row, held),
            _ => el.hover(move |style| style.bg(hover)),
        }
        .keeps_press_keys()
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(move |event, window, cx| action(event, window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::settings::Settings;
    use gpui::{Context, KeyDownEvent, KeyUpEvent, Keystroke, Render, TestAppContext};

    struct Host {
        focus: FocusHandle,
        disabled: bool,
        pressed: usize,
        reached_the_form: usize,
        hosted: bool,
        pressed_the_panel: usize,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .flex()
                .on_key_down(cx.listener(|host, _, _, _| host.reached_the_form += 1))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|host, _, _, _| host.pressed_the_panel += 1),
                )
                .child(
                    Button::primary("go", "Go", Theme::new(false), 1.)
                        .focus_handle(&self.focus)
                        .when(self.hosted, |button| button.hosted(true))
                        .press(Press::when(
                            !self.disabled,
                            cx.listener(|host, _: &ClickEvent, _, _| host.pressed += 1),
                        )),
                )
        }
    }

    /// Holding Enter presses once, the form around the button never sees the key, a grey button
    /// leaves it to the form, a panel that hosts the button does not hear the mouse on it, and the ring moves nothing.
    #[gpui::test]
    fn the_keyboard_presses_once_and_its_ring_moves_nothing(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            focus: cx.focus_handle(),
            disabled: false,
            pressed: 0,
            reached_the_form: 0,
            hosted: false,
            pressed_the_panel: 0,
        });
        let bounds = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.debug_bounds("go").unwrap()
        };
        let before = bounds(cx);
        cx.update(|window, cx| {
            let focus = host.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        for (disabled, pressed, reached) in [(false, 2, 0), (true, 2, 6)] {
            host.update(cx, |host, cx| {
                host.disabled = disabled;
                cx.notify();
            });
            for key in ["enter", "space"] {
                assert_eq!(bounds(cx), before);
                let keystroke = Keystroke::parse(key).unwrap();
                for is_held in [false, true, true] {
                    cx.simulate_event(KeyDownEvent {
                        keystroke: keystroke.clone(),
                        is_held,
                        prefer_character_input: false,
                    });
                }
                cx.simulate_event(KeyUpEvent { keystroke });
            }
            host.read_with(cx, |host, _| {
                assert_eq!((host.pressed, host.reached_the_form), (pressed, reached));
            });
        }
        host.update(cx, |host, cx| {
            (host.disabled, host.hosted) = (false, true);
            cx.notify();
        });
        let center = bounds(cx).center();
        cx.simulate_click(center, gpui::Modifiers::none());
        host.read_with(cx, |host, _| {
            assert_eq!((host.pressed, host.pressed_the_panel), (3, 0));
        });
    }
}
