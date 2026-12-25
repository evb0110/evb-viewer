//! Which product this binary is. Packaging pins it at build time; every name
//! and identifier another program knows us by follows from it here.

use crate::version::Channel;

/// `EVB_APP_DISTRIBUTION` as `desktop/scripts/package-plan.mjs` sets it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Identity {
    /// A local build. It carries Next's names but never updates itself.
    Development,
    /// `direct`: EVB Viewer Next, installed beside EVB Viewer.
    Next,
    /// `stable`: EVB Viewer itself. It takes the place of the Electron app, so
    /// these names are the ones version 0.1.637 installed.
    Stable,
    /// `store`: EVB Viewer from the Microsoft Store, which updates it.
    Store,
}

impl Identity {
    pub const THIS_BUILD: Self = Self::from_pins(
        option_env!("EVB_APP_DISTRIBUTION"),
        option_env!("EVB_APP_VERSION"),
    );

    /// A distribution without a release version is no release.
    const fn from_pins(distribution: Option<&str>, version: Option<&str>) -> Self {
        let (Some(distribution), Some(version)) = (distribution, version) else {
            return Self::Development;
        };
        if version.is_empty() {
            return Self::Development;
        }
        match distribution.as_bytes() {
            b"direct" => Self::Next,
            b"stable" => Self::Stable,
            b"store" => Self::Store,
            _ => Self::Development,
        }
    }

    pub const fn product_name(self) -> &'static str {
        match self {
            Self::Development | Self::Next => "EVB Viewer Next",
            Self::Stable | Self::Store => "EVB Viewer",
        }
    }

    /// The Linux package, its executable and its desktop entry, and the stem
    /// of files the app names after itself.
    pub const fn package_name(self) -> &'static str {
        match self {
            Self::Development | Self::Next => "evb-viewer-next",
            Self::Stable | Self::Store => "evb-viewer",
        }
    }

    /// The macOS bundle identifier and the Windows AppUserModelID.
    pub const fn bundle_id(self) -> &'static str {
        match self {
            Self::Development | Self::Next => "com.evb.viewer.next",
            Self::Stable | Self::Store => "com.evb.viewer",
        }
    }

    /// Code signing identifier of the macOS update helper.
    pub const fn helper_id(self) -> &'static str {
        match self {
            Self::Development | Self::Next => "com.evb.viewer.next.update-helper",
            Self::Stable | Self::Store => "com.evb.viewer.update-helper",
        }
    }

    /// Pinned shortcuts and the installers of both generations know this name.
    pub const fn windows_executable(self) -> &'static str {
        match self {
            Self::Development | Self::Next => "evb-viewer-next.exe",
            Self::Stable | Self::Store => "EVB Viewer.exe",
        }
    }

    /// The registry key where setup keeps the folder of the installation. The
    /// builder derives the name from the bundle identifier.
    pub const fn windows_install_key(self) -> &'static str {
        match self {
            Self::Development | Self::Next => r"Software\3cc8c0d2-7487-5a55-b3c4-c8048b406968",
            Self::Stable | Self::Store => r"Software\b68c769c-a90b-5bb3-99a0-27aba9c7c4f1",
        }
    }

    /// The releases this app replaces itself with. `None` when a store or
    /// nobody updates it.
    pub const fn update_channel(self) -> Option<Channel> {
        match self {
            Self::Next => Some(Channel::Nightly),
            Self::Stable => Some(Channel::Stable),
            Self::Development | Self::Store => None,
        }
    }

    /// Whether the app replaces its own files, rather than a store or nobody.
    pub const fn updates_itself(self) -> bool {
        self.update_channel().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_distribution_with_a_version_is_a_release() {
        let pins = Identity::from_pins;
        assert_eq!(
            pins(Some("direct"), Some("0.1.638-nightly.20261225.1")),
            Identity::Next
        );
        assert_eq!(pins(Some("stable"), Some("0.1.638")), Identity::Stable);
        assert_eq!(pins(Some("store"), Some("0.1.638")), Identity::Store);
        for (distribution, version) in [
            (None, None),
            (None, Some("0.1.638")),
            (Some("stable"), None),
            (Some("stable"), Some("")),
            (Some(""), Some("0.1.638")),
            (Some("next"), Some("0.1.638")),
            (Some("Stable"), Some("0.1.638")),
        ] {
            assert_eq!(pins(distribution, version), Identity::Development);
        }
    }

    #[test]
    fn stable_answers_to_the_names_electron_installed() {
        let stable = Identity::Stable;
        assert_eq!(stable.product_name(), "EVB Viewer");
        assert_eq!(stable.package_name(), "evb-viewer");
        assert_eq!(stable.bundle_id(), "com.evb.viewer");
        assert_eq!(stable.windows_executable(), "EVB Viewer.exe");
        // The same key as in setup-test.ps1, which checks the real setup.
        assert_eq!(
            stable.windows_install_key(),
            r"Software\b68c769c-a90b-5bb3-99a0-27aba9c7c4f1"
        );
        assert_eq!(stable.update_channel(), Some(Channel::Stable));
        assert_eq!(Identity::Next.update_channel(), Some(Channel::Nightly));
        assert!(!Identity::Store.updates_itself());
        assert!(!Identity::Development.updates_itself());
    }
}
