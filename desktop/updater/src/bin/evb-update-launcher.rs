//! Separate Windows update launcher (docs/gpui-migration.md D18, section 13.1).
//!
//! The app copies this executable into the selector's staging directory,
//! writes `handoff.json` beside it, starts it as
//! `evb-update-launcher.exe --handoff` and exits. The launcher takes no paths,
//! digests or trust settings from its command line: the staging directory is
//! the one it runs from, the running version and publisher pin are compiled
//! in, and every check is the selector's. The outcome goes to `result.json`.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::ExitCode;

const USAGE: u8 = 2;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (Some(flag), None) if flag == "--handoff" => run(),
        (Some(flag), None) if flag == "--build-info" => {
            println!("{}", evb_updater::build_info(env!("CARGO_BIN_NAME")));
            ExitCode::SUCCESS
        }
        _ => ExitCode::from(USAGE),
    }
}

#[cfg(windows)]
fn run() -> ExitCode {
    use evb_updater::windows::{LAUNCHER_EXECUTABLE, Timeouts, run_handoff, sys::WindowsPlatform};
    use evb_updater::{Distribution, Updater};

    let Ok(exe) = std::env::current_exe() else {
        return ExitCode::from(USAGE);
    };
    let (Some(staging), Some(LAUNCHER_EXECUTABLE)) =
        (exe.parent(), exe.file_name().and_then(|name| name.to_str()))
    else {
        return ExitCode::from(USAGE);
    };
    let Ok(updater) = Updater::for_this_build(Distribution::Direct) else {
        return ExitCode::from(USAGE);
    };
    let outcome = run_handoff(staging, &WindowsPlatform, &updater, Timeouts::default());
    if let evb_updater::windows::Outcome::RecoveryRequired { installer, .. } = &outcome {
        evb_updater::windows::sys::show_recovery_notice(installer.as_deref());
    }
    ExitCode::from(outcome.exit_code())
}

#[cfg(not(windows))]
fn run() -> ExitCode {
    eprintln!("evb-update-launcher only runs on Windows.");
    ExitCode::from(USAGE)
}
