//! `evb-viewer-next --teardown-check LOG [CYCLES]` (M07, section 4.2). The
//! D3D11 renderer at the GPUI pin lacks the teardown cleanup a later revision
//! added. Window A idles while window B opens, draws and closes, CYCLES
//! times, and A draws once more after each close. After every phase the
//! process writes one mark to LOG and stays quiet for HOLD, so an outside
//! sampler reads the memory of a still process at each mark.
use super::Probe;
use gpui::{
    App, AppContext, AsyncApp, Bounds, TitlebarOptions, WindowBounds, WindowHandle, WindowOptions,
    point, px, size,
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Write,
    path::PathBuf,
    time::{Duration, Instant},
};

/// Long enough for several presented frames on every lane.
const SETTLE: Duration = Duration::from_millis(1500);
/// The sampler's window after a mark. Nothing in the process runs during it.
const HOLD: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 4000 });

async fn open(title: &str, x: f32, cx: &mut AsyncApp) -> Result<WindowHandle<Probe>, String> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(x), px(80.0)),
            size(px(700.0), px(480.0)),
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some(title.to_owned().into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    cx.open_window(options, |window, cx| cx.new(|cx| Probe::new(window, cx)))
        .await
        .map_err(|error| format!("{title}: {error:#}"))
}

fn renders(window: WindowHandle<Probe>, cx: &mut AsyncApp) -> Result<u64, String> {
    window
        .update(cx, |probe, _, _| probe.renders)
        .map_err(|error| format!("{error:#}"))
}

async fn check(cx: &mut AsyncApp, mark: &mut impl FnMut(Value), cycles: u32) -> Result<(), String> {
    let pause = |cx: &AsyncApp, duration| cx.background_executor().timer(duration);
    let first = open("EVB Viewer Next teardown A", 40.0, cx).await?;
    pause(cx, SETTLE * 2).await;
    mark(json!({"phase": "idle", "cycle": 0, "aRenders": renders(first, cx)?}));
    pause(cx, HOLD).await;
    for cycle in 1..=cycles {
        let second = open("EVB Viewer Next teardown B", 780.0, cx).await?;
        pause(cx, SETTLE).await;
        let drawn = renders(second, cx)?;
        if drawn == 0 {
            return Err(format!("window B {cycle} never drew"));
        }
        mark(json!({"phase": "open", "cycle": cycle, "bRenders": drawn}));
        pause(cx, HOLD).await;
        second
            .update(cx, |_, window, _| window.remove_window())
            .map_err(|error| format!("close B {cycle}: {error:#}"))?;
        pause(cx, SETTLE / 3).await;
        let before = renders(first, cx)?;
        // The draw after a close is where retained targets would show.
        first
            .update(cx, |_, window, _| window.refresh())
            .map_err(|error| format!("refresh A {cycle}: {error:#}"))?;
        pause(cx, SETTLE).await;
        let after = renders(first, cx)?;
        if after <= before {
            return Err(format!("window A did not draw after close {cycle}"));
        }
        let windows = cx.update(|cx| cx.windows().len());
        mark(json!({"phase": "closed", "cycle": cycle, "aRenders": after, "windows": windows}));
        pause(cx, HOLD).await;
    }
    Ok(())
}

/// Whether the windows moved to Windows' software adapter on the way.
fn driver_given_up() -> bool {
    #[cfg(windows)]
    return gpui_platform_windows::graphics_fallback::draws_in_software();
    #[cfg(not(windows))]
    false
}

#[allow(clippy::print_stderr)]
pub fn run(log: PathBuf, cycles: u32) {
    let Ok(mut file) = File::create(&log) else {
        eprintln!("evb-viewer-next: cannot write {}", log.display());
        std::process::exit(2);
    };
    let start = Instant::now();
    let mut write = move |mut event: Value| {
        event["t"] = json!(start.elapsed().as_secs_f64() * 1000.0);
        // A lost mark would leave the sampler waiting: stop instead.
        if writeln!(file, "{event}")
            .and_then(|_| file.flush())
            .is_err()
        {
            std::process::exit(74);
        }
    };
    write(json!({
        "event": "start",
        "os": std::env::consts::OS,
        "backend": super::backend(),
        "cycles": cycles,
    }));
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_hook(info);
        std::process::exit(70);
    }));
    #[cfg(windows)]
    crate::application::graphics::simulate();
    gpui_platform::application().run(move |cx: &mut App| {
        crate::field::install(cx);
        cx.spawn(async move |cx| {
            let mut mark = |mut event: Value| {
                event["event"] = json!("teardown");
                write(event);
            };
            let result = check(cx, &mut mark, cycles).await;
            write(match &result {
                Ok(()) => json!({"event": "done", "driverGivenUp": driver_given_up()}),
                Err(error) => json!({"event": "failed", "error": error}),
            });
            if result.is_err() {
                std::process::exit(1);
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::process::Command;

    /// The app of the drill below. It needs a process of its own.
    #[test]
    #[ignore = "started by the driver drill"]
    fn drill_child() {
        run(std::env::var_os("EVB_DRILL_LOG").unwrap().into(), 1);
    }

    /// Two windows keep drawing when the driver fails: one opened with a device
    /// that no window can use, and one whose device is lost again and again.
    #[test]
    fn windows_survive_a_failing_driver() {
        for (fault, given_up) in [
            (None, false),
            (Some("graphics:window"), true),
            (Some("graphics:loss"), true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("log");
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--ignored",
                    "--exact",
                    "probe::teardown::tests::drill_child",
                ])
                .env("EVB_DRILL_LOG", &log)
                .env_remove("EVB_NEXT_FAULT");
            if let Some(fault) = fault {
                child.env("EVB_NEXT_FAULT", fault);
            }
            let output = child.output().unwrap();
            let events = std::fs::read_to_string(&log).unwrap();
            let last: Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
            assert_eq!(last["event"], "done", "{fault:?}: {events}\n{output:?}");
            assert_eq!(last["driverGivenUp"], given_up, "{fault:?}: {events}");
        }
    }
}
