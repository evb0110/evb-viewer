#![cfg_attr(windows, windows_subsystem = "windows")]
//! EVB Viewer Next (D12). M02: one window that asks the real engine for the
//! page count and page sizes of the file named on the command line. M03:
//! `--probe [LOG [X,Y]]` opens the toolkit gate's probe screen instead,
//! with its window at X,Y on the display attached last when given. M04:
//! `--view-check FILE LOG` runs the view-session checks without a window.
//! M05: `[--log LOG] [--tile N] [--size WxH] [--edits SLICE]
//! [--script STEPS] [--pause MS] [--cycles N] FILE` reads the PDF in the
//! viewport. M06: `--djvu-check FIXTURES LOG` runs workloads P05 and P06
//! without a window; a DjVu file opens a summary window until the viewport
//! reads DjVu.
mod djvu;
mod djvu_check;
mod djvu_summary;
mod engine;
mod layout;
mod ledger;
mod probe;
mod session;
mod text_layout;
mod tiles;
mod view_check;
mod viewport;

use gpui::{App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use std::path::PathBuf;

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
    let mut options = viewport::Options {
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
    };
    let mut window_size = (1000.0, 800.0);
    let mut next = first;
    while let Some(arg) = next {
        let mut value = || args.next().and_then(|value| value.into_string().ok());
        match arg.to_str() {
            Some("--log") => options.log = value().map(PathBuf::from),
            Some("--edits") => options.edits = value().map(PathBuf::from),
            Some("--tile") => {
                options.tile = value()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(512)
                    .clamp(64, 4096)
            }
            Some("--cycles") => {
                options.cycles = value().and_then(|v| v.parse().ok());
                options.script = viewport::Step::cycles(options.cycles.unwrap_or(0));
            }
            Some("--script") => {
                options.script = value()
                    .unwrap_or_default()
                    .split(',')
                    .filter_map(viewport::Step::parse)
                    .collect();
            }
            Some("--pause") => {
                let millis = value().and_then(|v| v.parse().ok()).unwrap_or(0);
                options.pause = std::time::Duration::from_millis(millis);
            }
            Some("--size") => {
                if let Some((w, h)) = value().as_deref().and_then(|v| v.split_once('x')) {
                    window_size = (w.parse().unwrap_or(1000.0), h.parse().unwrap_or(800.0));
                }
            }
            _ => options.file = Some(PathBuf::from(arg)),
        }
        next = args.next();
    }
    // A panic unwinding out of an AppKit callback becomes a crash dialog;
    // the viewer exits instead, as the probe does.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_hook(info);
        std::process::exit(70);
    }));
    gpui_platform::application().run(move |cx: &mut App| {
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let options_window = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(window_size.0), px(window_size.1)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("EVB Viewer Next".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        // A DjVu file opens M06's summary until the viewport reads DjVu.
        let djvu_file = options.file.clone().filter(|file| djvu::is_djvu(file));
        let opened: gpui::Task<Result<(), String>> = match djvu_file {
            Some(file) => {
                let window = cx.open_window(options_window, |_, cx| {
                    cx.new(|cx| djvu_summary::DjvuSummary::new(file, cx))
                });
                cx.spawn(async move |_| {
                    window.await.map(drop).map_err(|error| format!("{error:#}"))
                })
            }
            None => {
                let window = cx.open_window(options_window, |window, cx| {
                    cx.new(|cx| viewport::Viewer::new(options, window, cx))
                });
                cx.spawn(async move |_| {
                    window.await.map(drop).map_err(|error| format!("{error:#}"))
                })
            }
        };
        cx.spawn(async move |cx| {
            if let Err(error) = opened.await {
                eprintln!("evb-viewer-next: cannot open a window: {error}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}
