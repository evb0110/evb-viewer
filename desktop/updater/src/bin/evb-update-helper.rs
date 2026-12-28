//! The process that replaces the app's own files on macOS and Linux
//! (docs/gpui-migration.md D18, 13.1 "Native to native on macOS").
//!
//! On Linux it lies beside the app in the package. polkit starts it as root
//! with `--install`, and the app starts it as the user with `--relaunch` and
//! its staging directory; [`evb_updater::linux`] describes both. The rest of
//! this text is about macOS, where it is signed separately.
//!
//! The app copies this executable out of `Contents/MacOS` into the selector's
//! staging directory, writes `handoff.json` beside it and starts it as
//! `evb-update-helper --handoff`. The helper takes no paths, digests or trust
//! settings from its command line or environment: the staging directory is
//! the one it runs from, and the running version and Developer ID team are
//! compiled in. It reports on stdout and reads `commit` or `cancel` on stdin.
//! `--recover` resolves an interrupted transaction in its directory. EVB Viewer
//! Next starts it as `evb-update-helper --move` in the staging directory of EVB
//! Viewer, which it then installs by the same steps.
//!
//! It is versioned and identified by the property list embedded below, so
//! `codesign` signs it as [`HELPER_IDENTIFIER`] at the release
//! version: `codesign --force --options runtime --timestamp --sign <Developer
//! ID Application> <app>/Contents/MacOS/evb-update-helper`, before the bundle.

use evb_updater::APP_VERSION as VERSION;
use std::process::ExitCode;

const USAGE: u8 = 2;

#[cfg(target_os = "macos")]
mod embedded {
    use evb_updater::macos::HELPER_IDENTIFIER;

    /// `__TEXT,__info_plist`: what `codesign` and `Info.plist entries=` read
    /// from a bare Mach-O.
    const PREFIX: &str = concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
        "<plist version=\"1.0\"><dict>",
        "<key>CFBundleIdentifier</key><string>",
    );
    const NAME: &str = concat!(
        "</string><key>CFBundleInfoDictionaryVersion</key><string>6.0</string>",
        "<key>CFBundleName</key><string>evb-update-helper</string>",
        "<key>CFBundleShortVersionString</key><string>",
    );
    const MIDDLE: &str = "</string><key>CFBundleVersion</key><string>";
    const END: &str = "</string></dict></plist>\n";
    const SIZE: usize = PREFIX.len()
        + HELPER_IDENTIFIER.len()
        + NAME.len()
        + MIDDLE.len()
        + 2 * super::VERSION.len()
        + END.len();

    #[used]
    #[unsafe(link_section = "__TEXT,__info_plist")]
    static INFO_PLIST_SECTION: [u8; SIZE] = {
        let parts = [
            PREFIX,
            HELPER_IDENTIFIER,
            NAME,
            super::VERSION,
            MIDDLE,
            super::VERSION,
            END,
        ];
        let mut bytes = [0; SIZE];
        let mut tail = bytes.as_mut_slice();
        let mut i = 0;
        while i < parts.len() {
            let part = parts[i].as_bytes();
            let (slot, rest) = tail.split_at_mut(part.len());
            slot.copy_from_slice(part);
            tail = rest;
            i += 1;
        }
        bytes
    };
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        #[cfg(target_os = "linux")]
        (Some(flag), None) if flag == "--install" => evb_updater::linux::install(),
        #[cfg(target_os = "linux")]
        (Some(flag), Some(staging)) if flag == "--relaunch" => {
            let (tag, notice, incomplete) = (args.next(), args.next(), args.next());
            let patience = evb_updater::linux::PATIENCE;
            #[cfg(feature = "fixture")]
            let patience = std::env::var("EVB_UPDATE_HELPER_PATIENCE_MS")
                .ok()
                .and_then(|time| time.parse().ok())
                .map_or(patience, std::time::Duration::from_millis);
            evb_updater::linux::relaunch(
                staging.as_ref(),
                tag.as_ref().and_then(|tag| tag.to_str()),
                notice.as_ref().and_then(|notice| notice.to_str()),
                incomplete.as_ref().and_then(|notice| notice.to_str()),
                patience,
            )
        }
        (Some(flag), None) if flag == "--handoff" => run(Mode::Handoff),
        (Some(flag), None) if flag == "--move" => run(Mode::Move),
        (Some(flag), None) if flag == "--recover" => run(Mode::Recover),
        (Some(flag), None) if flag == "--build-info" => {
            println!("{}", evb_updater::build_info(env!("CARGO_BIN_NAME")));
            ExitCode::SUCCESS
        }
        (Some(flag), None) if flag == "--version" => {
            println!(
                "evb-update-helper {} handoff schema {}",
                VERSION, HANDOFF_SCHEMA
            );
            ExitCode::SUCCESS
        }
        #[cfg(all(target_os = "macos", feature = "fixture"))]
        (Some(flag), Some(time)) if flag == evb_updater::macos::fixture::RUN_FLAG => {
            let time = time.to_str().and_then(|time| time.parse().ok());
            std::thread::sleep(std::time::Duration::from_millis(time.unwrap_or(0)));
            ExitCode::SUCCESS
        }
        // Stands in for the app's own proxy, which also ends with its input.
        #[cfg(all(target_os = "macos", feature = "fixture"))]
        (Some(proxy), None)
            if proxy == evb_updater::mcp_proxy::NATIVE_ARG
                || evb_updater::mcp_proxy::is_legacy_script(&proxy) =>
        {
            let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
            ExitCode::SUCCESS
        }
        _ => ExitCode::from(USAGE),
    }
}

#[cfg(target_os = "macos")]
const HANDOFF_SCHEMA: u32 = evb_updater::macos::HANDOFF_SCHEMA;
#[cfg(not(target_os = "macos"))]
const HANDOFF_SCHEMA: u32 = evb_updater::linux::HANDOFF_SCHEMA;

enum Mode {
    Handoff,
    /// EVB Viewer Next installs EVB Viewer.
    Move,
    Recover,
}

#[cfg(target_os = "macos")]
fn run(mode: Mode) -> ExitCode {
    use std::path::Path;

    use evb_updater::macos::{
        HELPER_EXECUTABLE, HandoffManifest, HelperConfig, LaunchServices, MacVerifier, Recheck,
        Rechecked, Recovery, Timeouts, recover, run_handoff,
    };
    use evb_updater::{
        CheckRequest, PublisherPolicy, PublisherVerifier, Refusal, ReleaseTag, Updater,
    };

    struct Selector(Result<(Updater, ReleaseTag), Refusal>);

    impl Recheck for Selector {
        fn recheck(
            &self,
            staging: &Path,
            handoff: &HandoffManifest,
            verifier: &dyn PublisherVerifier,
        ) -> Result<Rechecked, Refusal> {
            let (updater, running) = self.0.as_ref().map_err(Clone::clone)?;
            let request = CheckRequest {
                running,
                channel: handoff.channel.into(),
                native_nightly: handoff.native_nightly,
                cohort: handoff.cohort.as_deref(),
            };
            let stage = updater.recheck(&request, staging, verifier)?;
            Ok(Rechecked {
                version: stage.tag().clone(),
                guard: Box::new(stage),
            })
        }
    }

    let Ok(exe) = std::env::current_exe().and_then(|exe| exe.canonicalize()) else {
        return ExitCode::from(USAGE);
    };
    let (Some(staging), Some(HELPER_EXECUTABLE)) =
        (exe.parent(), exe.file_name().and_then(|name| name.to_str()))
    else {
        return ExitCode::from(USAGE);
    };

    let moves = matches!(mode, Mode::Move);
    if let Mode::Recover = mode {
        #[cfg(feature = "fixture")]
        let recover =
            if std::env::var_os("EVB_UPDATE_HELPER_FIXTURE").is_some_and(|value| value == "1") {
                evb_updater::macos::fixture::recover
            } else {
                recover
            };
        return match recover(staging) {
            Ok(Recovery::Resolved(outcome)) => {
                println!("{}", serde_json::to_string(&outcome).unwrap_or_default());
                ExitCode::from(outcome.exit_code())
            }
            Ok(other) => {
                println!("{other:?}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                ExitCode::from(1)
            }
        };
    }

    let mut stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();

    #[cfg(feature = "fixture")]
    if std::env::var_os("EVB_UPDATE_HELPER_FIXTURE").is_some_and(|value| value == "1") {
        use evb_updater::macos::fixture;
        let config = HelperConfig {
            policy: Ok(fixture::POLICY),
            own: Ok(if moves {
                fixture::NEXT_POLICY
            } else {
                fixture::POLICY
            }),
            recheck: &fixture::LocalRecheck,
            make_verifier: MacVerifier::fixture,
            launcher: &fixture::FixtureLaunch,
            timeouts: fixture::timeouts(),
        };
        return ExitCode::from(run_handoff(staging, &exe, &config, &mut stdin, &mut stdout));
    }

    let selector = Selector(if moves {
        // Whatever version it has, it is newer than Next.
        Updater::for_successor().map(|updater| (updater, evb_updater::successor::before_any()))
    } else {
        Updater::for_this_build().and_then(|updater| {
            let running = ReleaseTag::this_build().ok_or(Refusal::UnsupportedTrustPath(
                "no running version was compiled into the helper",
            ))?;
            Ok((updater, running))
        })
    });
    // Without an updater nothing is trusted and the session refuses before the app quits.
    let policy = selector
        .0
        .as_ref()
        .map(|(updater, _)| *updater.policy())
        .map_err(Clone::clone);
    let own = evb_updater::Target::this_build()
        .ok_or(Refusal::UnsupportedTarget("unknown system or architecture"))
        .and_then(PublisherPolicy::for_this_build);
    let config = HelperConfig {
        policy,
        own,
        recheck: &selector,
        make_verifier: MacVerifier::new,
        launcher: &LaunchServices,
        timeouts: if moves {
            Timeouts::of_a_move()
        } else {
            Timeouts::default()
        },
    };
    ExitCode::from(run_handoff(staging, &exe, &config, &mut stdin, &mut stdout))
}

#[cfg(not(target_os = "macos"))]
fn run(_mode: Mode) -> ExitCode {
    eprintln!("evb-update-helper has no such handoff on this system.");
    ExitCode::from(USAGE)
}
