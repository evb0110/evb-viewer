//! [`Press`] on the real controls of the app.
use super::Press;
use crate::{
    shell::{settings::Settings, theme::Theme},
    ui::{
        Button, Checkbox, ChoiceRow, Disclosure, IconButton, RadioCard, RadioCardGroup,
        SegmentOption, SegmentedControl, Switch, switch::tests::activate_key,
    },
};
use gpui::{
    AnyElement, ClickEvent, Context, IntoElement, Modifiers, ParentElement as _, Render,
    TestAppContext, Window, div,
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
/// them runs what is grey. A choice leaves the keys to its
/// list, where the chosen one has them.
#[gpui::test]
fn what_is_grey_does_nothing(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        crate::ui::install(cx);
    });
    let controls: [(&str, usize, Draw); 8] = [
        ("words", 3, |press| {
            Button::outline("words", "Words", Theme::new(false), 1.)
                .press(press)
                .into_any_element()
        }),
        ("icon-button:icon", 3, |press| {
            IconButton::new("icon", "ph:x", "Icon")
                .press(press)
                .into_any_element()
        }),
        ("switch", 3, |press| {
            Switch::new("switch", false)
                .label("Switch")
                .press(of(press))
                .into_any_element()
        }),
        ("check", 3, |press| {
            Checkbox::new("check", false)
                .press(of(press))
                .into_any_element()
        }),
        ("section-trigger", 3, |press| {
            Disclosure::with("section", "Section", false, of(press)).into_any_element()
        }),
        ("choice", 1, |press| {
            ChoiceRow::new("choice", "Choice", false, press).into_any_element()
        }),
        ("segments-1", 1, |press| {
            let options = [0, 1].map(|value| SegmentOption::new(value, "Segment"));
            SegmentedControl::new("segments", "Segments", options.into(), 0)
                .press(of(press))
                .into_any_element()
        }),
        ("cards-1", 1, |press| {
            let cards = [0, 1].map(|value| RadioCard::new(value, "Card"));
            RadioCardGroup::new("cards", "Cards", cards.into(), Some(0))
                .press(of(press))
                .into_any_element()
        }),
    ];
    for (name, runs, draw) in controls {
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
            assert_eq!(ran, if may { runs } else { 0 }, "{name}, may: {may}");
        }
    }
}
