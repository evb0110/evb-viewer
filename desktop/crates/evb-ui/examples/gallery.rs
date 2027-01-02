//! Every part of the crate in every state, in a program that knows no application:
//! `cargo run -p evb-ui --example gallery`, from `desktop/`.
use evb_ui::{
    ControlStates as _, Held, KeyboardControl as _, Look, Press, StateColors, Theme,
    button::{Button, ButtonLook},
    checkbox::{Checkbox, CheckboxState},
    choice::{Badge, BadgeTone, BadgeVariant, ChoiceRow, RadioCard, RadioCardGroup, RadioGroup},
    contrast,
    disclosure::Disclosure,
    handle,
    icon_button::IconButton,
    list_bar, motion, panel,
    progress_bar::{ProgressBar, ProgressBarVariant},
    sash::{Sash, SashAdjacent, SashPanel},
    scroll_x, scroll_y,
    segmented::{SegmentOption, SegmentedControl},
    swatch::swatch,
    switch::Switch,
    tokens,
};
use gpui::{
    App, AssetSource, Axis, Context, CursorStyle, Div, Hsla, KeyDownEvent, Pixels, Render, Role,
    SharedString, UniformListScrollHandle, Window, canvas, div, point, prelude::*, px, rgb, svg,
    uniform_list,
};
use std::{borrow::Cow, cell::Cell, ops::Range, rc::Rc};

/// The pictures the parts ask for by name. An application brings its own.
struct Icons;

impl AssetSource for Icons {
    fn load(&self, name: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let path = match name {
            "ph:check" => "M3 8l4 4 7-8",
            "ph:caret-right" => "M6 3l5 5-5 5",
            "ph:circle-notch" => "M8 2a6 6 0 1 0 6 6",
            _ => return Ok(None),
        };
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path fill="none" stroke="#000" stroke-width="2" d=""##;
        Ok(Some(format!("{svg}{path}\"/></svg>").into_bytes().into()))
    }

    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

struct Gallery {
    focus: gpui::FocusHandle,
    rows: UniformListScrollHandle,
    chosen: usize,
    open: bool,
    height: Rc<Cell<Pixels>>,
    edge: f32,
}

fn line(name: &'static str) -> Div {
    let line = div().flex().flex_wrap().items_center().gap_3();
    line.child(div().w(px(70.)).child(name))
}

/// Each way a control can rest. The pointer, a press and Tab show the others.
fn states(name: &'static str, states: StateColors, surface: Hsla, theme: Theme) -> Div {
    let held = [("off", Held::Off), ("open", Held::Open), ("on", Held::On)];
    line(name).bg(surface).children(held.map(|(word, held)| {
        let control = div().id((name, held as usize)).px_2();
        let control = control.rounded(px(tokens::CONTROL_RADIUS)).child(word);
        control
            .control_states(states, held)
            .keyboard_control(Role::Button, theme)
    }))
}

fn swatches(theme: Theme) -> Div {
    let fills = [Some(rgb(0xf5c518).into()), Some(rgb(0x1d4ed8).into()), None];
    line("swatches").children(
        (0..6)
            .map(|at| swatch(("swatch", at), fills[at % 3], at > 2, px(20.), theme).tab_stop(true)),
    )
}

fn handles(theme: Theme) -> Div {
    let (center, accent, zero) = (
        point(px(20.), px(20.)),
        theme.primary,
        point(px(0.), px(0.)),
    );
    let cursor = CursorStyle::ResizeUpLeftDownRight;
    let element = handle::element("handle", center, zero, cursor, accent);
    let paint = move |area: gpui::Bounds<Pixels>, (), window: &mut Window, _: &mut App| {
        for (x, hovered) in [(20., false), (60., true)] {
            handle::paint(window, area.origin + point(px(x), px(20.)), accent, hovered);
        }
    };
    line("handles")
        .child(div().relative().size(px(40.)).child(element))
        .child(canvas(|_, _, _| (), paint).w(px(80.)).h(px(40.)))
        .child(handle::rotate_visual(accent))
}

fn form(theme: Theme) -> Div {
    let row = |stacked| {
        let id = ("colour", stacked as usize);
        let control = swatch(id, Some(theme.primary), false, px(18.), theme).into_any_element();
        panel::setting_row(stacked, "Colour".into_any_element(), control, 1.)
    };
    let form = panel::section(&theme, 1.).w(px(280.));
    let form = form.child(panel::title(&theme, 1.).child("A section"));
    line("panel").child(form.child(row(false)).child(row(true)))
}

fn badges() -> Div {
    use BadgeTone::{Error, Info, Neutral, Primary, Success, Warning};
    use BadgeVariant::{Outline, Soft, Solid, Subtle};
    line("badges").children(
        [Subtle, Soft, Solid, Outline]
            .into_iter()
            .flat_map(|variant| {
                let tones = [Primary, Neutral, Success, Info, Warning, Error];
                tones.map(|tone| Badge::new("Badge").tone(tone).variant(variant))
            }),
    )
}

fn buttons(theme: Theme) -> Div {
    use ButtonLook::{Danger, Outline, Primary, Quiet, QuietDanger};
    let looks = [Primary, Outline, Quiet, Danger, QuietDanger];
    line("buttons")
        .children(looks.into_iter().enumerate().flat_map(|(at, look)| {
            let button = |kind| Button::new(look, (kind, at), "Button", theme, 1.);
            [
                button("button").on_click(|_, _, _| ()),
                button("small").small().on_click(|_, _, _| ()),
                button("refused").icon("ph:check"),
            ]
        }))
        .children((0..3_usize).map(|at| {
            let button = IconButton::new(("icon", at), "ph:check", "Icon button").pressed(at == 1);
            button.press(Press::when(at < 2, |_, _, _| ()))
        }))
}

fn progress() -> Div {
    use ProgressBarVariant::{Edge, Inline, Wide};
    let bar = |at, variant, value| {
        let bar = ProgressBar::new(("progress", at), "Progress").variant(variant);
        div().w(px(90.)).child(bar.value(value))
    };
    let bars = [Inline, Wide, Edge].into_iter().enumerate();
    line("progress").children(
        bars.flat_map(|(at, kind)| [bar(2 * at, kind, None), bar(2 * at + 1, kind, Some(0.4))]),
    )
}

fn frame(theme: Theme, part: impl IntoElement) -> Div {
    let frame = div().relative().w(px(170.)).h(px(120.)).border_1();
    frame.border_color(theme.border).child(part)
}

impl Gallery {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let (rows, height) = (UniformListScrollHandle::new(), Rc::default());
        Self {
            focus,
            rows,
            chosen: 0,
            open: false,
            height,
            edge: 80.,
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "d" => {
                let dark = !Look::of(cx).dark;
                cx.set_global(Look {
                    dark,
                    ..Look::of(cx)
                });
            }
            "c" => {
                contrast::set((!contrast::active()).then_some(contrast::AQUATIC));
            }
            "tab" => window.focus_next(cx),
            _ => return,
        }
        cx.refresh_windows();
    }

    fn motion(&self, theme: Theme, cx: &mut Context<Self>) -> Div {
        let caret = motion::caret(svg().size(px(14.)).text_color(theme.text), self.open);
        let bar = motion::sweep(theme.border, theme.primary, px(3.), true);
        let unfold = div().id("unfold").control_states(theme.bar, self.open);
        let toggle = cx.listener(|this, _, _, cx| {
            this.open = !this.open;
            cx.notify();
        });
        let body = || div().p_2().bg(theme.bg_muted).child("Opened");
        line("motion")
            .child(motion::icon("ph:circle-notch", px(16.), theme.text))
            .child(div().w(px(120.)).h(px(6.)).overflow_hidden().child(bar))
            .child(
                unfold
                    .keyboard_control(Role::Button, theme)
                    .child(caret)
                    .on_click(toggle),
            )
            .children(
                self.open
                    .then(|| motion::expand(body(), "opened", self.height.clone())),
            )
    }

    /// Every kind of choice shares one value, so each follows the others.
    fn choices(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.entity();
        let choose = move |may| {
            let this = this.clone();
            Press::when(may, move |&at: &usize, _, cx| {
                this.update(cx, |this, cx| {
                    this.chosen = at;
                    cx.notify();
                });
            })
        };
        let words = ["First", "Second", "Refused"];
        let row = |id: &'static str, at: usize| {
            let press = choose(at < 2);
            let press = Press::when(at < 2, move |_, window, cx| press.go(&at, window, cx));
            ChoiceRow::new((id, at), words[at], self.chosen == at, press)
        };
        let radios = (0..3).fold(RadioGroup::new("radios", "Radios", None), |group, at| {
            group.option(row("radio", at))
        });
        let segments = words.iter().enumerate();
        let segments = segments.map(|(at, word)| SegmentOption::new(at, *word).refused(at == 2));
        let segments =
            SegmentedControl::new("segments", "Segments", segments.collect(), self.chosen);
        let cards = words.iter().enumerate();
        let cards = cards.map(|(at, word)| RadioCard::new(at, *word).refused(at == 2));
        let cards = RadioCardGroup::new("cards", "Cards", cards.collect(), Some(self.chosen));
        let states = [
            CheckboxState::Unchecked,
            CheckboxState::Checked,
            CheckboxState::Indeterminate,
        ];
        let boxes = states.into_iter().enumerate().map(|(at, state)| {
            let choose = choose(true);
            let press = Press::when(at < 2, move |&on: &bool, window, cx| {
                choose.go(&usize::from(on), window, cx);
            });
            Checkbox::new(("box", at), state).label("Box").press(press)
        });
        let switches = (0..2_usize).map(|at| {
            let choose = choose(true);
            let press = Press::when(at < 1, move |&on: &bool, window, cx| {
                choose.go(&usize::from(on), window, cx);
            });
            let switch = Switch::new(("switch", at), self.chosen == 1);
            switch.label("Switch").press(press)
        });
        let toggle = cx.listener(|this, &open: &bool, _, cx| {
            this.open = open;
            cx.notify();
        });
        let more = Disclosure::new("more", "More", self.open, move |open, window, cx| {
            toggle(&open, window, cx)
        });
        line("choices")
            .children((0..3).map(|at| row("choice", at)))
            .child(radios)
            .child(div().w(px(240.)).child(segments.press(choose(true))))
            .child(div().w(px(200.)).child(cards.press(choose(true))))
            .children(boxes)
            .children(switches)
            .child(div().w(px(120.)).child(more.child("Opened")))
    }

    fn edge(&self, theme: Theme, cx: &mut Context<Self>) -> Div {
        let this = cx.entity();
        let sash = Sash::new(
            "edge",
            "Resize the panel",
            Axis::Horizontal,
            self.edge,
            SashPanel::Before,
            [SashAdjacent::Panel; 2],
            self.edge,
            30.0..=140.0,
            80.,
            move |size, _, _, cx| this.update(cx, |this, _| this.edge = size),
        );
        let panel = div().w(px(self.edge)).h_full().child("Panel");
        let panels = div().flex().size_full().child(panel);
        let panels = panels.child(Sash::placeholder(Axis::Horizontal));
        line("edge").child(frame(theme, panels).child(sash))
    }

    fn scrolling(&self, theme: Theme, cx: &mut Context<Self>) -> Div {
        let rows = cx.processor(move |this, range: Range<usize>, _, cx| {
            let row = |at| {
                let choose = cx.listener(move |this, _, _, cx| {
                    this.chosen = at;
                    cx.notify();
                });
                let row = panel::row(at, &theme, this.chosen == at, false).h(px(26.));
                row.child(format!("Row {at}")).on_click(choose)
            };
            range.map(row).collect::<Vec<_>>()
        });
        let list = uniform_list("rows", 20_000, rows).track_scroll(&self.rows);
        let lines = (0..30).map(|at| format!("Line {at}"));
        let wide = div()
            .w(px(600.))
            .child("A line that is wider than its frame");
        let column = div().id("column").size_full().children(lines);
        line("scrolling")
            .child(frame(theme, list.size_full()).child(list_bar(&self.rows)))
            .child(frame(theme, scroll_y(column)))
            .child(frame(
                theme,
                scroll_x(div().id("wide").size_full().child(wide)),
            ))
    }
}

impl Render for Gallery {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Look::of(cx).theme();
        let quiet = [
            theme.text,
            theme.strong,
            theme.muted,
            theme.dimmed,
            theme.primary,
        ];
        let signs = [theme.error, theme.warning, theme.info, theme.success];
        let inks = quiet
            .into_iter()
            .chain(signs)
            .map(|ink| div().text_color(ink).child("Ink"));
        let page = div()
            .id("gallery")
            .size_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_3();
        page.track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .bg(theme.chrome)
            .text_color(theme.text)
            .child("D: light or dark. C: a contrast theme. Tab: the keyboard's ring.")
            .child(line("inks").children(inks))
            .child(states("bar", theme.bar, theme.chrome, theme))
            .child(states("strip", theme.strip, theme.tab_bar, theme))
            .child(states("raised", theme.raised, theme.overlay, theme))
            .child(states("row", theme.row, theme.chrome, theme))
            .child(swatches(theme))
            .child(handles(theme))
            .child(self.motion(theme, cx))
            .child(progress())
            .child(buttons(theme))
            .child(badges())
            .child(self.choices(cx))
            .child(form(theme))
            .child(self.edge(theme, cx))
            .child(self.scrolling(theme, cx))
    }
}

fn main() {
    let app = gpui_platform::application().with_assets(Icons);
    app.run(|cx: &mut App| {
        cx.set_global(Look::default());
        motion::follow_system(cx);
        let build = |window: &mut Window, cx: &mut App| cx.new(|cx| Gallery::new(window, cx));
        cx.open_window(Default::default(), build)
            .detach_and_log_err(cx);
    });
}
