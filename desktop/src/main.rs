#![cfg_attr(windows, windows_subsystem = "windows")]
//! EVB Viewer Next (D12). M02: one window that asks the real engine for the
//! page count and page sizes of the file named on the command line. M03:
//! `--probe [LOG [X,Y]]` opens the toolkit gate's probe screen instead,
//! with its window at X,Y on the display attached last when given. M04:
//! `--view-check FILE LOG` runs the view-session checks without a window.
//! M05: `[--log LOG] [--tile N] [--size WxH] [--at X,Y] [--edits SLICE]
//! [--script STEPS] [--pause MS] [--cycles N] FILE` reads the PDF in the
//! viewport.
mod engine;
mod layout;
mod ledger;
mod probe;
mod session;
mod text_layout;
mod tiles;
mod view_check;
mod viewport;

use gpui::{
    ActivationPolicy, App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px,
    size,
};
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
    let mut options = viewport::Options {
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
    };
    let mut at = None;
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
            Some("--at") => {
                at = value().and_then(|v| {
                    let (x, y) = v.split_once(',')?;
                    Some((x.parse::<f32>().ok()?, y.parse::<f32>().ok()?))
                });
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
        let window_size = size(px(window_size.0), px(window_size.1));
        // GPUI gives display-local bounds, so `--at` places the window on the
        // display attached last: an agent's virtual display, never the
        // user's screen.
        let placed = at.and_then(|(x, y)| {
            let display = cx.displays().into_iter().last()?;
            Some((
                display.id(),
                Bounds::new(gpui::point(px(x), px(y)), window_size),
            ))
        });
        let options_window = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(match placed {
                Some((_, bounds)) => bounds,
                None => Bounds::centered(None, window_size, cx),
            })),
            display_id: placed.map(|(id, _)| id),
            titlebar: Some(TitlebarOptions {
                title: Some("EVB Viewer Next".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        // An agent's window on its own display never joins the Dock or
        // takes focus: an accessory app that shows a window, never key.
        let hidden = placed.is_some();
        let options_window = WindowOptions {
            focus: !hidden,
            ..options_window
        };
        if hidden {
            cx.set_activation_policy(ActivationPolicy::Accessory);
        }
        let window = cx.open_window(options_window, |window, cx| {
            cx.new(|cx| viewport::Viewer::new(options, window, cx))
        });
        cx.spawn(async move |cx| match window.await {
            Ok(_) if hidden => {
                cx.update(|cx| cx.set_activation_policy(ActivationPolicy::Accessory))
            }
            Ok(_) => {}
            Err(error) => {
                eprintln!("evb-viewer-next: cannot open a window: {error:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}
