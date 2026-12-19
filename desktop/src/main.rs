#![cfg_attr(windows, windows_subsystem = "windows")]
//! EVB Viewer Next (D12). M02: one window that asks the real engine for the
//! page count and page sizes of the file named on the command line. M03:
//! `--probe [LOG [X,Y]]` opens the toolkit gate's probe screen instead,
//! with its window at X,Y on the display attached last when given. M04:
//! `--view-check FILE LOG` runs the view-session checks without a window.
//! M06: a DjVu file is read through a view session, and
//! `--djvu-check FIXTURES LOG` runs workloads P05 and P06 without a window.
//! M09: `--print FILE [--printer NAME] [--save-to PDF]` prints through the
//! platform path of D17, and `--inspect-profile DIR` lists what a profile
//! holds without changing it (U1). M19: `--job-check FILE LOG` runs the
//! job supervisor's lifecycle checks against the real engine. M12: `store`
//! is the document store of D14; the save path wires it in, and until then
//! only its own checks call it.
mod djvu;
mod djvu_check;
mod engine;
mod job_check;
// The windows start submitting jobs with M20 to M22; `--job-check` drives
// the supervisor until then, and its lifecycle tests run on Unix.
#[cfg_attr(any(not(test), not(unix)), allow(dead_code))]
mod jobs;
mod print;
mod probe;
mod profile_inspect;
mod session;
#[allow(dead_code)]
mod store;
mod text_layout;
mod view_check;

use gpui::{
    App, Bounds, Context, IntoElement, ParentElement, Render, SharedString, Styled,
    TitlebarOptions, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use std::{path::PathBuf, time::Duration};

/// How long the window waits for the engine to open a DjVu document.
const DJVU_OPEN_TIMEOUT: Duration = Duration::from_secs(60);

enum State {
    Usage,
    Reading,
    Read(engine::PageSizes),
    ReadDjvu(engine::DjvuDocument),
    Failed(engine::Error),
}

struct Viewer {
    file: Option<PathBuf>,
    state: State,
}

impl Viewer {
    fn new(file: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let Some(path) = file.clone() else {
            return Self {
                file,
                state: State::Usage,
            };
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if !djvu::is_djvu(&path) {
                        return engine::read_page_sizes(&path).map(State::Read);
                    }
                    let opened = djvu::open(path, "window".into(), DJVU_OPEN_TIMEOUT)?;
                    opened.session.close()?;
                    Ok(State::ReadDjvu(opened.document))
                })
                .await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.state = result.unwrap_or_else(State::Failed);
                cx.notify();
            });
        })
        .detach();
        Self {
            file,
            state: State::Reading,
        }
    }

    fn lines(&self) -> Vec<SharedString> {
        let mut lines: Vec<SharedString> = Vec::new();
        if let Some(file) = &self.file {
            lines.push(file.display().to_string().into());
        }
        match &self.state {
            State::Usage => lines.push("Usage: evb-viewer-next FILE".into()),
            State::Reading => lines.push("Reading page sizes…".into()),
            State::Failed(error) => lines.push(format!("Engine error {error}").into()),
            State::Read(sizes) => {
                lines.push(format!("Pages: {}", sizes.page_count).into());
                for page in &sizes.pages {
                    let rotation = match page.rotation {
                        0 => String::new(),
                        degrees => format!(", rotated {degrees}°"),
                    };
                    lines.push(
                        format!(
                            "Page {}: {} × {} pt{rotation}",
                            page.page_number, page.width_points, page.height_points
                        )
                        .into(),
                    );
                }
            }
            State::ReadDjvu(document) => {
                lines.push(
                    format!(
                        "Pages: {} ({} DjVu)",
                        document.page_count, document.doc_type
                    )
                    .into(),
                );
                for (index, page) in document.pages.iter().enumerate() {
                    let number = index + 1;
                    lines.push(match page {
                        Some(page) => format!(
                            "Page {number}: {} × {} px at {} dpi",
                            page.width, page.height, page.dpi
                        )
                        .into(),
                        None => format!("Page {number}: its component cannot be read").into(),
                    });
                }
            }
        }
        lines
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
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    if first.as_deref() == Some("--probe".as_ref()) {
        let log = args.next().map(PathBuf::from);
        let origin = args.next().and_then(|origin| {
            let (x, y) = origin.to_str()?.split_once(',')?;
            Some((x.parse().ok()?, y.parse().ok()?))
        });
        return probe::run(log, origin);
    }
    if first.as_deref() == Some("--print".as_ref()) {
        std::process::exit(print::main(args));
    }
    if first.as_deref() == Some("--inspect-profile".as_ref()) {
        std::process::exit(profile_inspect::main(args));
    }
    if first.as_deref() == Some("--view-check".as_ref()) {
        let (Some(file), Some(log)) = (args.next(), args.next()) else {
            eprintln!("Usage: evb-viewer-next --view-check FILE LOG");
            std::process::exit(2);
        };
        if let Err(error) = view_check::run(file.into(), log.into()) {
            eprintln!("evb-viewer-next: view check failed: {error}");
            std::process::exit(1);
        }
        return;
    }
    if first.as_deref() == Some("--job-check".as_ref()) {
        let (Some(file), Some(log)) = (args.next(), args.next()) else {
            eprintln!("Usage: evb-viewer-next --job-check FILE LOG");
            std::process::exit(2);
        };
        if let Err(error) = job_check::run(file.into(), log.into()) {
            eprintln!("evb-viewer-next: job check failed: {error}");
            std::process::exit(1);
        }
        return;
    }
    if first.as_deref() == Some("--djvu-check".as_ref()) {
        let (Some(fixtures), Some(log)) = (args.next(), args.next()) else {
            eprintln!("Usage: evb-viewer-next --djvu-check FIXTURES LOG");
            std::process::exit(2);
        };
        if let Err(error) = djvu_check::run(fixtures.into(), log.into()) {
            eprintln!("evb-viewer-next: DjVu check failed: {error}");
            std::process::exit(1);
        }
        return;
    }
    let file = first.map(PathBuf::from);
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
        let window = cx.open_window(options, |_, cx| cx.new(|cx| Viewer::new(file, cx)));
        cx.spawn(async move |cx| {
            if let Err(error) = window.await {
                eprintln!("evb-viewer-next: cannot open a window: {error:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}
