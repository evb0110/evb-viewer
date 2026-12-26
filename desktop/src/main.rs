#![cfg_attr(windows, windows_subsystem = "windows")]
#![cfg_attr(test, allow(clippy::print_stderr))]
//! EVB Viewer Next (D12). M02: one window that asks the real engine for the
//! page count and page sizes of the file named on the command line. M03:
//! `--probe [LOG [X,Y]]` opens the toolkit gate's probe screen instead,
//! with its window at X,Y on the display attached last when given. M04:
//! `--view-check FILE LOG` runs the view-session checks without a window.
//! M05: `[--log LOG] [--tile N] [--size WxH] [--edits SLICE]
//! [--script STEPS] [--pause MS] [--cycles N] FILE` reads a PDF or DjVu in the
//! viewport. On macOS LOG.frames beside LOG tells what a scroll did to each frame, for
//! `scripts/scroll-report.mjs`. M15 adds `[--memory-mib MIB]`: the section 5.5 tier of a host
//! with that much memory (also `EVB_MEMORY_MIB`). M06: `--djvu-check FIXTURES LOG` runs workloads P05 and P06
//! without a window.
//! M10: `--reader-teardown N --log LOG FILE_A FILE_B` keeps A open while
//! opening, painting and closing a second reader N times.
//! M09: `--print FILE [--printer NAME] [--save-to PDF]` prints through the
//! platform path of D17, and `--inspect-profile DIR` lists what a profile
//! holds without changing it (U1). M19: `--job-check FILE LOG` runs the
//! job supervisor's lifecycle checks against the real engine. M11 queues
//! file activations before opening the workspace and uses the M12 store's
//! witnesses to track which revision the user granted. M13: `history` is the
//! document's semantic history and Save frontier. Save publishes through the store.
//! M14: `workspace` owns windows, panes, tabs, tab transfer, linked views, recent
//! files and reading positions, crash checkpoints, and the start-up claim and restore.
//! M26: `--version` and `--build-info` inspect the compiled package before
//! opening a profile, launching a helper or starting the window system.
//! M07: `--pilot-stdio [FILE]` takes the measurement harness's input over
//! inherited pipes, and `--teardown-check LOG [CYCLES]` opens and closes a
//! second window beside an idle first one.
//! `--draw-svg` turns the SVG picture on its input into a PNG on its output (`svg`).
// A detached terminal can no longer accept diagnostics. Keep the app running.
macro_rules! stderr_line {
    ($($arg:tt)*) => {{
        crate::app_log::emit(crate::app_log::Level::Warn, format_args!($($arg)*));
    }};
}

mod app_log;
mod application;
mod assistant;
mod bounded_command;
mod bounded_json;
mod crash_report;
mod default_app;
mod djvu;
mod djvu_check;
mod engine;
pub mod field;
// The goldens drive the whole model; the editor calls the pilot's subset until
// the annotation tools (M17) and page operations (M18) arrive.
#[cfg_attr(not(test), allow(dead_code))]
mod history;
mod job_check;
// The windows start submitting jobs with M20 to M22; `--job-check` drives
// the supervisor until then, and its lifecycle tests run on Unix.
#[cfg_attr(any(not(test), not(unix)), allow(dead_code))]
mod jobs;
mod layout;
mod ledger;
mod local_time;
mod ocr;
#[cfg(test)]
mod open_bench;
mod output;
mod page_labels;
mod page_range;
mod pilot_edit;
#[cfg(test)]
#[path = "../tests/pilot_edit/process.rs"]
mod pilot_process;
mod preview_cache;
mod print;
mod probe;
mod profile_inspect;
#[cfg(test)]
#[path = "../tests/roundtrip/adapter.rs"]
mod roundtrip;
mod scan;
mod search;
pub mod selection;
mod session;
mod shell;
mod stable_import;
mod store;
mod svg;
mod task_manager;
#[cfg(all(test, unix))]
mod test_exec;
mod text_layout;
mod tiles;
mod ui;
mod view_check;
mod viewport;
mod viewport_djvu;
mod whiteboard;
#[cfg(windows)]
mod windows_job;
mod worker;
mod workspace;

use evb_desktop::version;
use std::path::PathBuf;

/// Whether a panic at `file` comes from the `markdown` crate, whose panics gpui-base catches.
fn in_markdown_parser(file: &str) -> bool {
    file.split(['/', '\\'])
        .any(|part| part.starts_with("markdown-1."))
}

/// The tests of one run open more files together than the usual Linux limit of 1024, each window
/// and scratch store taking a few. Runs before the test harness starts its threads.
#[cfg(all(test, target_os = "linux"))]
#[used]
#[unsafe(link_section = ".init_array")]
static RAISE_OPEN_FILE_LIMIT: extern "C" fn() = {
    extern "C" fn raise() {
        // SAFETY: both calls only read or write the local limit.
        unsafe {
            let mut limit = std::mem::zeroed::<libc::rlimit>();
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
                limit.rlim_cur = limit.rlim_max;
                libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
            }
        }
    }
    raise
};

/// Whether an argument is a switch and not a file, as in the Electron app: it starts with a dash, or
/// on Windows with a slash and names nothing on the disk. A file with such a name opens by a path
/// (`./-a.pdf`) or after "--".
fn is_switch(option: &str, cwd: &std::path::Path, windows: bool) -> bool {
    option.starts_with('-') || (windows && option.starts_with('/') && !cwd.join(option).exists())
}

/// The name of a switch for the log, without its value and without anything a path could hold.
fn switch_name(option: &str) -> String {
    option
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(64)
        .collect()
}

fn install_panic_hook() {
    // A panic unwinding out of an AppKit callback becomes a crash dialog;
    // the viewer exits instead, as the probe does.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // This hook runs before gpui-base can catch a panic of its Markdown
        // parser and show the text plain, so it must let that one through.
        if ocr::run::can_unwind()
            || info
                .location()
                .is_some_and(|place| in_markdown_parser(place.file()))
        {
            return;
        }
        application::record_panic();
        crash_report::record_panic(info.location());
        app_log::record_panic(info);
        default_hook(info);
        #[cfg(windows)]
        application::graphics::report_panic(info);
        std::process::exit(70);
    }));
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    #[allow(clippy::print_stderr)]
    if let Some(flag @ ("--version" | "--build-info")) = first.as_deref().and_then(|a| a.to_str()) {
        if args.next().is_some() {
            eprintln!("{flag} takes no arguments");
            std::process::exit(2);
        }
        match flag {
            "--version" => println!("{}", version::APP_VERSION),
            _ => println!("{}", version::build_info(env!("CARGO_BIN_NAME"))),
        }
        return;
    }
    // M23: the stdio launcher Electron wrote into MCP client configurations.
    let legacy: Vec<_> = first
        .iter()
        .cloned()
        .chain(std::env::args_os().skip(2))
        .collect();
    if assistant::proxy::recognized(&legacy, std::env::var_os("ELECTRON_RUN_AS_NODE").as_deref()) {
        std::process::exit(assistant::proxy::main());
    }
    if first.as_deref() == Some("--probe".as_ref()) {
        let log = args.next().map(PathBuf::from);
        let origin = args.next().and_then(|origin| {
            let (x, y) = origin.to_str()?.split_once(',')?;
            Some((x.parse().ok()?, y.parse().ok()?))
        });
        return probe::run(log, origin);
    }
    #[allow(clippy::print_stderr)]
    if first.as_deref() == Some("--teardown-check".as_ref()) {
        let Some(log) = args.next() else {
            eprintln!("Usage: evb-viewer-next --teardown-check LOG [CYCLES]");
            std::process::exit(2);
        };
        let cycles = args
            .next()
            .and_then(|value| value.to_str()?.parse().ok())
            .unwrap_or(10);
        return probe::teardown::run(log.into(), cycles);
    }
    if first.as_deref() == Some("--print".as_ref()) {
        std::process::exit(print::main(args));
    }
    if first.as_deref() == Some("--draw-svg".as_ref()) {
        std::process::exit(svg::main());
    }
    if first.as_deref() == Some("--inspect-profile".as_ref()) {
        std::process::exit(profile_inspect::main(args));
    }
    #[allow(clippy::print_stderr)]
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
    #[allow(clippy::print_stderr)]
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
    #[allow(clippy::print_stderr)]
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
    let pilot = first.as_deref() == Some("--pilot-stdio".as_ref());
    let first = if pilot {
        viewport::pilot::enable();
        let file = args.next();
        if args.next().is_some()
            || file
                .as_ref()
                .is_some_and(|path| !std::path::Path::new(path).is_absolute())
        {
            std::process::exit(2);
        }
        file
    } else {
        first
    };
    let mut options = viewport::Options {
        pilot,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
        // Lanes that cannot pass arguments (the pilot) set the tier this way.
        memory: ledger::resources::memory_override(),
    };
    let mut window_size = None;
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut paths = Vec::new();
    let mut unknown = Vec::new();
    let mut reader_teardown = None;
    let mut combine = false;
    let mut next = first;
    while let Some(arg) = next {
        let mut value = || args.next().and_then(|value| value.into_string().ok());
        match arg.to_str() {
            // NSIS passes this to the successor on relaunch. It confers no
            // update authority. A literal path after "--" is still a file.
            Some("--updated")
                if cfg!(windows) && evb_desktop::version::Identity::THIS_BUILD.updates_itself() => {
            }
            // Explorer starts one process with it for each selected picture.
            Some("--combine") => combine = true,
            Some("--log") => options.log = value().map(PathBuf::from),
            Some("--reader-teardown") => {
                reader_teardown = Some(value().and_then(|n| n.parse::<u32>().ok()).unwrap_or(0));
            }
            Some("--edits") => options.edits = value().map(PathBuf::from),
            Some("--memory-mib") => {
                options.memory = value()
                    .and_then(|v| v.parse::<u64>().ok())
                    .map(|mib| mib << 20)
            }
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
                    window_size = w.parse().ok().zip(h.parse().ok());
                }
            }
            Some("--") => {
                paths.extend(args.map(|value| application::argument(value, &cwd)));
                break;
            }
            // A shortcut can still carry a switch of the Electron app or of
            // Chromium, such as "--disable-gpu". It names no file.
            Some(option) if is_switch(option, &cwd, cfg!(windows)) => {
                unknown.push(switch_name(option));
            }
            _ => paths.push(application::argument(arg, &cwd)),
        }
        next = args.next();
    }
    // As in the Electron app, several pictures at once are to be one PDF.
    combine |= paths.len() > 1 && paths.iter().all(|path| pilot_edit::combine::is_image(path));
    #[allow(clippy::print_stderr)]
    if let Some(cycles) = reader_teardown
        && (cycles == 0
            || options.log.is_none()
            || paths.len() != 2
            || paths[0] == paths[1]
            || options.pilot
            || options.cycles.is_some()
            || !options.script.is_empty()
            || options.edits.is_some())
    {
        eprintln!("Usage: evb-viewer-next --reader-teardown N --log LOG FILE_A FILE_B");
        std::process::exit(2);
    }
    install_panic_hook();
    tiles::return_freed_buffers();
    let log = options.log.clone();
    if let Err(failure) = application::run(
        options,
        window_size,
        paths,
        unknown,
        combine,
        reader_teardown,
    ) {
        failure.report(log.as_deref());
        app_log::flush();
        std::process::exit(1);
    }
    app_log::flush();
}

#[cfg(test)]
mod tests {
    use super::{in_markdown_parser, is_switch, switch_name};

    #[test]
    fn a_switch_is_not_a_file_but_a_path_to_a_dashed_name_is() {
        let folder = std::env::temp_dir().join(format!("evb-switches-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("-a.pdf");
        std::fs::write(&file, b"").unwrap();
        for windows in [false, true] {
            for option in ["--disable-gpu", "-psn_0_12345", "-n", "-"] {
                assert!(is_switch(option, &folder, windows), "{option}");
            }
            for path in ["./-a.pdf", "a.pdf", "a-b.pdf", file.to_str().unwrap()] {
                assert!(!is_switch(path, &folder, windows), "{path}");
            }
        }
        assert!(is_switch("/evb-no-such-switch", &folder, true));
        assert!(!is_switch("/evb-no-such-switch", &folder, false));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn an_unknown_switch_is_named_without_its_value_or_a_path() {
        for (option, name) in [
            ("--disable-gpu", "--disable-gpu"),
            ("--user-data-dir=/home/a/private", "--user-data-dir"),
            ("--/home/a/private.pdf", "--"),
            ("--a\nb", "--a"),
        ] {
            assert_eq!(switch_name(option), name);
        }
        assert_eq!(switch_name(&format!("--{}", "a".repeat(900))).len(), 64);
    }

    #[test]
    fn only_a_panic_of_the_markdown_crate_is_left_to_its_catcher() {
        for file in [
            "/opt/r/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/markdown-1.0.0/src/to_mdast.rs",
            r"C:\r\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\markdown-1.0.0\src\to_mdast.rs",
        ] {
            assert!(in_markdown_parser(file), "{file}");
        }
        for file in ["src/ui/markdown.rs", "desktop/src/viewport.rs"] {
            assert!(!in_markdown_parser(file), "{file}");
        }
    }
}
