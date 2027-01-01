//! Every part of the crate in every state, in a program that knows no application.
//! `cargo run -p evb-ui --example gallery` (from `desktop/`). D switches light and dark, C a contrast theme.
use evb_ui::{
    ControlStates as _, Held, KeyboardControl as _, Look, StateColors, Theme, contrast, handle,
    list_bar, motion, panel, scroll_x, scroll_y, swatch::swatch, tokens,
};
use gpui::{
    AnyElement, App, AssetSource, Bounds, Context, CursorStyle, Div, FocusHandle, KeyDownEvent,
    Render, SharedString, UniformListScrollHandle, Window, WindowBounds, WindowOptions, canvas,
    div, point, prelude::*, px, rgb, size, svg, uniform_list,
};
use std::{borrow::Cow, cell::Cell, rc::Rc};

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
        let picture = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="{path}" fill="none" stroke="#000" stroke-width="2"/></svg>"##
        );
        Ok(Some(Cow::Owned(picture.into_bytes())))
    }

    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// One of the contrast themes Windows comes with.
const CONTRAST: contrast::SystemColors = contrast::SystemColors {
    window: 0x202020ff,
    text: 0xffffffff,
    gray: 0xa6a6a6ff,
    highlight: 0x8ee3f0ff,
    highlight_text: 0x263b50ff,
};

struct Gallery {
    focus: FocusHandle,
    rows: UniformListScrollHandle,
    chosen: usize,
    open: bool,
    height: Rc<Cell<gpui::Pixels>>,
}

impl Gallery {
    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "d" => cx.set_global(Look {
                dark: !Look::of(cx).dark,
            }),
            "c" => {
                contrast::set((!contrast::active()).then_some(CONTRAST));
            }
            _ => return,
        }
        cx.refresh_windows();
    }

    /// Each way a control can rest. The pointer, a press and Tab show the others.
    fn states(name: &'static str, states: StateColors, surface: gpui::Hsla, theme: Theme) -> Div {
        let held = [("off", Held::Off), ("open", Held::Open), ("on", Held::On)];
        line()
            .child(label(name, theme))
            .child(line().p_2().bg(surface).children(held.map(|(word, held)| {
                div()
                    .id((name, word.len()))
                    .px_2()
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .control_states(states, held)
                    .keyboard_control(theme)
                    .child(word)
            })))
    }

    fn painted(theme: Theme) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |area, (), window, _| {
                for (at, hovered) in [(20., false), (60., true)] {
                    let center = area.origin + point(px(at), px(20.));
                    handle::paint(window, center, theme.primary, hovered);
                }
                let row = Bounds::new(area.origin + point(px(90.), px(6.)), size(px(80.), px(28.)));
                let round = gpui::Corners::all(px(tokens::CONTROL_RADIUS));
                theme.bar.paint(row, round, Held::On, false, window);
            },
        )
        .w(px(180.))
        .h(px(40.))
    }

    fn motion(&self, theme: Theme, cx: &mut Context<Self>) -> Div {
        line()
            .child(label("motion", theme))
            .child(motion::icon("ph:circle-notch", px(16.), theme.text))
            .child(div().w(px(120.)).h(px(6.)).child(motion::sweep(
                theme.border,
                theme.primary,
                px(3.),
                true,
            )))
            .child(
                div()
                    .id("unfold")
                    .flex()
                    .px_2()
                    .control_states(theme.bar, false)
                    .keyboard_control(theme)
                    .child(motion::caret(
                        svg().size(px(14.)).text_color(theme.text),
                        self.open,
                    ))
                    .child("Unfold")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open = !this.open;
                        cx.notify();
                    })),
            )
            .when(self.open, |line| {
                let body = div().p_2().bg(theme.bg_muted).child("Opened");
                line.child(motion::expand(body, "opened", self.height.clone()))
            })
    }

    fn scrolling(&self, theme: Theme, cx: &mut Context<Self>) -> Div {
        let frame = || div().border_1().border_color(theme.border).h(px(120.));
        let rows = uniform_list(
            "rows",
            20_000,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|at| {
                        panel::row(at, &theme, this.chosen == at, false)
                            .h(px(26.))
                            .px_2()
                            .child(format!("Row {}", at + 1))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.chosen = at;
                                cx.notify();
                            }))
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.rows)
        .size_full();
        line()
            .child(label("scrolling", theme))
            .child(
                frame()
                    .relative()
                    .w(px(180.))
                    .child(rows)
                    .child(list_bar(&self.rows)),
            )
            .child(
                frame().w(px(160.)).child(scroll_y(
                    div()
                        .id("column")
                        .size_full()
                        .children((1..30).map(|at| format!("Line {at}"))),
                )),
            )
            .child(
                frame().w(px(160.)).child(scroll_x(
                    div()
                        .id("wide")
                        .size_full()
                        .child(div().w(px(600.)).child("A line wider than its frame")),
                )),
            )
    }

    fn panel(theme: Theme) -> Div {
        let row = |stacked| {
            let control = swatch("c", Some(theme.primary), false, px(18.), theme);
            panel::setting_row(
                stacked,
                div().child("Colour").into_any_element(),
                control.into_any_element(),
                1.,
            )
        };
        line().child(label("panel", theme)).child(
            panel::section(&theme, 1.)
                .w(px(280.))
                .child(panel::title(&theme, 1.).child("A section"))
                .child(div().id("beside").child(row(false)))
                .child(div().id("below").child(row(true))),
        )
    }
}

fn line() -> Div {
    div().flex().flex_wrap().items_center().gap_3()
}

fn label(text: &'static str, theme: Theme) -> Div {
    div().w(px(80.)).text_color(theme.muted).child(text)
}

fn swatches(theme: Theme) -> Div {
    let fills = [Some(rgb(0xf5c518).into()), Some(rgb(0x1d4ed8).into()), None];
    let all = [false, true].into_iter().flat_map(|chosen| {
        fills.into_iter().enumerate().map(move |(at, fill)| {
            swatch(
                (if chosen { "chosen" } else { "free" }, at),
                fill,
                chosen,
                px(20.),
                theme,
            )
            .tab_stop(true)
        })
    });
    line().child(label("swatches", theme)).children(all)
}

fn inks(theme: Theme) -> Div {
    let inks = [
        ("text", theme.text),
        ("strong", theme.strong),
        ("muted", theme.muted),
        ("dimmed", theme.dimmed),
        ("primary", theme.primary),
        ("error", theme.error),
        ("warning", theme.warning),
        ("info", theme.info),
        ("success", theme.success),
    ];
    line()
        .child(label("inks", theme))
        .children(inks.map(|(name, ink)| div().text_color(ink).child(name)))
}

fn notes(dark: bool, theme: Theme) -> Div {
    let accents = [None, Some([0xf5, 0x9e, 0x0b]), Some([0x25, 0x63, 0xeb])];
    line()
        .child(label("notes", theme))
        .children(accents.map(|accent| {
            let note = Theme::note(dark, accent);
            div()
                .p_2()
                .border_1()
                .border_color(note.border)
                .bg(note.bg)
                .text_color(note.text)
                .child("A note")
        }))
}

impl Render for Gallery {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = Look::of(cx);
        let theme = look.theme();
        let handles = line()
            .child(label("handles", theme))
            .child(
                div()
                    .relative()
                    .w(px(40.))
                    .h(px(40.))
                    .child(handle::element(
                        "handle",
                        point(px(20.), px(20.)),
                        point(px(0.), px(0.)),
                        CursorStyle::ResizeUpLeftDownRight,
                        theme.primary,
                    )),
            )
            .child(handle::rotate_visual(theme.primary))
            .child(Self::painted(theme));
        let parts: Vec<AnyElement> = vec![
            inks(theme).into_any_element(),
            Self::states("bar", theme.bar, theme.chrome, theme).into_any_element(),
            Self::states("strip", theme.strip, theme.tab_bar, theme).into_any_element(),
            Self::states("raised", theme.raised, theme.overlay, theme).into_any_element(),
            Self::states("row", theme.row, theme.chrome, theme).into_any_element(),
            swatches(theme).into_any_element(),
            handles.into_any_element(),
            self.motion(theme, cx).into_any_element(),
            Self::panel(theme).into_any_element(),
            notes(look.dark, theme).into_any_element(),
            self.scrolling(theme, cx).into_any_element(),
        ];
        div()
            .id("gallery")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .bg(theme.chrome)
            .text_color(theme.text)
            .text_size(px(tokens::TEXT_SIZE_BODY_SM))
            .child("D: light or dark. C: contrast. Tab: the keyboard's ring.")
            .children(parts)
    }
}

fn main() {
    gpui_platform::application()
        .with_assets(Icons)
        .run(|cx: &mut App| {
            cx.set_global(Look::default());
            motion::follow_system(cx);
            let bounds = Bounds::centered(None, size(px(760.), px(860.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            cx.open_window(options, |window, cx| {
                let gallery = cx.new(|cx| Gallery {
                    focus: cx.focus_handle(),
                    rows: UniformListScrollHandle::new(),
                    chosen: 0,
                    open: false,
                    height: Rc::default(),
                });
                window.focus(&gallery.read(cx).focus.clone(), cx);
                gallery
            })
            .detach_and_log_err(cx);
        });
}
