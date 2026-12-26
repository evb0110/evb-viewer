//! macOS native-to-native update handoff: a separately signed, versioned
//! helper outside the bundle it replaces (docs/gpui-migration.md D18, 13.1
//! "Native to native on macOS", 13.3 items 4 and 5).
//!
//! - [`MacVerifier`] is the selector's [`crate::PublisherVerifier`]: it extracts
//!   the update ZIP into the staging directory and accepts only a bundle whose
//!   code identity, designated requirement, nested code and Gatekeeper
//!   assessment match the Developer ID team pinned at build time and the
//!   installed bundle's own designated requirement.
//! - The app copies the helper out of its bundle into the staging directory
//!   ([`prepare_helper`]) and starts it ([`spawn_helper`]). It commits only
//!   after preservation. A cancelled quit tells the helper to stop.
//! - The helper re-verifies the staged copy, waits until no
//!   process runs from the installed bundle and no ShipIt install is active,
//!   exchanges the two bundles atomically on one volume, verifies the result,
//!   relaunches through LaunchServices and swaps back if the new version never
//!   acknowledges its launch. Every step is journaled, so an interruption is
//!   resolved by [`acknowledge_launch`] or [`recover`].
//! - The new version acknowledges at its first drawn page or Start page. The
//!   previous bundle goes only after the installed one, which left that
//!   receipt, has passed the complete check again.
//! - The way back: EVB Viewer also accepts its Electron edition at a higher
//!   version. That bundle has no helper and never acknowledges. The helper
//!   counts it as started once one main process has kept running from it for
//!   [`Timeouts::stays_up`], and keeps the previous bundle until then.
//! - The move: EVB Viewer Next installs EVB Viewer with its own helper, in the
//!   staging directory of EVB Viewer and by the same steps ([`MOVE_FLAG`]). So
//!   the new EVB Viewer confirms its start like after any update, and the app
//!   it replaced comes back if it does not get that far.
//! - Without the rights for the app of all users, the user can have a copy in the
//!   Applications folder of the home folder ([`place_copy`]). The update then
//!   replaces that copy by the same steps, and the app of all users stays as it
//!   is. If the new version does not stay, the app that asked opens again.
//!
//! Nothing here asks for elevation, strips quarantine, terminates a process
//! or bypasses LaunchServices. A bundle the user cannot replace is left in place.

mod bundle;
mod handoff;
mod image;
mod install;
mod journal;
mod opening;
mod own_copy;
mod process;
mod signature;
pub(crate) mod successor;
mod swap;

use serde::{Deserialize, Serialize};
use std::{fmt, io};

use crate::{Blocked, Problem};

pub use handoff::{
    HandoffChannel, HandoffManifest, HelperConfig, HelperHandle, MOVE_FLAG, prepare_helper,
    run_handoff, spawn_helper, staging_dir,
};
pub use image::{image_place, is_administrator, recover_image};
pub use install::{
    LaunchServices, Launcher, Outcome, Recheck, Rechecked, Recovery, Timeouts, acknowledge_launch,
    forget, obstacle, recover, report_launch,
};
pub use journal::{Journal, Phase};
pub use own_copy::{
    Placed, copy_not_opened, newer_copy, open_copy, own_copy, place_copy, report_copy_started,
    start_is_awaited,
};
pub use process::shipit_install_running;
pub use signature::MacVerifier;
pub use successor::next_bundle_contents;
pub use swap::can_swap;

#[cfg(feature = "fixture")]
pub use install::fixture;

/// Name of the helper inside `Contents/MacOS` and inside the staging directory.
pub const HELPER_EXECUTABLE: &str = "evb-update-helper";
/// Code signing identifier of the helper, embedded in its `__info_plist`.
pub const HELPER_IDENTIFIER: &str = crate::Identity::THIS_BUILD.helper_id();
/// What the app writes beside the copied helper.
pub const HANDOFF_FILE: &str = "handoff.json";
pub const HANDOFF_SCHEMA: u32 = 1;
pub const JOURNAL_FILE: &str = "journal.json";
/// Written by the new version once it is usable ([`acknowledge_launch`]).
pub const ACK_FILE: &str = "launch-ack.json";
/// The selector's staging lock, shared with the helper.
pub use crate::STAGE_LOCK_FILE as LOCK_FILE;
/// The selector's private scratch directory; the bundle is extracted below it.
pub const SCRATCH_DIR: &str = "scratch";

/// Why the handoff stopped or what an interrupted transaction resolved to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    /// A handoff file, journal or archive entry is malformed or unsafe.
    Invalid,
    /// No trust pin, or a code signature, requirement or assessment failed.
    Untrusted,
    /// The bundle is not the staged version or does not move forward.
    Version,
    /// The bundle runs from a read-only volume or a translocated copy.
    ReadOnly,
    /// Replacing the bundle needs another user's or an administrator's rights.
    NeedsAuthorization,
    /// The staged copy and the installed bundle are on different volumes.
    CrossVolume,
    /// The user may not write to the staging directory.
    Staging,
    /// The volume cannot exchange two directories atomically.
    SwapUnsupported,
    /// The app or another process from the bundle did not exit in time.
    AppStillRunning,
    /// Squirrel.Mac's ShipIt is still installing into the bundle.
    ShipItActive,
    /// The app cancelled its quit before committing.
    Cancelled,
    /// Another process holds the staging directory.
    Busy,
    /// The release service could not be reached for the handoff recheck.
    Unavailable,
    /// The new version did not start.
    LaunchFailed,
    /// The helper stopped before finishing; resolved on recovery.
    Interrupted,
    /// The volume is full.
    NoSpace,
    Io,
}

impl From<Reason> for Problem {
    fn from(reason: Reason) -> Self {
        match reason {
            Reason::Invalid | Reason::Untrusted => Self::Unverified,
            Reason::Version => Self::Changed,
            Reason::ReadOnly | Reason::CrossVolume | Reason::SwapUnsupported => Self::Misplaced,
            Reason::NeedsAuthorization => Self::NeedsAdministrator,
            Reason::Staging => Self::UpdateFolder,
            Reason::AppStillRunning => Self::StillRunning,
            Reason::ShipItActive | Reason::Busy => Self::Busy,
            Reason::Unavailable => Self::Network,
            Reason::LaunchFailed => Self::DidNotStart,
            Reason::Interrupted => Self::Interrupted,
            Reason::NoSpace => Self::NoSpace,
            Reason::Cancelled | Reason::Io => Self::Other,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub reason: Reason,
    pub detail: String,
}

impl Error {
    pub(crate) fn new(reason: Reason, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
        }
    }

    pub(crate) fn io(context: &str, error: io::Error) -> Self {
        let reason = match error.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Reason::NoSpace,
            _ => Reason::Io,
        };
        Self::new(reason, format!("{context}: {error}"))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:?}: {}", self.reason, self.detail)
    }
}

impl std::error::Error for Error {}

impl From<Error> for Blocked {
    fn from(error: Error) -> Self {
        Self::new(error.reason.into(), error.to_string())
    }
}
