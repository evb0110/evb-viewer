//! Whether Windows draws with the graphics driver. A driver that cannot make
//! or keep a window's device is replaced inside GPUI's renderer. One that ends
//! the process leaves this module's marker, and the next start does without it.
#[cfg(windows)]
use gpui::App;
#[cfg(windows)]
use gpui_platform_windows::graphics_fallback as fallback;
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

const FILE: &str = ".graphics-start";
const STARTING: &str = "starting";
const SOFTWARE: &str = "software";
/// The driver gets another chance after this, as it may have been repaired.
const RETRY_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// A driver that draws this long after the first window has started well.
#[cfg(windows)]
const SETTLE: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq, Eq)]
enum Draw {
    WithDriver,
    InSoftware { news: bool },
}

/// Notes that a start is under way and says how it should draw.
fn begin(marker: &Path, now: SystemTime) -> Draw {
    let found = fs::read_to_string(marker).unwrap_or_default();
    let recent = || {
        fs::metadata(marker)
            .and_then(|file| file.modified())
            .is_ok_and(|written| {
                now.duration_since(written)
                    .is_ok_and(|age| age < RETRY_AFTER)
            })
    };
    if found == SOFTWARE && recent() {
        return Draw::InSoftware { news: false };
    }
    let failed = found == STARTING;
    if let Err(error) = fs::write(marker, if failed { SOFTWARE } else { STARTING }) {
        crate::app_log::error(&format!("the start of drawing is not recorded: {error}"));
    }
    if failed {
        Draw::InSoftware { news: true }
    } else {
        Draw::WithDriver
    }
}

/// Ends what `begin` noted. A driver given up during this start stays so for a day.
fn settle(marker: &Path, in_software: bool) {
    if fs::read_to_string(marker).is_ok_and(|found| found == STARTING) {
        let _ = if in_software {
            fs::write(marker, SOFTWARE)
        } else {
            fs::remove_file(marker)
        };
    }
}

#[cfg(windows)]
static MARKER: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Runs before GPUI touches the driver. The receiver hears once when it is given up.
#[cfg(windows)]
pub(super) fn prepare(profile: Option<&Path>) -> futures::channel::mpsc::UnboundedReceiver<()> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    simulate();
    if let Some(profile) = profile {
        let marker = MARKER.get_or_init(|| profile.join(FILE));
        match begin(marker, SystemTime::now()) {
            Draw::WithDriver => crate::store::drill::crash_at("graphics:crash"),
            Draw::InSoftware { news } => {
                fallback::draw_in_software();
                if news {
                    let _ = tx.unbounded_send(());
                }
            }
        }
    }
    fallback::on_driver_failure(move || {
        let _ = tx.unbounded_send(());
    });
    rx
}

/// Called when the start has gone well or the app ends in order.
#[cfg(windows)]
pub(super) fn settled() {
    if let Some(marker) = MARKER.get() {
        settle(marker, fallback::draws_in_software());
    }
}

/// Watches the first seconds of drawing and tells the user once if the driver failed.
#[cfg(windows)]
pub(super) fn watch(mut failed: futures::channel::mpsc::UnboundedReceiver<()>, cx: &mut App) {
    use futures::StreamExt as _;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(SETTLE).await;
        settled();
        if failed.next().await.is_some() {
            cx.update(|cx| {
                let text = cx
                    .global::<crate::shell::settings::Settings>()
                    .active
                    .strings
                    .text("errors.workspace.graphicsDriverFailed")
                    .to_owned();
                crate::workspace::session::add_lasting_notice(text, cx);
            });
        }
    })
    .detach();
}

/// Imitates a failing driver when a drill of an unpackaged build asks for it.
#[cfg(windows)]
pub(crate) fn simulate() {
    match crate::store::drill::fault() {
        Some("graphics:window") => fallback::simulate(fallback::Drill::Window),
        Some("graphics:loss") => fallback::simulate(fallback::Drill::Loss),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_that_ended_while_drawing_is_followed_by_a_day_in_software() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        let now = SystemTime::now() + Duration::from_secs(1);
        assert_eq!(begin(&marker, now), Draw::WithDriver);
        // The process ended here.
        assert_eq!(begin(&marker, now), Draw::InSoftware { news: true });
        settle(&marker, true);
        assert_eq!(begin(&marker, now), Draw::InSoftware { news: false });
        settle(&marker, true);
        assert_eq!(begin(&marker, now + RETRY_AFTER), Draw::WithDriver);
    }

    #[test]
    fn a_good_start_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        for _ in 0..2 {
            assert_eq!(begin(&marker, SystemTime::now()), Draw::WithDriver);
            settle(&marker, false);
            assert!(!marker.exists());
        }
    }

    #[test]
    fn a_driver_given_up_during_the_start_is_not_tried_at_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        let now = SystemTime::now() + Duration::from_secs(1);
        assert_eq!(begin(&marker, now), Draw::WithDriver);
        settle(&marker, true);
        assert_eq!(begin(&marker, now), Draw::InSoftware { news: false });
    }
}
