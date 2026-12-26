//! Code identity checks through the system's own tools (`/usr/bin/codesign`,
//! `/usr/sbin/spctl`), the same checks `scripts/release/verify-macos-signature.sh`
//! runs on the release runner. Nothing is relaxed: the requirement always
//! names the pinned team, and the installed bundle's designated requirement
//! must hold too, so an update keeps the identity macOS already trusts.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::bundle::{self, BundleInfo};
use super::process::run_tool;
use super::{Error, HELPER_EXECUTABLE, Reason};
use crate::selector::disk_image_of;
use crate::{Arch, Channel, Identity, Os, PublisherPolicy, PublisherVerifier, ReleaseTag, Target};

const CODESIGN: &str = "/usr/bin/codesign";
const SPCTL: &str = "/usr/sbin/spctl";
const HDIUTIL: &str = "/usr/bin/hdiutil";
/// It reads the whole image to check it.
const HDIUTIL_TIMEOUT: Duration = Duration::from_secs(120);
const CODESIGN_TIMEOUT: Duration = Duration::from_secs(120);
/// `spctl` may ask Apple's notarization service; it never prompts.
const SPCTL_TIMEOUT: Duration = Duration::from_secs(120);

/// Developer ID Application leaf issued under Apple's Developer ID CA, for one team.
fn developer_id(team: &str) -> String {
    format!(
        "anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and \
         certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"{team}\""
    )
}

/// Requirement text is built only from values that cannot quote or escape.
fn is_identifier(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trust {
    DeveloperId {
        team: &'static str,
        bundle_id: &'static str,
    },
    /// Ad-hoc test bundles: no Developer ID anchor, team or Gatekeeper check.
    /// Identifier, installed requirement, strict nested validity and the
    /// hardened runtime still apply. Only exists in fixture builds, which are
    /// a `compile_error!` when optimized.
    #[cfg(feature = "fixture")]
    Fixture { bundle_id: &'static str },
}

impl Trust {
    fn bundle_id(self) -> &'static str {
        match self {
            Self::DeveloperId { bundle_id, .. } => bundle_id,
            #[cfg(feature = "fixture")]
            Self::Fixture { bundle_id } => bundle_id,
        }
    }

    pub(crate) fn subject(self) -> String {
        match self {
            Self::DeveloperId { team, .. } => team.to_owned(),
            #[cfg(feature = "fixture")]
            Self::Fixture { .. } => "fixture".to_owned(),
        }
    }

    fn identified(self, identifier: &str) -> String {
        match self {
            Self::DeveloperId { team, .. } => {
                format!("identifier \"{identifier}\" and {}", developer_id(team))
            }
            #[cfg(feature = "fixture")]
            Self::Fixture { .. } => format!("identifier \"{identifier}\""),
        }
    }

    pub(crate) fn app_requirement(self) -> String {
        self.identified(self.bundle_id())
    }

    pub(crate) fn helper_requirement(self) -> String {
        match self {
            // `Identity::helper_id` of the product whose bundle this is.
            Self::DeveloperId { bundle_id, .. } => {
                self.identified(&format!("{bundle_id}.update-helper"))
            }
            #[cfg(feature = "fixture")]
            Self::Fixture { .. } => self.identified(super::HELPER_IDENTIFIER),
        }
    }

    /// Every other piece of Mach-O code in the bundle.
    pub(crate) fn nested_requirement(self) -> Option<String> {
        match self {
            Self::DeveloperId { team, .. } => Some(developer_id(team)),
            #[cfg(feature = "fixture")]
            Self::Fixture { .. } => None,
        }
    }

    pub(super) fn assesses(self) -> bool {
        matches!(self, Self::DeveloperId { .. })
    }

    /// Whether `bundle` is the edition without a helper or an acknowledgement.
    pub(super) fn is_electron_edition(self, bundle: &Path) -> bool {
        self.has_electron_edition() && bundle::is_electron(bundle)
    }

    /// Only EVB Viewer itself has an Electron edition to go back to.
    fn has_electron_edition(self) -> bool {
        match self {
            Self::DeveloperId { bundle_id, .. } => bundle_id == Identity::Stable.bundle_id(),
            #[cfg(feature = "fixture")]
            Self::Fixture { bundle_id } => bundle_id == super::fixture::BUNDLE_ID,
        }
    }
}

/// The macOS [`PublisherVerifier`]. It reads the installed bundle's signature
/// but never writes to it.
#[derive(Clone, Debug)]
pub struct MacVerifier {
    installed: PathBuf,
    #[cfg(feature = "fixture")]
    fixture: bool,
}

impl MacVerifier {
    /// Production verification against the installed bundle at `installed`.
    pub fn new(installed: PathBuf) -> Self {
        Self {
            installed,
            #[cfg(feature = "fixture")]
            fixture: false,
        }
    }

    /// Accepts ad-hoc signed test bundles; see [`Trust::Fixture`].
    #[cfg(feature = "fixture")]
    pub fn fixture(installed: PathBuf) -> Self {
        Self {
            installed,
            fixture: true,
        }
    }

    pub fn installed(&self) -> &Path {
        &self.installed
    }

    pub(crate) fn trust(&self, policy: &PublisherPolicy) -> Result<Trust, Error> {
        let PublisherPolicy::MacDeveloperId { team_id, bundle_id } = *policy else {
            return Err(Error::new(
                Reason::Untrusted,
                "not a macOS Developer ID policy",
            ));
        };
        let team_ok = team_id.len() == 10
            && team_id
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit());
        if !team_ok || !is_identifier(bundle_id) {
            return Err(Error::new(
                Reason::Untrusted,
                "malformed macOS publisher pin",
            ));
        }
        #[cfg(feature = "fixture")]
        if self.fixture {
            return Ok(Trust::Fixture { bundle_id });
        }
        Ok(Trust::DeveloperId {
            team: team_id,
            bundle_id,
        })
    }

    /// The installed bundle's designated requirement. Read once before the
    /// swap: afterwards the installed path holds the candidate.
    pub(crate) fn installed_requirement(&self) -> Result<String, Error> {
        designated_requirement(&self.installed)
    }

    /// Full check of an app bundle: identity, the pinned and the installed
    /// requirement, nested code, hardened runtime and, in production, Gatekeeper.
    /// Every bundle must bring its own update helper, except the Electron
    /// edition of EVB Viewer, which updates itself without one.
    pub(crate) fn verify_bundle(
        &self,
        candidate: &Path,
        trust: Trust,
        installed: &str,
    ) -> Result<BundleInfo, Error> {
        if !candidate
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir())
        {
            return Err(Error::new(Reason::Untrusted, "bundle is not a directory"));
        }
        let info = bundle::info(candidate)?;
        if info.identifier != trust.bundle_id() {
            return Err(Error::new(
                Reason::Untrusted,
                format!("bundle identifier is {}", info.identifier),
            ));
        }
        let requirement = format!("({}) and ({installed})", trust.app_requirement());
        verify_code(candidate, Some(&requirement), true).map_err(|detail| {
            Error::new(
                Reason::Untrusted,
                format!("bundle signature or identity refused: {detail}"),
            )
        })?;
        let main = candidate.join("Contents/MacOS").join(&info.executable);
        let helper = candidate.join("Contents/MacOS").join(HELPER_EXECUTABLE);
        let brings_helper = !trust.is_electron_edition(candidate);
        if brings_helper {
            self.verify_helper(&helper, trust)?;
        }
        if !hardened_arm64(&main)? {
            return Err(Error::new(
                Reason::Untrusted,
                "main executable lacks the hardened runtime",
            ));
        }
        let nested = trust.nested_requirement();
        for code in bundle::macho_files(candidate)
            .map_err(|error| Error::io("listing bundle code", error))?
        {
            if code == main || (brings_helper && code == helper) {
                continue;
            }
            verify_code(&code, nested.as_deref(), false).map_err(|detail| {
                let relative = code.strip_prefix(candidate).unwrap_or(&code).display();
                Error::new(
                    Reason::Untrusted,
                    format!("nested code {relative} refused: {detail}"),
                )
            })?;
        }
        if trust.assesses() {
            assess(candidate, &["--type", "execute"])?;
        }
        Ok(info)
    }

    /// The helper copy the app is about to start, or the running helper itself.
    pub(crate) fn verify_helper(&self, helper: &Path, trust: Trust) -> Result<(), Error> {
        if !helper
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_file())
        {
            return Err(Error::new(Reason::Untrusted, "missing update helper"));
        }
        verify_code(helper, Some(&trust.helper_requirement()), false).map_err(|detail| {
            Error::new(
                Reason::Untrusted,
                format!("update helper refused: {detail}"),
            )
        })?;
        if !hardened_arm64(helper)? {
            return Err(Error::new(
                Reason::Untrusted,
                "update helper lacks the hardened runtime",
            ));
        }
        Ok(())
    }
}

impl PublisherVerifier for MacVerifier {
    fn verify(
        &self,
        artifact: &Path,
        scratch: &Path,
        policy: &PublisherPolicy,
    ) -> Result<String, String> {
        let installed = self
            .installed_requirement()
            .map_err(|error| error.to_string())?;
        self.verify_archive(artifact, scratch, policy, Some(&installed))
    }
}

impl MacVerifier {
    /// As [`PublisherVerifier::verify`] for a first installation: there is no
    /// installed bundle whose identity the new one must keep, only the pins.
    pub(super) fn verify_new(
        &self,
        artifact: &Path,
        scratch: &Path,
        policy: &PublisherPolicy,
    ) -> Result<String, String> {
        self.verify_archive(artifact, scratch, policy, None)
    }

    /// The disk image of a release at `image`, and the app in it, opened at
    /// `mount` for as long as this looks at it.
    pub(super) fn verify_image(
        &self,
        image: &Path,
        mount: &Path,
        policy: &PublisherPolicy,
        installed: Option<&str>,
    ) -> Result<String, Error> {
        let trust = self.trust(policy)?;
        verify_code(image, trust.nested_requirement().as_deref(), false).map_err(|detail| {
            Error::new(
                Reason::Untrusted,
                format!("disk image signature refused: {detail}"),
            )
        })?;
        if trust.assesses() {
            assess(
                image,
                &["--type", "open", "--context", "context:primary-signature"],
            )?;
        }
        let attached = Attached::at(image, mount)?;
        let app = bundle::app_in_image(mount)?;
        let pinned = trust.app_requirement();
        let info = self.verify_bundle(&app, trust, installed.unwrap_or(&pinned))?;
        drop(attached);
        let expected = archive_name(&info.version, trust).and_then(|name| disk_image_of(&name));
        if image.file_name() != expected.as_deref().map(OsStr::new) {
            return Err(Error::new(
                Reason::Version,
                "bundle version does not match the authenticated disk image name",
            ));
        }
        Ok(trust.subject())
    }

    fn verify_archive(
        &self,
        artifact: &Path,
        scratch: &Path,
        policy: &PublisherPolicy,
        installed: Option<&str>,
    ) -> Result<String, String> {
        let trust = self.trust(policy).map_err(|error| error.to_string())?;
        let staged = bundle::extract(artifact, scratch).map_err(|error| error.to_string())?;
        let pinned = trust.app_requirement();
        let info = self
            .verify_bundle(&staged, trust, installed.unwrap_or(&pinned))
            .map_err(|error| error.to_string())?;
        let expected =
            archive_name(&info.version, trust).ok_or("the bundle version is not a release")?;
        if artifact.file_name() != Some(OsStr::new(&expected)) {
            return Err("bundle version does not match the authenticated ZIP name".into());
        }
        Ok(trust.subject())
    }
}

/// The update ZIP that carries `version`. Each product line names its own.
pub(super) fn archive_name(version: &str, trust: Trust) -> Option<String> {
    let target = Target {
        os: Os::MacOs,
        arch: Arch::Arm64,
    };
    let tag = ReleaseTag::parse_version(version)?;
    let product = if trust.has_electron_edition() {
        Channel::Stable
    } else {
        Channel::Nightly
    };
    Some(target.feed(&tag, product).ok()?.artifact)
}

/// `codesign --verify --strict [--deep] [-R=requirement]`. Returns codesign's
/// message on refusal.
fn verify_code(path: &Path, requirement: Option<&str>, deep: bool) -> Result<(), String> {
    let requirement = requirement.map(|text| format!("-R={text}"));
    let mut args: Vec<&OsStr> = vec![
        OsStr::new("--verify"),
        OsStr::new("--strict"),
        OsStr::new("--verbose=1"),
    ];
    if deep {
        args.push(OsStr::new("--deep"));
    }
    if let Some(requirement) = &requirement {
        args.push(OsStr::new(requirement));
    }
    args.push(path.as_os_str());
    let output = run_tool(CODESIGN, &args, CODESIGN_TIMEOUT)
        .map_err(|error| format!("codesign did not run: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(last_line(&output.stderr))
    }
}

/// The designated requirement macOS uses for this code's identity.
fn designated_requirement(path: &Path) -> Result<String, Error> {
    let args = [OsStr::new("-d"), OsStr::new("-r-"), path.as_os_str()];
    let output = run_tool(CODESIGN, &args, CODESIGN_TIMEOUT)
        .map_err(|error| Error::io("codesign", error))?;
    let requirement = output
        .stdout
        .lines()
        .find_map(|line| line.strip_prefix("designated => "))
        .map(str::trim)
        .filter(|text| !text.is_empty());
    match (output.status.success(), requirement) {
        (true, Some(requirement)) => Ok(requirement.to_owned()),
        _ => Err(Error::new(
            Reason::Untrusted,
            format!(
                "installed bundle has no designated requirement: {}",
                last_line(&output.stderr)
            ),
        )),
    }
}

/// The hash of the code directory, which seals this exact bundle.
pub(super) fn code_hash(path: &Path) -> Option<String> {
    let args = [
        OsStr::new("-d"),
        OsStr::new("--verbose=4"),
        OsStr::new("--arch"),
        OsStr::new("arm64"),
        path.as_os_str(),
    ];
    let output = run_tool(CODESIGN, &args, CODESIGN_TIMEOUT).ok()?;
    if !output.status.success() {
        return None;
    }
    parse_code_hash(&output.stderr)
}

fn parse_code_hash(details: &str) -> Option<String> {
    details
        .lines()
        .find_map(|line| line.strip_prefix("CDHash="))
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .map(str::to_owned)
}

/// Parses the `CodeDirectory … flags=0x10000(runtime)` line of `codesign -dv`.
fn runtime_flag(details: &str) -> bool {
    let flags = details
        .lines()
        .filter(|line| line.starts_with("CodeDirectory "))
        .find_map(|line| {
            line.split_whitespace()
                .find_map(|field| field.strip_prefix("flags="))
        })
        .and_then(|field| {
            field
                .split_once('(')
                .map(|(_, names)| names.trim_end_matches(')'))
        })
        .unwrap_or("");
    flags.split(',').any(|flag| flag == "runtime")
}

fn hardened_arm64(path: &Path) -> Result<bool, Error> {
    let args = [
        OsStr::new("-d"),
        OsStr::new("--verbose=2"),
        OsStr::new("--arch"),
        OsStr::new("arm64"),
        path.as_os_str(),
    ];
    let output = run_tool(CODESIGN, &args, CODESIGN_TIMEOUT)
        .map_err(|error| Error::io("codesign", error))?;
    if !output.status.success() {
        return Err(Error::new(
            Reason::Untrusted,
            format!("unsigned code: {}", last_line(&output.stderr)),
        ));
    }
    Ok(runtime_flag(&output.stderr))
}

/// Gatekeeper's own decision, which includes notarization.
fn assess(path: &Path, kind: &[&str]) -> Result<(), Error> {
    let mut args = vec![OsStr::new("--assess"), OsStr::new("--verbose=2")];
    args.extend(kind.iter().map(OsStr::new));
    args.push(path.as_os_str());
    let output =
        run_tool(SPCTL, &args, SPCTL_TIMEOUT).map_err(|error| Error::io("spctl", error))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(Error::new(
            Reason::Untrusted,
            format!(
                "Gatekeeper refused {}: {}",
                path.display(),
                last_line(&output.stderr)
            ),
        ))
    }
}

/// A disk image that is open for reading and shown nowhere.
struct Attached<'a>(&'a Path);

impl<'a> Attached<'a> {
    fn at(image: &Path, mount: &'a Path) -> Result<Self, Error> {
        let args = [
            OsStr::new("attach"),
            OsStr::new("-readonly"),
            OsStr::new("-nobrowse"),
            OsStr::new("-noautoopen"),
            OsStr::new("-mountpoint"),
            mount.as_os_str(),
            image.as_os_str(),
        ];
        // From here on, because an attach that takes too long can still finish.
        let attached = Self(mount);
        let output = run_tool(HDIUTIL, &args, HDIUTIL_TIMEOUT)
            .map_err(|error| Error::io("opening the disk image", error))?;
        if output.status.success() {
            Ok(attached)
        } else {
            Err(Error::new(
                Reason::Invalid,
                format!(
                    "the disk image does not open: {}",
                    last_line(&output.stderr)
                ),
            ))
        }
    }
}

impl Drop for Attached<'_> {
    fn drop(&mut self) {
        let args = [
            OsStr::new("detach"),
            OsStr::new("-force"),
            self.0.as_os_str(),
        ];
        let _ = run_tool(HDIUTIL, &args, HDIUTIL_TIMEOUT);
    }
}

fn last_line(text: &str) -> String {
    text.lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("no output")
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_requirements_pin_team_identifier_and_developer_id() {
        let trust = Trust::DeveloperId {
            team: "ABCDE12345",
            bundle_id: "com.evb.viewer.next",
        };
        let app = trust.app_requirement();
        assert!(
            app.starts_with("identifier \"com.evb.viewer.next\" and anchor apple generic and ")
        );
        assert!(app.contains("certificate leaf[field.1.2.840.113635.100.6.1.13] exists"));
        assert!(app.ends_with("certificate leaf[subject.OU] = \"ABCDE12345\""));
        assert!(trust.helper_requirement().starts_with(
            "identifier \"com.evb.viewer.next.update-helper\" and anchor apple generic"
        ));
        for identity in [crate::Identity::Next, crate::Identity::Stable] {
            let trust = Trust::DeveloperId {
                team: "ABCDE12345",
                bundle_id: identity.bundle_id(),
            };
            let helper = format!("identifier \"{}\" and ", identity.helper_id());
            assert!(trust.helper_requirement().starts_with(&helper));
        }
        assert_eq!(
            trust.nested_requirement().as_deref(),
            Some(developer_id("ABCDE12345").as_str())
        );
        assert!(trust.assesses());
    }

    #[test]
    fn the_code_hash_is_the_chosen_one_and_never_empty() {
        let details = "CandidateCDHash sha256=aa11\nCDHash=bb22\nSignature size=9\n";
        assert_eq!(parse_code_hash(details).as_deref(), Some("bb22"));
        assert_eq!(parse_code_hash("CandidateCDHash sha256=aa11\n"), None);
        assert_eq!(parse_code_hash("CDHash=\n"), None);
    }

    fn trust(bundle_id: &'static str) -> Trust {
        Trust::DeveloperId {
            team: "ABCDE12345",
            bundle_id,
        }
    }

    #[test]
    fn only_evb_viewer_itself_has_an_electron_edition() {
        assert!(trust("com.evb.viewer").has_electron_edition());
        assert!(!trust("com.evb.viewer.next").has_electron_edition());
    }

    #[test]
    fn each_product_line_names_its_own_archive() {
        assert_eq!(
            archive_name("0.1.638", trust("com.evb.viewer")).as_deref(),
            Some("EVB-Viewer-0.1.638-arm64.zip")
        );
        assert_eq!(
            archive_name("0.1.638-nightly.20261225.1", trust("com.evb.viewer.next")).as_deref(),
            Some("EVB-Viewer-Next-0.1.638-nightly.20261225.1-arm64.zip")
        );
        assert_eq!(
            archive_name("0.1.638-nightly.20261225.1", trust("com.evb.viewer")).as_deref(),
            Some("EVB-Viewer-0.1.638-nightly.20261225.1-arm64.zip")
        );
        assert_eq!(archive_name("0.1", trust("com.evb.viewer")), None);
    }

    #[test]
    fn policy_pins_are_validated_before_use() {
        let verifier = MacVerifier::new(PathBuf::from("/Applications/EVB Viewer Next.app"));
        let policy = |team_id, bundle_id| PublisherPolicy::MacDeveloperId { team_id, bundle_id };
        assert!(
            verifier
                .trust(&policy("ABCDE12345", "com.evb.viewer.next"))
                .is_ok()
        );
        assert!(
            verifier
                .trust(&policy("abcde12345", "com.evb.viewer.next"))
                .is_err()
        );
        assert!(
            verifier
                .trust(&policy("ABCDE1234", "com.evb.viewer.next"))
                .is_err()
        );
        assert!(
            verifier
                .trust(&policy("ABCDE12345", "com.evb.viewer.next\" or true"))
                .is_err()
        );
        assert!(verifier.trust(&PublisherPolicy::WindowsUnenrolled).is_err());
    }

    #[test]
    fn signing_flags_come_from_the_code_directory_line() {
        let details = "Executable=/x\nIdentifier=com.evb.viewer.next\nCodeDirectory v=20500 size=308 flags=0x10002(adhoc,runtime) hashes=3+3 location=embedded\n";
        assert!(runtime_flag(details));
        let details = "CodeDirectory v=20500 size=308 flags=0x0(none) hashes=3+3\n";
        assert!(!runtime_flag(details));
        assert!(!runtime_flag("Identifier=runtime\n"));
    }
}
