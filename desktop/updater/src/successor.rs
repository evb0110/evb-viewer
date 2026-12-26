//! The move from EVB Viewer Next to EVB Viewer. The last Next stages a native
//! EVB Viewer through [`crate::Updater::for_successor`], puts it in place
//! while it still runs itself and then starts it. EVB Viewer removes the Next
//! app later, once it holds all of Next's work.
//!
//! Neither side touches a profile here.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::{Blocked, PublisherPolicy, PublisherVerifier, ReleaseTag, VerifiedStage};

/// An installed EVB Viewer that is the native app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Native {
    pub app: PathBuf,
    /// Its registered version, if it is one of ours.
    pub version: Option<ReleaseTag>,
}

/// What an attempt to remove the EVB Viewer Next app came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NextApp {
    /// This user has no such app.
    Gone,
    /// It is still there: it runs, or its uninstaller has only just started.
    Later,
    /// This folder of the app also holds something that no release installed.
    /// All of it stays.
    Kept(PathBuf),
}

/// Starts the app that was installed. It only asks the system to: the answer
/// says nothing about whether the app runs. Dropped, nothing starts.
pub type Open = Box<dyn FnOnce() -> Result<(), Blocked> + Send>;

/// Where EVB Viewer belongs on this system.
pub trait Place: PublisherVerifier + Send + Sync {
    /// The staging directory, apart from the one of Next's own updates.
    fn staging(&self) -> &Path;
    fn native(&self) -> Option<Native>;
    /// Whether an EVB Viewer that runs is in the way.
    fn occupied(&self) -> Result<bool, String>;
    /// What stays in the way of [`Self::install`], known without a download.
    fn obstacle(&self) -> Option<Blocked>;
    /// The place that only this user has, where no rights are needed. `None` if
    /// this is it or the system has none.
    fn for_this_user(&self) -> Option<Arc<dyn Place>> {
        None
    }
    /// The folder of the EVB Viewer for everyone, if only its administrator can
    /// change it by hand. `None` where the system has another way.
    fn folder(&self) -> Option<&Path> {
        None
    }
    /// The way to change this place through an administrator, who does it by
    /// hand. No code of the app runs with their rights. `None` where that is
    /// not offered.
    fn with_administrator(&self) -> Option<Arc<dyn Place>> {
        None
    }
    /// Settles a move that was cut, with the previous EVB Viewer back if the new
    /// one never got as far as a page. `false` while that one may still get there.
    fn recover(&self) -> Result<bool, String> {
        Ok(true)
    }
    /// An app that was at this place and could not go back.
    fn kept(&self) -> Result<Option<PathBuf>, String> {
        Ok(None)
    }
    /// Installs the verified stage. Until this succeeds an EVB Viewer that was
    /// there before still works. `proceed` is asked once, just before the first
    /// step that cannot be taken back, and `false` ends the installation there.
    /// An installation without such a step does not ask.
    /// `cancelled` can be asked at any time and ends a long wait before that.
    /// Where the system lets us, the last such step is part of [`Open`] and the
    /// previous app is kept until the new one has drawn a page.
    fn install(
        &self,
        stage: VerifiedStage,
        cohort: Option<&str>,
        policy: &PublisherPolicy,
        proceed: &dyn Fn() -> bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Open, Blocked>;
    /// Only asks the system to start `app`. It says nothing about whether it runs.
    fn launch(&self, app: &Path) -> Result<(), String>;
}

/// What Next asks EVB Viewer's feed with: every release there is newer.
pub fn before_any() -> ReleaseTag {
    ReleaseTag::parse_tag("v0.0.0").expect("a valid tag")
}

/// The place for EVB Viewer, seen from the running EVB Viewer Next.
#[cfg(any(windows, target_os = "macos"))]
pub fn beside_next() -> Result<Arc<dyn Place>, String> {
    #[cfg(windows)]
    let place = crate::windows::successor::Successor::for_this_user()?;
    #[cfg(target_os = "macos")]
    let place = crate::macos::successor::Successor::beside(&own_bundle()?)
        .map_err(|error| error.to_string())?;
    Ok(Arc::new(place))
}

/// Removes the EVB Viewer Next app from beside the running EVB Viewer. Its
/// profile stays. Does nothing while Next runs or where the package manager
/// owns it. An error says nothing about whether the app is still there.
///
/// `record` names the app while macOS deletes it, so that the next call can
/// finish what was cut.
pub fn remove_next(record: &Path) -> Result<NextApp, String> {
    #[cfg(windows)]
    {
        let _ = record;
        crate::windows::successor::remove_next().map_err(|error| error.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::successor::remove_next(&own_bundle()?, record)
            .map_err(|error| error.to_string())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = record;
        Ok(NextApp::Gone)
    }
}

/// Whether the EVB Viewer that runs has more than one window, which it only keeps
/// together if the reader quits the whole app.
#[cfg(windows)]
pub fn has_several_windows() -> Result<bool, String> {
    crate::windows::successor::has_several_windows().map_err(|error| error.to_string())
}

/// Asks the EVB Viewer that runs to close. Its own questions stay, and it may refuse.
#[cfg(windows)]
pub fn ask_to_close() -> Result<(), String> {
    crate::windows::successor::ask_to_close().map_err(|error| error.to_string())
}

/// What removes the running EVB Viewer Next, if this user can do that safely.
#[cfg(windows)]
pub fn own_uninstaller() -> Result<Option<PathBuf>, String> {
    std::env::current_exe()
        .and_then(|exe| crate::windows::successor::own_uninstaller(&exe))
        .map_err(|error| error.to_string())
}

/// Staging directories Next leaves in the user's caches.
pub const NEXT_CACHES: &[&str] = if cfg!(windows) {
    &["evb-viewer-next-updater", "evb-viewer-next-successor"]
} else {
    &[
        "com.evb.viewer.next.update",
        "com.evb.viewer.next.successor",
        "com.evb.viewer.next.image",
    ]
};

#[cfg(target_os = "macos")]
pub fn own_bundle() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| error.to_string())?;
    exe.parent()
        .filter(|dir| dir.ends_with("Contents/MacOS"))
        .and_then(|dir| dir.ancestors().nth(2))
        .filter(|bundle| bundle.extension().is_some_and(|ext| ext == "app"))
        .map(Path::to_owned)
        .ok_or_else(|| "not running in an application bundle".to_owned())
}
