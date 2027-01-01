//! [`Press`] on the real controls of the app.
use super::{Access, Press};
use crate::{
    shell::{settings::Settings, theme::Theme},
    ui::{
        Button, Checkbox, ChoiceRow, Disclosure, IconButton, NumberField, NumberFieldConfig,
        RadioCard, RadioCardGroup, SegmentOption, SegmentedControl, Select, SelectOption, Switch,
        number_field, select, switch::tests::activate_key,
    },
};
use gpui::{
    AnyElement, App, ClickEvent, Context, InteractiveElement as _, IntoElement, Modifiers,
    MouseButton, ParentElement as _, Render, StatefulInteractiveElement as _, TestAppContext,
    Window, div,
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
