#![cfg_attr(windows, windows_subsystem = "windows")]
//! EVB Viewer Next (D12). M02: one window that names the file given on the
//! command line.
use gpui::{
    App, Bounds, Context, IntoElement, ParentElement, Render, SharedString, Styled,
    TitlebarOptions, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use std::path::PathBuf;

struct Viewer {
    file: Option<PathBuf>,
}

impl Viewer {
    fn lines(&self) -> Vec<SharedString> {
        match &self.file {
            Some(file) => vec![file.display().to_string().into()],
            None => vec!["Usage: evb-viewer-next FILE".into()],
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("viewer")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1()
            .p_4()
            .bg(rgb(0xffffff))
            .text_color(rgb(0x1f1f1f))
            .children(self.lines().into_iter().map(|line| div().child(line)))
    }
}

fn main() {
    let file = std::env::args_os().nth(1).map(PathBuf::from);
    gpui_platform::application().run(move |cx: &mut App| {
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(560.0), px(420.0)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("EVB Viewer Next".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let window = cx.open_window(options, |_, cx| cx.new(|_| Viewer { file }));
        cx.spawn(async move |cx| {
            if let Err(error) = window.await {
                eprintln!("evb-viewer-next: cannot open a window: {error:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}
