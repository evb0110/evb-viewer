//! The move from EVB Viewer Next to EVB Viewer. The last Next stages a native
//! EVB Viewer through [`crate::Updater::for_successor`], puts it in place
//! while it still runs itself and then starts it. Next stays installed.
//!
//! Neither side touches a profile here.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::{Blocked, Channel, PublisherPolicy, PublisherVerifier, ReleaseTag, VerifiedStage};

/// An installed EVB Viewer that is the native app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Native {
    pub app: PathBuf,
    /// Its registered version, if it is one of ours.
    pub version: Option<ReleaseTag>,
}

impl Native {
    /// Next can hand over only to a Stable release.
    pub fn stable_at_least(&self, tag: &ReleaseTag) -> bool {
        self.version
            .as_ref()
            .is_some_and(|version| version.channel() == Channel::Stable && version >= tag)
    }
}

/// Starts the app that was installed. It only asks the system to: the answer
/// says nothing about whether the app runs. Dropped, nothing starts.
pub type Open = Box<dyn FnOnce() -> Result<(), Blocked> + Send>;

/// Where EVB Viewer belongs on this system.
pub trait Place: PublisherVerifier + Send + Sync {
    /// The staging directory, apart from the one of Next's own updates.
    fn staging(&self) -> &Path;
    fn native(&self) -> Option<Native>;
    /// An installed Stable that already satisfies the offer.
    fn ready_made(&self, tag: &ReleaseTag) -> Option<Native> {
        self.native().filter(|native| native.stable_at_least(tag))
    }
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

/// Read-only discovery for the action offered after the work has moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NextApp {
    Missing,
    Installed(PathBuf),
    /// A Windows uninstaller might delete files that belong to the reader.
    CheckFolder(PathBuf),
    Unreadable(PathBuf),
    /// The exact bundle that version 0.2.0 moved aside.
    Hidden(PathBuf),
}

#[cfg(windows)]
pub use crate::windows::successor::installed_next;

#[cfg(target_os = "macos")]
pub use crate::macos::successor::{hidden_next, next_bundle_in};

/// Only suggest the package manager for a Next executable it owns.
#[cfg(target_os = "linux")]
pub fn next_package(root: &Path) -> Option<PathBuf> {
    let exe = "/opt/EVB Viewer Next/evb-viewer-next";
    let path = root.join(&exe[1..]);
    let list = root.join("var/lib/dpkg/info/evb-viewer-next.list");
    (path.is_file()
        && std::fs::read_to_string(list)
            .ok()?
            .lines()
            .any(|name| name == exe))
    .then_some(path)
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn finding_the_next_package_leaves_its_program_in_place() {
    let root = tempfile::tempdir().unwrap();
    let exe = root.path().join("opt/EVB Viewer Next/evb-viewer-next");
    let list = root.path().join("var/lib/dpkg/info/evb-viewer-next.list");
    for file in [&exe, &list] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    }
    std::fs::write(&exe, "program").unwrap();
    assert_eq!(next_package(root.path()), None);
    std::fs::write(&list, "/opt/EVB Viewer Next/evb-viewer-next\n").unwrap();
    assert_eq!(next_package(root.path()).as_ref(), Some(&exe));
    assert_eq!(std::fs::read(exe).unwrap(), b"program");
}

#[cfg(target_os = "macos")]
fn own_bundle() -> Result<PathBuf, String> {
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
