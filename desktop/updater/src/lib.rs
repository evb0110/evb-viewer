//! EVB Viewer's native successor updater (docs/gpui-migration.md D18, 13.1).
//!
//! The selector picks an eligible, strictly newer release from the Landing
//! rollout service, authenticates it independently against GitHub's release
//! record, stages verified bytes outside the live install and rechecks all of
//! it at handoff. Everything it trusts is pinned at build time; unsupported
//! targets and trust paths are refused.
//!
//! Platform handoff lives in [`windows`] (launcher beside NSIS), `macos`
//! (signed helper) and [`linux`] (package installed by a root helper); [`health`] owns the startup and failed-attempt markers.

#[cfg(all(feature = "fixture", not(debug_assertions)))]
compile_error!("the `fixture` feature trusts a test CA and must never reach an optimized build");

mod durable;
pub mod health;
mod identity;
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod mcp_proxy;
mod problem;
mod selector;
pub mod successor;
mod transport;
mod version;
pub mod windows;

use std::fmt;
use std::path::Path;

pub use durable::{sync_file, sync_file_with};
pub use identity::Identity;
pub use problem::{Blocked, Problem};
pub use selector::{
    Candidate, CheckRequest, STAGE_LOCK_FILE, Selection, StageLock, Updater, VerifiedStage,
    staged_setup,
};
pub use version::{APP_VERSION, Channel, ReleaseTag};

/// Package verification runs this before signing and again on the installed
/// files. Never read the environment of the process doing the verification.
pub fn build_info(binary: &str) -> serde_json::Value {
    serde_json::json!({
        "binary":binary,
        "version":APP_VERSION,
        "distribution":option_env!("EVB_APP_DISTRIBUTION").filter(|s| !s.is_empty()).unwrap_or("next"),
        "platform":std::env::consts::OS,
        "arch":std::env::consts::ARCH,
        "release":ReleaseTag::this_build().is_some(),
        "fixture":cfg!(feature = "fixture"),
        "debug":cfg!(debug_assertions),
        "macTeam":option_env!("EVB_MACOS_DEVELOPER_TEAM_ID").filter(|s| !s.is_empty()),
        "windowsPublisher":option_env!("EVB_WINDOWS_UPDATER_PUBLISHER").filter(|s| !s.is_empty()),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    MacOs,
    Windows,
    Linux,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    X64,
    Arm64,
}

impl Arch {
    /// The token electron-builder puts in file and feed names.
    fn token(self) -> &'static str {
        match self {
            Self::X64 => "x64",
            Self::Arm64 => "arm64",
        }
    }

    /// Debian's name, in package fields and in the names of debs.
    fn debian(self) -> &'static str {
        match self {
            Self::X64 => "amd64",
            Self::Arm64 => "arm64",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub os: Os,
    pub arch: Arch,
}

impl Target {
    /// The system and architecture this binary was compiled for, which is what
    /// the installer must match (an x64 build under emulation updates as x64).
    pub fn this_build() -> Option<Self> {
        let os = match std::env::consts::OS {
            "macos" => Os::MacOs,
            "windows" => Os::Windows,
            "linux" => Os::Linux,
            _ => return None,
        };
        let arch = match std::env::consts::ARCH {
            "x86_64" => Arch::X64,
            "aarch64" => Arch::Arm64,
            _ => return None,
        };
        Some(Self { os, arch })
    }

    /// The product pin disambiguates two installers with the same dated version.
    fn feed(self, tag: &ReleaseTag, product: Channel) -> Result<Feed, Refusal> {
        let version = tag.version();
        let (feed, product) = match (product, tag.channel()) {
            (_, Channel::Stable) => ("latest", "EVB-Viewer"),
            (Channel::Stable, Channel::Nightly) => ("native-nightly", "EVB-Viewer"),
            (Channel::Nightly, Channel::Nightly) => ("next", "EVB-Viewer-Next"),
        };
        match (self.os, self.arch) {
            // Both ship Apple Silicon only.
            (Os::MacOs, Arch::Arm64) => Ok(Feed {
                metadata: Some(format!("{feed}-mac.yml")),
                artifact: format!("{product}-{version}-arm64.zip"),
            }),
            (Os::Windows, arch) => Ok(Feed {
                metadata: Some(format!("{feed}-win-{}.yml", arch.token())),
                artifact: format!("{product}-{version}-{}-setup.exe", arch.token()),
            }),
            (Os::MacOs, Arch::X64) => {
                Err(Refusal::UnsupportedTarget("macOS x64 has no update feed"))
            }
            // GitHub's release record names, sizes and hashes the deb itself.
            (Os::Linux, arch) => Ok(Feed {
                metadata: None,
                artifact: format!("{product}-{version}-{}.deb", arch.debian()),
            }),
        }
    }
}

pub(crate) struct Feed {
    /// The electron-builder file beside the artifact. A deb has none.
    pub metadata: Option<String>,
    pub artifact: String,
}

/// Who must have signed the installer. Pinned when the binary is built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublisherPolicy {
    /// Developer ID team and the production bundle identifier.
    MacDeveloperId {
        team_id: &'static str,
        bundle_id: &'static str,
    },
    /// Enrolled Windows Authenticode publisher (exact certificate common name).
    WindowsAuthenticode { publisher: &'static str },
    /// The authorized unenrolled Windows stage (docs/release-channels.md):
    /// GitHub's own asset digest over pinned TLS is the trust path.
    WindowsUnenrolled,
    /// A deb carries no publisher signature. It takes the same trust path as
    /// unenrolled Windows, once in the app and again as root.
    LinuxPackage,
}

impl PublisherPolicy {
    /// Reads `EVB_MACOS_DEVELOPER_TEAM_ID` and `EVB_WINDOWS_UPDATER_PUBLISHER`
    /// at compile time, the same names `release.yml` uses. Never at run time.
    pub fn for_this_build(target: Target) -> Result<Self, Refusal> {
        Self::from_pins(
            target,
            option_env!("EVB_MACOS_DEVELOPER_TEAM_ID"),
            option_env!("EVB_WINDOWS_UPDATER_PUBLISHER"),
        )
    }

    /// The same publisher, for another of its products.
    pub(crate) fn of_product(self, product: Identity) -> Self {
        match self {
            Self::MacDeveloperId { team_id, .. } => Self::MacDeveloperId {
                team_id,
                bundle_id: product.bundle_id(),
            },
            other => other,
        }
    }

    fn from_pins(
        target: Target,
        team_id: Option<&'static str>,
        publisher: Option<&'static str>,
    ) -> Result<Self, Refusal> {
        match target.os {
            Os::MacOs => match team_id {
                Some(team_id)
                    if team_id.len() == 10
                        && team_id
                            .bytes()
                            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit()) =>
                {
                    Ok(Self::MacDeveloperId {
                        team_id,
                        bundle_id: Identity::THIS_BUILD.bundle_id(),
                    })
                }
                Some(_) => Err(Refusal::UnsupportedTrustPath(
                    "the pinned macOS team ID is malformed",
                )),
                None => Err(Refusal::UnsupportedTrustPath(
                    "no macOS Developer ID team was pinned at build time",
                )),
            },
            Os::Windows => match publisher {
                None | Some("") => Ok(Self::WindowsUnenrolled),
                Some(pin)
                    if pin.trim() != pin
                        || pin.chars().any(char::is_control)
                        || pin.contains('=') =>
                {
                    Err(Refusal::UnsupportedTrustPath(
                        "the pinned Windows publisher is malformed",
                    ))
                }
                Some(publisher) => Ok(Self::WindowsAuthenticode { publisher }),
            },
            Os::Linux => Ok(Self::LinuxPackage),
        }
    }

    #[cfg(feature = "fixture")]
    fn matches(self, target: Target) -> bool {
        matches!(
            (self, target.os),
            (Self::MacDeveloperId { .. }, Os::MacOs)
                | (
                    Self::WindowsAuthenticode { .. } | Self::WindowsUnenrolled,
                    Os::Windows
                )
                | (Self::LinuxPackage, Os::Linux)
        )
    }
}

/// Implemented by the platform modules (macOS helper, Windows launcher).
pub trait PublisherVerifier {
    /// Verifies the publisher of the staged, digest-verified `artifact`, which
    /// is held open and shared-locked. `scratch` is a private directory inside
    /// the staging directory. Must not open UI or touch the live install.
    /// Returns the verified subject (team ID or certificate common name).
    fn verify(
        &self,
        artifact: &Path,
        scratch: &Path,
        policy: &PublisherPolicy,
    ) -> Result<String, String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublisherEvidence {
    Verified {
        subject: String,
    },
    /// Unenrolled Windows and Linux: bytes matched GitHub's SHA-256 over pinned TLS.
    UnenrolledIndependentDigest,
}

/// What a refusal means for the staged update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    /// Transient. Nothing was trusted or removed; try again later.
    Retry,
    /// The staged files were removed. Do not hand off.
    Discarded,
    /// This build cannot update itself here. Offer no update UI.
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    UnsupportedTarget(&'static str),
    UnsupportedTrustPath(&'static str),
    /// GitHub declined the release lookup until this time.
    RateLimited(std::time::SystemTime),
    /// Network, timeout or a refused redirect.
    Unavailable(String),
    /// Release metadata is malformed or does not bind to this target.
    Metadata(String),
    /// Bytes do not match the authenticated size and digests.
    Integrity(String),
    /// The staged release is no longer the eligible selection.
    Withdrawn {
        staged: ReleaseTag,
        now: Option<ReleaseTag>,
    },
    /// A newer eligible release replaced the staged one.
    Superseded {
        staged: ReleaseTag,
        now: ReleaseTag,
    },
    /// The feed names a newer oldest system than the one that runs.
    SystemTooOld(ReleaseTag),
    /// The candidate does not move the running version forward.
    NotNewer {
        candidate: ReleaseTag,
        running: ReleaseTag,
    },
    Publisher(String),
    /// Another process holds the staging directory.
    Busy,
    Storage(String),
    /// The caller cancelled the operation.
    Cancelled,
}

impl Refusal {
    /// The staged release is no longer the one to install, because another
    /// took its place, it was withdrawn or it already runs. Nothing failed:
    /// a new check says what to do next.
    pub fn replaced(&self) -> bool {
        matches!(
            self,
            Self::Withdrawn { .. } | Self::Superseded { .. } | Self::NotNewer { .. }
        )
    }

    pub fn disposition(&self) -> Disposition {
        match self {
            Self::UnsupportedTarget(_) | Self::UnsupportedTrustPath(_) => Disposition::Unsupported,
            Self::RateLimited(_)
            | Self::Unavailable(_)
            | Self::Busy
            | Self::Storage(_)
            | Self::Cancelled => Disposition::Retry,
            Self::Metadata(_)
            | Self::Integrity(_)
            | Self::Withdrawn { .. }
            | Self::Superseded { .. }
            | Self::SystemTooOld(_)
            | Self::NotNewer { .. }
            | Self::Publisher(_) => Disposition::Discarded,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedTarget(reason) | Self::UnsupportedTrustPath(reason) => {
                write!(formatter, "unsupported: {reason}")
            }
            Self::RateLimited(_) => formatter.write_str("GitHub API rate limit reached"),
            Self::Unavailable(reason) => write!(formatter, "update service unavailable: {reason}"),
            Self::Metadata(reason) => write!(formatter, "release metadata refused: {reason}"),
            Self::Integrity(reason) => write!(formatter, "update bytes refused: {reason}"),
            Self::Withdrawn {
                staged,
                now: Some(now),
            } => write!(formatter, "{staged} was withdrawn; {now} is selected"),
            Self::Withdrawn { staged, now: None } => write!(formatter, "{staged} was withdrawn"),
            Self::SystemTooOld(tag) => write!(formatter, "this system is too old for {tag}"),
            Self::Superseded { staged, now } => {
                write!(formatter, "{staged} was superseded by {now}")
            }
            Self::NotNewer { candidate, running } => {
                write!(formatter, "{candidate} is not newer than {running}")
            }
            Self::Publisher(reason) => write!(formatter, "publisher refused: {reason}"),
            Self::Busy => formatter.write_str("another update is using the staging directory"),
            Self::Storage(reason) => write!(formatter, "staging failed: {reason}"),
            Self::Cancelled => formatter.write_str("update cancelled"),
        }
    }
}

impl std::error::Error for Refusal {}

#[cfg(feature = "fixture")]
pub mod fixture {
    //! Test-only construction against a loopback server and generated CA.
    use std::cell::RefCell;
    use std::io;
    use std::path::PathBuf;

    use super::{Channel, PublisherPolicy, Target};

    /// What the stage learns from the computer it is on, for the thread of one test.
    #[derive(Clone)]
    pub struct Computer {
        /// The installers that unfinished setups need, for each time that the stage asks,
        /// and the last one from then on. `None` if nobody can say.
        pub awaited: Vec<Option<Vec<PathBuf>>>,
        pub free_space: u64,
    }

    thread_local! {
        static COMPUTER: RefCell<Option<Computer>> = const { RefCell::new(None) };
    }

    pub fn set_computer(computer: Computer) {
        COMPUTER.with_borrow_mut(|it| *it = Some(computer));
    }

    pub(crate) fn awaited_setups() -> Option<io::Result<Vec<PathBuf>>> {
        COMPUTER.with_borrow_mut(|it| {
            let answers = &mut it.as_mut()?.awaited;
            let awaited = if answers.len() > 1 {
                answers.remove(0)
            } else {
                answers.first()?.clone()
            };
            Some(awaited.ok_or_else(|| io::Error::other("an entry that nobody understands")))
        })
    }

    pub(crate) fn free_space() -> Option<u64> {
        COMPUTER.with_borrow(|it| it.as_ref().map(|it| it.free_space))
    }

    pub struct FixtureConfig {
        /// `https://127.0.0.1:<port>`.
        pub origin: String,
        pub ca_der: Vec<u8>,
        pub target: Target,
        pub policy: PublisherPolicy,
        /// The only channel this updater follows.
        pub channel: Channel,
        /// As `Updater::for_successor`: only releases with the native app.
        pub native_only: bool,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: Target = Target {
        os: Os::MacOs,
        arch: Arch::Arm64,
    };
    const WIN_ARM: Target = Target {
        os: Os::Windows,
        arch: Arch::Arm64,
    };
    const LINUX: Target = Target {
        os: Os::Linux,
        arch: Arch::X64,
    };

    #[test]
    fn publisher_policy_fails_closed_without_pins() {
        assert_eq!(
            PublisherPolicy::from_pins(MAC, None, None),
            Err(Refusal::UnsupportedTrustPath(
                "no macOS Developer ID team was pinned at build time"
            ))
        );
        assert!(matches!(
            PublisherPolicy::from_pins(MAC, Some("team"), None),
            Err(Refusal::UnsupportedTrustPath(_))
        ));
        assert_eq!(
            PublisherPolicy::from_pins(MAC, Some("ABCDE12345"), None),
            Ok(PublisherPolicy::MacDeveloperId {
                team_id: "ABCDE12345",
                bundle_id: Identity::THIS_BUILD.bundle_id()
            })
        );
        assert_eq!(
            PublisherPolicy::from_pins(MAC, Some("ABCDE12345"), None)
                .unwrap()
                .of_product(Identity::Stable),
            PublisherPolicy::MacDeveloperId {
                team_id: "ABCDE12345",
                bundle_id: "com.evb.viewer"
            }
        );
        assert_eq!(
            PublisherPolicy::from_pins(WIN_ARM, None, Some("")),
            Ok(PublisherPolicy::WindowsUnenrolled)
        );
        for pin in ["  ", " Publisher", "Publisher ", "CN=EVB", "A\nB"] {
            assert!(matches!(
                PublisherPolicy::from_pins(WIN_ARM, None, Some(pin)),
                Err(Refusal::UnsupportedTrustPath(_))
            ));
        }
        assert_eq!(
            PublisherPolicy::from_pins(WIN_ARM, None, Some("Éditions EVB, Inc.")),
            Ok(PublisherPolicy::WindowsAuthenticode {
                publisher: "Éditions EVB, Inc."
            })
        );
        assert_eq!(
            PublisherPolicy::from_pins(LINUX, None, None),
            Ok(PublisherPolicy::LinuxPackage)
        );
    }

    #[test]
    fn feed_names_bind_architecture_and_version() {
        let tag = ReleaseTag::parse_tag("v0.1.638").unwrap();
        let next = ReleaseTag::parse_tag("v0.1.638-nightly.20261225.1").unwrap();
        let linux_arm = Target {
            arch: Arch::Arm64,
            ..LINUX
        };
        for (target, tag, metadata, artifact) in [
            (
                WIN_ARM,
                &tag,
                Some("latest-win-arm64.yml"),
                "EVB-Viewer-0.1.638-arm64-setup.exe",
            ),
            (
                MAC,
                &tag,
                Some("latest-mac.yml"),
                "EVB-Viewer-0.1.638-arm64.zip",
            ),
            (LINUX, &tag, None, "EVB-Viewer-0.1.638-amd64.deb"),
            (
                WIN_ARM,
                &next,
                Some("next-win-arm64.yml"),
                "EVB-Viewer-Next-0.1.638-nightly.20261225.1-arm64-setup.exe",
            ),
            (
                MAC,
                &next,
                Some("next-mac.yml"),
                "EVB-Viewer-Next-0.1.638-nightly.20261225.1-arm64.zip",
            ),
            (
                linux_arm,
                &next,
                None,
                "EVB-Viewer-Next-0.1.638-nightly.20261225.1-arm64.deb",
            ),
        ] {
            let feed = target.feed(tag, tag.channel()).unwrap();
            assert_eq!(
                (feed.metadata.as_deref(), feed.artifact.as_str()),
                (metadata, artifact)
            );
        }
        assert!(
            Target {
                os: Os::MacOs,
                arch: Arch::X64
            }
            .feed(&tag, tag.channel())
            .is_err()
        );
    }
}
