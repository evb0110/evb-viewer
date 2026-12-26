//! Why the installed version stays, on every system.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::Refusal;

/// What is in the way of an update, as far as the user can act on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Problem {
    /// The password was wrong or the dialog was closed.
    NotAuthorized,
    /// The desktop has nothing that could ask for a password.
    NoPasswordDialog,
    /// Only an administrator may change this installation.
    NeedsAdministrator,
    /// This copy did not come from a package or setup that could replace it.
    ByHand,
    /// The new app is another package than this one, so a person installs it and
    /// removes this one.
    AnotherPackage,
    /// The app cannot be replaced where it is, such as on a disk image.
    Misplaced,
    /// The folder for downloads is there, but this user may not write to it.
    UpdateFolder,
    /// Another program is installing software.
    Busy,
    /// The app, or something that holds its files, did not end.
    StillRunning,
    Dependencies,
    NoSpace,
    Network,
    /// The download or its signature is not what the release promises.
    Unverified,
    /// Another release took the place of this one.
    Changed,
    /// The new version was installed and did not start.
    DidNotStart,
    /// The disk image for an administrator did not open after the quit.
    NotOpened,
    /// An earlier update has to be settled first.
    Interrupted,
    /// The new version is only complete after a restart of the computer.
    RestartComputer,
    /// The package manager or setup was cut off before it had finished with the
    /// new version.
    Incomplete,
    Other,
}

impl Problem {
    /// Whether the same download may well install the next time. Otherwise a
    /// new check has to come first.
    pub fn keeps_download(self) -> bool {
        match self {
            Self::NotAuthorized
            | Self::NoPasswordDialog
            | Self::NeedsAdministrator
            | Self::ByHand
            | Self::AnotherPackage
            | Self::Misplaced
            | Self::UpdateFolder
            | Self::Busy
            | Self::StillRunning
            | Self::Dependencies
            | Self::NoSpace
            | Self::Network
            | Self::NotOpened => true,
            Self::Unverified
            | Self::Changed
            | Self::DidNotStart
            | Self::Interrupted
            | Self::RestartComputer
            | Self::Incomplete
            | Self::Other => false,
        }
    }
}

impl From<&Refusal> for Problem {
    fn from(refusal: &Refusal) -> Self {
        match refusal {
            Refusal::Unavailable(_) => Self::Network,
            Refusal::Storage(_) => Self::NoSpace,
            Refusal::Busy => Self::Busy,
            Refusal::Metadata(_) | Refusal::Integrity(_) | Refusal::Publisher(_) => {
                Self::Unverified
            }
            refusal if refusal.replaced() => Self::Changed,
            _ => Self::Other,
        }
    }
}

/// A [`Problem`] with what the system said about it, which is for the log and
/// the technical details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocked {
    pub problem: Problem,
    pub detail: String,
}

impl Blocked {
    pub fn new(problem: Problem, detail: impl Into<String>) -> Self {
        Self {
            problem,
            detail: detail.into(),
        }
    }
}

impl From<String> for Blocked {
    fn from(detail: String) -> Self {
        Self::new(Problem::Other, detail)
    }
}

impl From<&str> for Blocked {
    fn from(detail: &str) -> Self {
        Self::new(Problem::Other, detail)
    }
}

impl From<Refusal> for Blocked {
    fn from(refusal: Refusal) -> Self {
        Self::new(Problem::from(&refusal), refusal.to_string())
    }
}

impl fmt::Display for Blocked {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:?}: {}", self.problem, self.detail)
    }
}
