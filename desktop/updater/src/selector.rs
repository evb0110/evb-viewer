//! Release selection, independent authentication, staging and the handoff recheck.
//!
//! Trust flows one way. Landing decides eligibility and withdrawal. GitHub's REST
//! release record, over pinned TLS, authenticates sizes and SHA-256 digests that
//! GitHub computed itself. The electron-builder feed adds the SHA-512 the
//! legacy updater checks. A deb has no such feed and stands on GitHub's digest.
//! A download source never vouches for its own bytes.
//!
//! Stable also works while GitHub cannot be reached: Landing then relays the
//! same GitHub digests and the download mirror supplies the bytes. A GitHub that
//! answers always decides, and the mirror never takes part in the selection.
//! Linux has no such way around GitHub, because root installs what it accepts.

use std::cell::Cell;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};

use crate::transport::{DownloadOutcome, Endpoints, Pace, Route, Sink, Transport, TransportError};
use crate::version::{Channel, ReleaseTag};
use crate::{Identity, PublisherEvidence, PublisherPolicy, PublisherVerifier, Refusal, Target};

const MAX_LANDING_BYTES: u64 = 64 * 1024;
const MAX_RELEASE_RECORD_BYTES: u64 = 2 * 1024 * 1024;
const MAX_FEED_BYTES: u64 = 64 * 1024;
const MAX_ARTIFACT_BYTES: u64 = 1024 * 1024 * 1024;
/// Only a release whose EVB Viewer is this native app carries this file
/// (scripts/release/verify-native-stable.mjs). The Electron releases on the
/// same feed do not.
const NATIVE_MARKER: &str = "evb-viewer-native.json";
const COHORT_COOKIE: &str = "evb_release_cohort";
const RECEIPT: &str = "stage.json";
const RECEIPT_SCHEMA: u32 = 1;
/// The staging directory's lock file.
pub const STAGE_LOCK_FILE: &str = ".lock";
const SCRATCH: &str = "scratch";
/// Both product lines. A staging directory belongs to one of them.
const ARTIFACT_PREFIX: &str = "EVB-Viewer-";
/// How much of its SHA-256 the name of a staged installer for Windows begins with.
const DIGITS: usize = 16;
const SETUP: &str = "-EVB-setup.exe";

/// One check. `running` is the installed version; `cohort` is the persisted
/// rollout cookie the previous selection returned, if any.
#[derive(Clone, Copy, Debug)]
pub struct CheckRequest<'a> {
    pub running: &'a ReleaseTag,
    pub channel: Channel,
    /// None follows the installed build. This never changes the product.
    pub native_nightly: Option<bool>,
    pub cohort: Option<&'a str>,
}

impl CheckRequest<'_> {
    /// Older helpers reject unknown fields. Only send an override when
    /// following the running build would select a different feed.
    pub fn handoff_nightly(&self) -> Option<bool> {
        self.native_nightly
            .filter(|&on| on != (self.running.channel() == Channel::Nightly))
    }

    /// EVB Viewer with a dated version keeps its own identity, distinct from Next.
    fn follows_native_nightly(&self) -> bool {
        self.channel == Channel::Stable
            && self
                .native_nightly
                .unwrap_or(self.running.channel() == Channel::Nightly)
    }

    /// A Stable offered to Next belongs to its successor, a different install.
    pub fn accepts(&self, tag: &ReleaseTag) -> bool {
        self.channel == tag.channel() || self.follows_native_nightly()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    /// Nothing newer is eligible, or it does not run on this system. `latest`
    /// is the selected tag, if any and if it runs here.
    UpToDate {
        latest: Option<ReleaseTag>,
        cohort: Option<String>,
    },
    /// A newer eligible release carries no feed for this target.
    NoFeed {
        tag: ReleaseTag,
        cohort: Option<String>,
    },
    Available(Candidate),
}

impl Selection {
    /// Whether `tag` is the release to install.
    pub fn selects(&self, tag: &ReleaseTag) -> bool {
        matches!(self, Self::Available(candidate) if candidate.tag == *tag)
    }
}

/// An eligible, strictly newer release whose installer is bound to this target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub tag: ReleaseTag,
    /// The rollout cookie to persist and send with later checks.
    pub cohort: Option<String>,
    artifact: Asset,
}

impl Candidate {
    pub fn artifact_name(&self) -> &str {
        &self.artifact.name
    }

    pub fn size(&self) -> u64 {
        self.artifact.size
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Asset {
    name: String,
    size: u64,
    sha256: [u8; 32],
    /// From the electron-builder feed. Debs have none.
    sha512: Option<[u8; 64]>,
}

/// What Landing selected.
struct Selected {
    tag: ReleaseTag,
    /// GitHub's digests relayed by Landing. Stable only, and only used while
    /// GitHub itself cannot be reached.
    relayed: Vec<RelayedFile>,
}

#[derive(Deserialize)]
struct RelayedFile {
    name: String,
    size: u64,
    sha256: String,
}

impl Asset {
    /// `measured` as [`measure`] returns it.
    fn is(&self, (size, sha256, sha512): (u64, [u8; 32], [u8; 64])) -> bool {
        size == self.size
            && sha256 == self.sha256
            && self.sha512.is_none_or(|expected| expected == sha512)
    }

    /// Whether the file at `path` is a complete copy.
    fn is_at(&self, path: &Path) -> Result<bool, Refusal> {
        let Ok(file) = open_regular(path) else {
            return Ok(false);
        };
        Ok(self.is(measure(&file).map_err(storage)?))
    }
}

pub struct Updater {
    transport: Transport,
    endpoints: Endpoints,
    channel: Channel,
    target: Target,
    policy: PublisherPolicy,
    /// Offers only releases with [`NATIVE_MARKER`].
    native_only: bool,
    /// Takes the release's disk image, which a person installs.
    disk_image: bool,
}

/// A staged installer whose bytes, eligibility and publisher were verified
/// just now. Holds the staging lock and a shared lock on the open artifact;
/// hand off before dropping it.
pub struct VerifiedStage {
    tag: ReleaseTag,
    artifact_path: PathBuf,
    sha256: [u8; 32],
    publisher: PublisherEvidence,
    // Field order is drop order: release the artifact before the directory.
    file: File,
    _lock: StageLock,
}

impl VerifiedStage {
    pub fn tag(&self) -> &ReleaseTag {
        &self.tag
    }

    pub fn artifact_path(&self) -> &Path {
        &self.artifact_path
    }

    pub fn artifact_file(&self) -> &File {
        &self.file
    }

    pub fn publisher(&self) -> &PublisherEvidence {
        &self.publisher
    }

    pub fn sha256_hex(&self) -> String {
        hex(&self.sha256)
    }
}

impl Updater {
    /// The production updater: pinned endpoints, Mozilla roots, build-time
    /// publisher. Next and Stable installs update here, each only from its own
    /// releases.
    pub fn for_this_build() -> Result<Self, Refusal> {
        Self::with_transport(Self::direct())
    }

    /// The same updater for a process that does not share the environment of
    /// the user's session. A proxy only carries TLS to the pinned endpoints.
    pub fn for_this_build_through(proxy: Option<&str>) -> Result<Self, Refusal> {
        #[cfg(not(feature = "rehearsal-feed"))]
        let transport = Transport::through(proxy).map_err(unavailable)?;
        #[cfg(feature = "rehearsal-feed")]
        let transport = {
            let _ = proxy;
            Self::direct()
        };
        Self::with_transport(transport)
    }

    #[cfg(not(feature = "rehearsal-feed"))]
    fn direct() -> Transport {
        Transport::production()
    }

    #[cfg(feature = "rehearsal-feed")]
    fn direct() -> Transport {
        Transport::loopback(include_bytes!(env!("EVB_REHEARSAL_CA_DER")))
    }

    fn with_transport(transport: Transport) -> Result<Self, Refusal> {
        let channel = Identity::THIS_BUILD
            .update_channel()
            .ok_or(Refusal::UnsupportedTarget(
                "this build does not update itself",
            ))?;
        Self::pinned(transport, channel, Identity::THIS_BUILD, false)
    }

    /// EVB Viewer's own releases, for the EVB Viewer Next that moves its user
    /// there. It selects nothing until a release carries the native app.
    pub fn for_successor() -> Result<Self, Refusal> {
        if Identity::THIS_BUILD != Identity::Next {
            return Err(Refusal::UnsupportedTarget("this build has no successor"));
        }
        Self::pinned(Self::direct(), Channel::Stable, Identity::Stable, true)
    }

    fn pinned(
        transport: Transport,
        channel: Channel,
        product: Identity,
        native_only: bool,
    ) -> Result<Self, Refusal> {
        let target = Target::this_build()
            .ok_or(Refusal::UnsupportedTarget("unknown system or architecture"))?;
        target.supported()?;
        let policy = PublisherPolicy::for_this_build(target)?.of_product(product);
        #[cfg(not(feature = "rehearsal-feed"))]
        let endpoints = Endpoints::production();
        #[cfg(feature = "rehearsal-feed")]
        let endpoints = Endpoints::loopback(env!("EVB_REHEARSAL_ORIGIN"));
        Ok(Self {
            transport,
            endpoints,
            channel,
            target,
            policy,
            native_only,
            disk_image: false,
        })
    }

    #[cfg(feature = "fixture")]
    pub fn fixture(config: crate::fixture::FixtureConfig) -> Result<Self, Refusal> {
        config.target.supported()?;
        let port = config
            .origin
            .strip_prefix("https://127.0.0.1:")
            .and_then(|p| p.parse::<u16>().ok());
        if !port.is_some_and(|p| p != 0 && config.origin == format!("https://127.0.0.1:{p}")) {
            return Err(Refusal::UnsupportedTrustPath(
                "fixture requires a loopback HTTPS origin",
            ));
        }
        if !config.policy.matches(config.target) {
            return Err(Refusal::UnsupportedTrustPath(
                "publisher policy is for another system",
            ));
        }
        Ok(Self {
            transport: Transport::loopback(&config.ca_der),
            endpoints: Endpoints::loopback(&config.origin),
            channel: config.channel,
            target: config.target,
            policy: config.policy,
            native_only: config.native_only,
            disk_image: false,
        })
    }

    /// The same updater with connections of its own, so one job can be ended
    /// with [`Self::close`] without disturbing the next.
    pub fn reconnected(&self) -> Self {
        Self {
            transport: self.transport.reconnected(),
            endpoints: self.endpoints.clone(),
            channel: self.channel,
            target: self.target,
            policy: self.policy,
            native_only: self.native_only,
            disk_image: self.disk_image,
        }
    }

    /// The same updater for the disk image of the release instead of its update
    /// file. Both close together.
    pub fn for_disk_image(&self) -> Self {
        Self {
            transport: self.transport.clone(),
            disk_image: true,
            ..self.reconnected()
        }
    }

    /// The release file that is staged for `tag`.
    fn artifact_name(&self, tag: &ReleaseTag) -> Result<String, Refusal> {
        let update = self.target.feed(tag, self.channel)?.artifact;
        if self.disk_image {
            disk_image_of(&update)
                .ok_or(Refusal::UnsupportedTarget("this system has no disk image"))
        } else {
            Ok(update)
        }
    }

    /// Ends every request of this updater. It cannot be used afterwards.
    pub fn close(&self) {
        self.transport.close();
    }

    pub(crate) fn channel(&self) -> Channel {
        self.channel
    }

    pub fn target(&self) -> Target {
        self.target
    }

    pub fn policy(&self) -> &PublisherPolicy {
        &self.policy
    }

    /// Selects and authenticates the newest eligible release for this target.
    pub fn check(&self, request: &CheckRequest<'_>) -> Result<Selection, Refusal> {
        let mut cohort = self.cohort(request)?;
        let primary = self.query_landing(self.channel, &mut cohort);
        if !request.follows_native_nightly() {
            return self.selection(request.running, primary?, cohort);
        }

        // Only Stable participates in rollout. Never send its cookie to Nightly.
        let nightly = self.query_landing(Channel::Nightly, &mut None);
        let mut outage = None;
        let mut choices = Vec::new();
        for answer in [primary, nightly] {
            match answer {
                Ok(Some(selected)) => choices.push(selected),
                Ok(None) => {}
                Err(error @ Refusal::Unavailable(_)) => outage = Some(error),
                Err(error) => return Err(error),
            }
        }
        choices.sort_by(|a, b| b.tag.cmp(&a.tag));
        // Only an absent target or an incompatible system lets us try the
        // next tag. Authentication failures must reach the caller.
        let mut first = None;
        for selected in choices {
            let result = self.selection(request.running, Some(selected), cohort.clone())?;
            if matches!(result, Selection::Available(_)) {
                return Ok(result);
            }
            first.get_or_insert(result);
        }
        if let Some(error) = outage {
            return Err(error);
        }
        Ok(first.unwrap_or(Selection::UpToDate {
            latest: None,
            cohort,
        }))
    }

    fn selection(
        &self,
        running: &ReleaseTag,
        selected: Option<Selected>,
        cohort: Option<String>,
    ) -> Result<Selection, Refusal> {
        let selected = match selected {
            Some(selected) if selected.tag > *running => selected,
            latest => {
                return Ok(Selection::UpToDate {
                    latest: latest.map(|selected| selected.tag),
                    cohort,
                });
            }
        };
        let artifact = match self.authenticate(&selected) {
            // Nothing newer runs here, which is no failure.
            Err(Refusal::SystemTooOld(_)) => {
                return Ok(Selection::UpToDate {
                    latest: None,
                    cohort,
                });
            }
            artifact => artifact?,
        };
        let tag = selected.tag;
        match artifact {
            None => Ok(Selection::NoFeed { tag, cohort }),
            Some(artifact) => Ok(Selection::Available(Candidate {
                tag,
                cohort,
                artifact,
            })),
        }
    }

    /// Whether the website may stand in for a GitHub that cannot be reached. Not
    /// on Linux: the bytes and the proxy come from the user's side and a deb has
    /// no publisher signature, so there GitHub's own record is the only thing
    /// between the website and root. The app holds to the same rule, so that it
    /// never asks for a password in vain.
    fn may_relay(&self) -> bool {
        self.policy != PublisherPolicy::LinuxPackage
    }

    fn authenticate(&self, selected: &Selected) -> Result<Option<Asset>, Refusal> {
        let tag = &selected.tag;
        #[cfg(feature = "rehearsal-feed")]
        if !tag.is_rehearsal() {
            return Err(Refusal::Metadata(
                "release is outside the private rehearsal series".into(),
            ));
        }
        let feed = self.target.feed(tag, self.channel)?;
        let record = match self.release_record(tag) {
            // Never after an answer that GitHub gave and this updater refused.
            // Landing relays only the update files, so it cannot say whether
            // the release is a native one, and it has no disk image.
            Err(Refusal::Unavailable(_))
                if self.may_relay()
                    && !self.native_only
                    && !self.disk_image
                    && !selected.relayed.is_empty() =>
            {
                ReleaseRecord::relayed(selected, &self.endpoints)
            }
            record => record?,
        };
        if self.native_only
            && record
                .asset(NATIVE_MARKER, &self.endpoints, MAX_FEED_BYTES)?
                .is_none()
        {
            return Ok(None);
        }
        let Some(metadata) = &feed.metadata else {
            let artifact = record.asset(&feed.artifact, &self.endpoints, MAX_ARTIFACT_BYTES)?;
            return Ok(artifact.map(|artifact| Asset {
                name: feed.artifact,
                size: artifact.size,
                sha256: artifact.sha256,
                sha512: None,
            }));
        };
        let Some(listed) = record.asset(metadata, &self.endpoints, MAX_FEED_BYTES)? else {
            return Ok(None);
        };
        let artifact = record
            .asset(&feed.artifact, &self.endpoints, MAX_ARTIFACT_BYTES)?
            .ok_or_else(|| {
                Refusal::Metadata(format!("{tag} has {metadata} but not {}", feed.artifact))
            })?;
        let entry = parse_feed(
            &self.fetch_feed(tag, metadata, &listed)?,
            tag,
            metadata,
            &feed.artifact,
        )?;
        if entry.size != artifact.size {
            return Err(Refusal::Metadata(format!(
                "{metadata} lists {} bytes for {}, GitHub {}",
                entry.size, feed.artifact, artifact.size
            )));
        }
        let artifact = if self.disk_image {
            let name = self.artifact_name(tag)?;
            let Some(image) = record.asset(&name, &self.endpoints, MAX_ARTIFACT_BYTES)? else {
                return Ok(None);
            };
            // The feeds of Next do not list it.
            let listed = entry.disk_image;
            if listed.is_some_and(|(size, _)| size != image.size) {
                return Err(Refusal::Metadata(format!(
                    "{metadata} and GitHub give {name} different sizes"
                )));
            }
            Asset {
                name,
                size: image.size,
                sha256: image.sha256,
                sha512: listed.map(|(_, sha512)| sha512),
            }
        } else {
            Asset {
                name: feed.artifact,
                size: artifact.size,
                sha256: artifact.sha256,
                sha512: Some(entry.sha512),
            }
        };
        if !entry.runs_on(system_version()) {
            return Err(Refusal::SystemTooOld(tag.clone()));
        }
        Ok(Some(artifact))
    }

    /// Downloads the candidate into `dir`, then rechecks eligibility and the
    /// GitHub record, re-hashes the bytes on disk and verifies the publisher.
    /// A verified copy of the same release already in `dir` is reused.
    /// Progress reports transferred bytes only (`Some(percent)` on whole
    /// percentage ticks, `None` on intermediate chunks). Returning
    /// `ControlFlow::Break(())` aborts the download and removes `.partial`.
    /// Even 100% is not an install grant.
    pub fn stage(
        &self,
        request: &CheckRequest<'_>,
        candidate: &Candidate,
        dir: &Path,
        verifier: &dyn PublisherVerifier,
        mut progress: impl FnMut(Option<u8>) -> ControlFlow<()>,
    ) -> Result<VerifiedStage, Refusal> {
        let lock = StageLock::acquire(dir)?;
        let sealed = discard_on_refusal(dir, || {
            if candidate.tag <= *request.running {
                return Err(Refusal::NotNewer {
                    candidate: candidate.tag.clone(),
                    running: request.running.clone(),
                });
            }
            if self.artifact_name(&candidate.tag)? != candidate.artifact.name {
                return Err(Refusal::Metadata(
                    "candidate does not match the target and tag".into(),
                ));
            }
            if progress(None).is_break() {
                return Err(Refusal::Cancelled);
            }
            let request = CheckRequest {
                cohort: candidate.cohort.as_deref().or(request.cohort),
                ..*request
            };
            if !self.holds(dir, candidate)? {
                // An offer can be hours old. Do not fetch what was replaced.
                if request.follows_native_nightly() {
                    self.reselect(&request, &candidate.tag)?;
                } else {
                    self.still_selected(&request, &candidate.tag)?;
                }
                let kept = clear_stage(dir)?;
                let target = staged(dir, &candidate.artifact);
                if !candidate.artifact.is_at(&target)? {
                    let room = room(dir, candidate.artifact.size, kept)?;
                    self.download(candidate, &target, room, &mut progress)?;
                }
                write_receipt(dir, candidate)?;
            }
            if progress(None).is_break() {
                return Err(Refusal::Cancelled);
            }
            let fresh = self.reselect(&request, &candidate.tag)?;
            if candidate.artifact != fresh.artifact {
                return Err(Refusal::Integrity(
                    "the release changed during staging".into(),
                ));
            }
            self.seal(dir, &fresh, verifier)
        })?;
        Ok(sealed.holding(lock))
    }

    /// The handoff recheck. The receipt identifies the stage, but is never
    /// trusted. Authenticate it and the bytes from fresh network evidence.
    pub fn recheck(
        &self,
        request: &CheckRequest<'_>,
        dir: &Path,
        verifier: &dyn PublisherVerifier,
    ) -> Result<VerifiedStage, Refusal> {
        let lock = StageLock::acquire(dir)?;
        let sealed = discard_on_refusal(dir, || {
            let receipt = read_receipt(dir)?
                .ok_or_else(|| Refusal::Storage("nothing is staged".to_owned()))?;
            let staged = ReleaseTag::parse_tag(&receipt.tag).ok_or_else(|| {
                Refusal::Integrity("the stage receipt names no valid tag".to_owned())
            })?;
            if self.artifact_name(&staged)? != receipt.artifact {
                return Err(Refusal::Integrity(
                    "the stage receipt names another target's installer".to_owned(),
                ));
            }
            if staged <= *request.running {
                return Err(Refusal::NotNewer {
                    candidate: staged,
                    running: request.running.clone(),
                });
            }
            let fresh = self.reselect(request, &staged)?;
            if !receipt.matches(&fresh) {
                return Err(Refusal::Integrity(
                    "the stage receipt disagrees with the authenticated release".into(),
                ));
            }
            self.seal(dir, &fresh, verifier)
        })?;
        Ok(sealed.holding(lock))
    }

    /// The root half of a Linux install. `bytes` and `tag` come from the user's
    /// side, so nothing about them is believed: eligibility and digests are
    /// fetched again and only a matching copy inside `dir` is returned.
    pub fn receive(
        &self,
        request: &CheckRequest<'_>,
        tag: &ReleaseTag,
        bytes: &mut dyn Read,
        dir: &Path,
        verifier: &dyn PublisherVerifier,
    ) -> Result<VerifiedStage, Refusal> {
        let lock = StageLock::acquire(dir)?;
        clear_stage(dir)?;
        let result = self.receive_locked(request, tag, bytes, dir, verifier);
        if result.is_err() {
            clear_stage(dir)?;
        }
        Ok(result?.holding(lock))
    }

    fn receive_locked(
        &self,
        request: &CheckRequest<'_>,
        tag: &ReleaseTag,
        bytes: &mut dyn Read,
        dir: &Path,
        verifier: &dyn PublisherVerifier,
    ) -> Result<Sealed, Refusal> {
        if !request.accepts(tag) {
            return Err(Refusal::UnsupportedTarget("another product's package"));
        }
        if tag <= request.running {
            return Err(Refusal::NotNewer {
                candidate: tag.clone(),
                running: request.running.clone(),
            });
        }
        let fresh = self.reselect(request, tag)?;
        let mut file = File::create_new(staged(dir, &fresh.artifact)).map_err(storage)?;
        let mut left = fresh.artifact.size;
        let mut buffer = vec![0_u8; 256 * 1024];
        while left > 0 {
            let wanted = buffer
                .len()
                .min(usize::try_from(left).unwrap_or(usize::MAX));
            // A sender that goes away has cancelled the install.
            let read = bytes
                .read(&mut buffer[..wanted])
                .map_err(|_| Refusal::Cancelled)?;
            if read == 0 {
                return Err(Refusal::Cancelled);
            }
            file.write_all(&buffer[..read]).map_err(storage)?;
            left -= read as u64;
        }
        crate::sync_file(&file).map_err(storage)?;
        drop(file);
        self.seal(dir, &fresh, verifier)
    }

    /// A replacement can remove the stage before the new offer can be read.
    pub fn no_stage(dir: &Path) -> bool {
        matches!(dir.join(RECEIPT).try_exists(), Ok(false))
    }

    /// Removes the staged update, for example when health suppresses it.
    pub fn discard(dir: &Path) -> Result<(), Refusal> {
        let _lock = StageLock::acquire(dir)?;
        clear_stage(dir).map(drop)
    }

    /// Removes what is staged in `dir` once `running` is no older, for a release
    /// that a person installs, so that nothing else reports the end. The version
    /// of another app says nothing about that. Whether something is left.
    pub fn discard_installed(dir: &Path, running: &ReleaseTag) -> Result<bool, Refusal> {
        let _lock = StageLock::acquire(dir)?;
        let open = read_receipt(dir)
            .ok()
            .flatten()
            .is_some_and(|receipt| {
                ReleaseTag::parse_tag(&receipt.tag).is_some_and(|staged| {
                    // A native Nightly uses EVB Viewer's names, not Next's.
                    let same_product = staged.channel() == running.channel()
                        || (running.channel() == Channel::Stable
                            && receipt.artifact.starts_with(&format!(
                                "{ARTIFACT_PREFIX}{}-",
                                staged.version()
                            )));
                    !same_product || staged > *running
                })
            });
        if !open {
            clear_stage(dir)?;
        }
        Ok(open)
    }

    fn cohort(&self, request: &CheckRequest<'_>) -> Result<Option<String>, Refusal> {
        if request.channel != self.channel {
            return Err(Refusal::UnsupportedTarget(
                "this build follows another release channel",
            ));
        }
        Ok(request
            .cohort
            .filter(|value| is_cohort(value))
            .map(str::to_owned))
    }

    fn query_landing(
        &self,
        channel: Channel,
        cohort: &mut Option<String>,
    ) -> Result<Option<Selected>, Refusal> {
        let native_url;
        let (url, prefix) = match (self.channel, channel) {
            (_, Channel::Stable) => {
                let os = match self.target.os {
                    crate::Os::MacOs => "macos",
                    crate::Os::Windows => "windows",
                    crate::Os::Linux => "linux",
                };
                native_url = format!(
                    "{}?os={os}&arch={}",
                    self.endpoints.landing_latest,
                    self.target.arch.token()
                );
                (&native_url, "")
            }
            (Channel::Nightly, Channel::Nightly) => (&self.endpoints.landing_next, "next-"),
            (Channel::Stable, Channel::Nightly) => {
                let platform = if self.target.os == crate::Os::MacOs {
                    "mac"
                } else {
                    "all"
                };
                native_url = format!(
                    "{}?platform={platform}",
                    self.endpoints.landing_native_nightly
                );
                (&native_url, "native-")
            }
        };
        let cookie = cohort
            .as_ref()
            .map(|value| format!("{COHORT_COOKIE}={value}"));
        let mut headers = vec![("accept", "application/json")];
        if let Some(cookie) = &cookie {
            headers.push(("cookie", cookie));
        }
        let fetched = self
            .transport
            .get_bounded(url, Route::Direct, &headers, MAX_LANDING_BYTES)
            .map_err(unavailable)?;
        if let Some(next) = fetched
            .set_cookies
            .iter()
            .find_map(|header| cohort_from_set_cookie(header))
        {
            *cohort = Some(next);
        }
        match fetched.status {
            200 => {}
            // Nothing is eligible. An outage can be a 503 too, which must not
            // look like a withdrawal, so the website says which.
            503 if fetched.catalog.as_deref() == Some("none-eligible") => return Ok(None),
            status => {
                return Err(Refusal::Unavailable(format!(
                    "{url} answered HTTP {status}"
                )));
            }
        }
        #[derive(Deserialize)]
        struct Body {
            release: Release,
            #[serde(default, rename = "updateFiles")]
            update_files: Vec<RelayedFile>,
        }
        #[derive(Deserialize)]
        struct Release {
            tag: String,
        }
        let body: Body = serde_json::from_slice(&fetched.body)
            .map_err(|error| Refusal::Unavailable(format!("{url}: {error}")))?;
        let relayed = match channel {
            Channel::Stable => body.update_files,
            Channel::Nightly => Vec::new(),
        };
        body.release
            .tag
            .strip_prefix(prefix)
            .and_then(ReleaseTag::parse_tag)
            .filter(|tag| tag.channel() == channel)
            .map(|tag| Some(Selected { tag, relayed }))
            .ok_or_else(|| {
                Refusal::Unavailable(format!("{url} selected a release of another product line"))
            })
    }

    fn release_record(&self, tag: &ReleaseTag) -> Result<ReleaseRecord, Refusal> {
        let expected = tag.github_tag(self.channel);
        let url = format!("{}{expected}", self.endpoints.github_release_by_tag);
        let headers = [
            ("accept", "application/vnd.github+json"),
            ("x-github-api-version", "2022-11-28"),
        ];
        let fetched = self
            .transport
            .get_bounded(&url, Route::Direct, &headers, MAX_RELEASE_RECORD_BYTES)
            .map_err(unavailable)?;
        match fetched.status {
            200 => {}
            404 => {
                return Err(Refusal::Metadata(format!(
                    "GitHub has no published release {tag}"
                )));
            }
            // 403 and 429 are rate limits; nothing is trusted, try later.
            status => {
                return Err(Refusal::Unavailable(format!(
                    "{url} answered HTTP {status}"
                )));
            }
        }
        let record: ReleaseRecord = serde_json::from_slice(&fetched.body)
            .map_err(|error| Refusal::Metadata(format!("GitHub release record: {error}")))?;
        if record.tag_name != expected {
            return Err(Refusal::Metadata(format!(
                "GitHub returned {} for {tag}",
                record.tag_name
            )));
        }
        if record.draft || record.prerelease != (tag.channel() == Channel::Nightly) {
            return Err(Refusal::Metadata(format!(
                "GitHub's {tag} is a draft or on the wrong channel"
            )));
        }
        let mut names = HashSet::new();
        if !record
            .assets
            .iter()
            .all(|asset| names.insert(asset.name.as_str()))
        {
            return Err(Refusal::Metadata(format!(
                "GitHub's {tag} has duplicate asset names"
            )));
        }
        Ok(record)
    }

    /// Where the bytes of a release file may come from, in order. Next has only
    /// its GitHub release: the mirror holds unrelated files, even when a
    /// version number coincides.
    fn sources(&self, tag: &ReleaseTag, name: &str) -> Vec<Source> {
        let mut sources = vec![Source {
            url: format!(
                "{}{}/{name}",
                self.endpoints.github_download,
                tag.github_tag(self.channel)
            ),
            origins: self.endpoints.github_asset_origins.clone(),
        }];
        if tag.channel() == Channel::Stable {
            sources.push(Source {
                url: format!("{}{tag}/{name}", self.endpoints.mirror_releases),
                origins: vec![format!("{}{tag}/{name}?", self.endpoints.mirror_objects)],
            });
        }
        sources
    }

    fn fetch_feed(
        &self,
        tag: &ReleaseTag,
        name: &str,
        asset: &AuthenticAsset,
    ) -> Result<Vec<u8>, Refusal> {
        first_reachable(self.sources(tag, name), |source| {
            self.fetch_feed_from(source, asset)
        })
    }

    fn fetch_feed_from(&self, source: &Source, asset: &AuthenticAsset) -> Result<Vec<u8>, Refusal> {
        let url = &source.url;
        let fetched = self
            .transport
            .get_bounded(url, Route::Origins(&source.origins), &[], asset.size)
            .map_err(|error| match error {
                TransportError::Length(message) => Refusal::Metadata(message),
                other => unavailable(other),
            })?;
        if fetched.status != 200 {
            return Err(Refusal::Unavailable(format!(
                "{url} answered HTTP {}",
                fetched.status
            )));
        }
        if fetched.body.len() as u64 != asset.size
            || Sha256::digest(&fetched.body).as_slice() != asset.sha256
        {
            return Err(Refusal::Metadata(format!(
                "{url} does not match GitHub's digest"
            )));
        }
        Ok(fetched.body)
    }

    /// The selection again, which must still be exactly the staged release.
    fn reselect(
        &self,
        request: &CheckRequest<'_>,
        staged: &ReleaseTag,
    ) -> Result<Candidate, Refusal> {
        // With two feeds, only an installable release can supersede the stage.
        if request.follows_native_nightly() {
            let now = match self.check(request)? {
                Selection::Available(candidate) if candidate.tag == *staged => {
                    return Ok(candidate);
                }
                Selection::Available(candidate) => Some(candidate.tag),
                Selection::UpToDate { latest, .. } => latest,
                Selection::NoFeed { .. } => None,
            };
            return Err(replaced(staged, now));
        }
        // With a single feed, a different selection invalidates the stage even
        // when the replacement's GitHub record is unavailable.
        let (selected, cohort) = self.still_selected(request, staged)?;
        let artifact = self.authenticate(&selected)?.ok_or_else(|| {
            Refusal::Metadata(format!("{staged} no longer carries a feed for this target"))
        })?;
        Ok(Candidate {
            tag: staged.clone(),
            cohort,
            artifact,
        })
    }

    /// Returns the selection and cohort when Landing still selects `staged`.
    fn still_selected(
        &self,
        request: &CheckRequest<'_>,
        staged: &ReleaseTag,
    ) -> Result<(Selected, Option<String>), Refusal> {
        let mut cohort = self.cohort(request)?;
        match self.query_landing(self.channel, &mut cohort)? {
            Some(selected) if selected.tag == *staged => Ok((selected, cohort)),
            now => Err(replaced(staged, now.map(|selected| selected.tag))),
        }
    }

    fn holds(&self, dir: &Path, candidate: &Candidate) -> Result<bool, Refusal> {
        let Ok(Some(receipt)) = read_receipt(dir) else {
            return Ok(false);
        };
        if !receipt.matches(candidate) {
            return Ok(false);
        }
        candidate.artifact.is_at(&staged(dir, &candidate.artifact))
    }

    fn download(
        &self,
        candidate: &Candidate,
        target: &Path,
        room: Room,
        mut progress: impl FnMut(Option<u8>) -> ControlFlow<()>,
    ) -> Result<(), Refusal> {
        let reported = Cell::new(0_u8);
        let mut progress = |tick: Option<u8>| {
            let tick = tick.filter(|&percent| {
                if percent > reported.get() {
                    reported.set(percent);
                    true
                } else {
                    false
                }
            });
            progress(tick)
        };
        let sources = self.sources(&candidate.tag, &candidate.artifact.name);
        let [primary, rest @ ..] = sources.as_slice() else {
            unreachable!("sources always contains GitHub");
        };
        let mirror = rest.first();
        let mut try_mirror =
            |primary_eta_us: Option<u128>, progress: &mut _| -> Result<bool, TransportError> {
                let Some(mirror) = mirror else {
                    return Ok(false);
                };
                let before = reported.get();
                let result = self.try_faster_source(
                    mirror,
                    &candidate.artifact,
                    target,
                    primary_eta_us,
                    progress,
                );
                if !matches!(result, Ok(true)) {
                    reported.set(before);
                }
                result
            };
        let pace = if mirror.is_some() && room == Room::ForTwo {
            Pace::primary(&mut try_mirror)
        } else {
            Pace::Unlimited
        };
        let result = self.download_from(primary, &candidate.artifact, target, pace, &mut progress);
        match result {
            Err(Refusal::Unavailable(first)) => {
                let Some(mirror) = mirror else {
                    return Err(Refusal::Unavailable(first));
                };
                match self.download_from(
                    mirror,
                    &candidate.artifact,
                    target,
                    Pace::Unlimited,
                    &mut progress,
                ) {
                    Err(Refusal::Unavailable(second)) => {
                        Err(Refusal::Unavailable(format!("{first}; {second}")))
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    fn download_from<P>(
        &self,
        source: &Source,
        asset: &Asset,
        target: &Path,
        pace: Pace<'_, P>,
        progress: &mut P,
    ) -> Result<(), Refusal>
    where
        P: FnMut(Option<u8>) -> ControlFlow<()>,
    {
        let partial = beside(target, "partial");
        let file = File::create_new(&partial).map_err(storage)?;
        let mut sink = HashingWriter::new(file);
        let result = self.transport.download(
            &source.url,
            Route::Origins(&source.origins),
            asset.size,
            &mut sink,
            pace,
            progress,
        );
        let (file, sha256, sha512) = sink.finish();
        if matches!(result, Ok(DownloadOutcome::OtherSource)) {
            drop(file);
            fs::remove_file(&partial).map_err(storage)?;
            return Ok(());
        }
        let failure = match result {
            Ok(DownloadOutcome::Completed) if asset.is((asset.size, sha256, sha512)) => {
                crate::sync_file(&file).map_err(storage)?;
                drop(file);
                fs::rename(&partial, target).map_err(storage)?;
                return sync_dir(folder(target));
            }
            Ok(DownloadOutcome::Completed) => {
                Refusal::Integrity("the installer differs from the authenticated digests".into())
            }
            Ok(DownloadOutcome::OtherSource) => unreachable!(),
            Err(TransportError::Length(message)) => Refusal::Integrity(message),
            Err(TransportError::Cancelled) => Refusal::Cancelled,
            Err(TransportError::Sink(message)) => Refusal::Storage(message),
            Err(error) => unavailable(error),
        };
        drop(file);
        fs::remove_file(&partial).map_err(storage)?;
        Err(failure)
    }

    fn try_faster_source<P>(
        &self,
        source: &Source,
        asset: &Asset,
        target: &Path,
        primary_eta_us: Option<u128>,
        progress: &mut P,
    ) -> Result<bool, TransportError>
    where
        P: FnMut(Option<u8>) -> ControlFlow<()>,
    {
        let partial = beside(target, "mirror.partial");
        let Ok(file) = File::create_new(&partial) else {
            return Ok(false);
        };
        let mut sink = HashingWriter::new(file);
        let result = self.transport.download(
            &source.url,
            Route::Origins(&source.origins),
            asset.size,
            &mut sink,
            Pace::challenger(primary_eta_us),
            progress,
        );
        let (file, sha256, sha512) = sink.finish();
        match result {
            Ok(DownloadOutcome::Completed) if asset.is((asset.size, sha256, sha512)) => {
                let synced = crate::sync_file(&file);
                drop(file);
                let staged = synced.and_then(|()| fs::rename(&partial, target));
                match staged {
                    Ok(()) => sync_dir(folder(target))
                        .map(|()| true)
                        .map_err(|error| TransportError::Sink(error.to_string())),
                    Err(error) => {
                        let _ = fs::remove_file(&partial);
                        Err(TransportError::Sink(error.to_string()))
                    }
                }
            }
            Err(TransportError::Cancelled) => {
                drop(file);
                let _ = fs::remove_file(&partial);
                Err(TransportError::Cancelled)
            }
            _ => {
                drop(file);
                let _ = fs::remove_file(&partial);
                Ok(false)
            }
        }
    }

    /// Re-hashes the bytes on disk against the fresh candidate and verifies the publisher.
    fn seal(
        &self,
        dir: &Path,
        candidate: &Candidate,
        verifier: &dyn PublisherVerifier,
    ) -> Result<Sealed, Refusal> {
        let asset = &candidate.artifact;
        let artifact_path = staged(dir, asset);
        let file = open_regular(&artifact_path)
            .map_err(|error| Refusal::Integrity(format!("staged installer: {error}")))?;
        // Windows: the read-only share mode already denies writers, renames and
        // deletes. Elsewhere a shared flock keeps cooperating writers out.
        #[cfg(not(windows))]
        match file.try_lock_shared() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(Refusal::Busy),
            Err(TryLockError::Error(error)) => return Err(storage(error)),
        }
        if !asset.is(measure(&file).map_err(storage)?) {
            return Err(Refusal::Integrity(format!(
                "staged {} no longer matches {}",
                asset.name, candidate.tag
            )));
        }
        let publisher = match self.policy {
            PublisherPolicy::WindowsUnenrolled | PublisherPolicy::LinuxPackage => {
                PublisherEvidence::UnenrolledIndependentDigest
            }
            policy => {
                let scratch = dir.join(SCRATCH);
                fs::create_dir_all(&scratch).map_err(storage)?;
                if !fs::symlink_metadata(&scratch).map_err(storage)?.is_dir() {
                    return Err(Refusal::Integrity(
                        "scratch is not a staging directory".into(),
                    ));
                }
                let subject = verifier
                    .verify(&artifact_path, &scratch, &policy)
                    .map_err(Refusal::Publisher)?;
                let expected = match policy {
                    PublisherPolicy::MacDeveloperId { team_id, .. } => team_id,
                    PublisherPolicy::WindowsAuthenticode { publisher } => publisher,
                    PublisherPolicy::WindowsUnenrolled | PublisherPolicy::LinuxPackage => {
                        unreachable!()
                    }
                };
                if subject != expected {
                    return Err(Refusal::Publisher(
                        "signer differs from the build pin".into(),
                    ));
                }
                PublisherEvidence::Verified { subject }
            }
        };
        Ok(Sealed {
            tag: candidate.tag.clone(),
            artifact_path,
            sha256: asset.sha256,
            publisher,
            file,
        })
    }
}

/// A verified stage before the directory lock is attached, so a refusal can
/// still clean up while the caller holds the lock.
struct Sealed {
    tag: ReleaseTag,
    artifact_path: PathBuf,
    sha256: [u8; 32],
    publisher: PublisherEvidence,
    file: File,
}

impl Sealed {
    fn holding(self, lock: StageLock) -> VerifiedStage {
        let Self {
            tag,
            artifact_path,
            sha256,
            publisher,
            file,
        } = self;
        VerifiedStage {
            tag,
            artifact_path,
            sha256,
            publisher,
            file,
            _lock: lock,
        }
    }
}

/// One address for a release file and the origins it may redirect to.
struct Source {
    url: String,
    origins: Vec<String>,
}

/// The next source is only for one that cannot be reached. Wrong bytes, a full
/// disk and a cancellation end the attempt.
fn first_reachable<T>(
    sources: Vec<Source>,
    mut attempt: impl FnMut(&Source) -> Result<T, Refusal>,
) -> Result<T, Refusal> {
    let mut failures = Vec::new();
    for source in &sources {
        match attempt(source) {
            Err(Refusal::Unavailable(reason)) => failures.push(reason),
            result => return result,
        }
    }
    Err(Refusal::Unavailable(failures.join("; ")))
}

/// `major.minor.build` of the running Windows or the Darwin version of the
/// running macOS, as electron-updater compares them (`os.release()`).
fn system_version() -> Option<[u64; 3]> {
    #[cfg(windows)]
    {
        use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
        use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
        let mut info = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is a writable OSVERSIONINFOW that states its own size.
        let status = unsafe { RtlGetVersion(&mut info) };
        (status == 0).then_some(
            [info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber].map(u64::from),
        )
    }
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{c_char, c_int, c_void};
        unsafe extern "C" {
            // <sys/sysctl.h>
            fn sysctlbyname(
                name: *const c_char,
                old: *mut c_void,
                old_size: *mut usize,
                new: *mut c_void,
                new_size: usize,
            ) -> c_int;
        }
        let mut text = [0u8; 64];
        let mut size = text.len();
        // SAFETY: the name is NUL-terminated, and `text` holds `size` bytes.
        let status = unsafe {
            sysctlbyname(
                c"kern.osrelease".as_ptr(),
                text.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        let release = std::ffi::CStr::from_bytes_until_nul(&text).ok()?;
        (status == 0)
            .then(|| parse_system_version(release.to_str().ok()?))
            .flatten()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

impl Target {
    pub(crate) fn supported(self) -> Result<(), Refusal> {
        self.feed(
            &ReleaseTag::parse_tag("v0.0.1").expect("static tag"),
            Channel::Stable,
        )
        .map(drop)
    }
}

#[derive(Deserialize)]
struct ReleaseRecord {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<RecordAsset>,
}

#[derive(Deserialize)]
struct RecordAsset {
    name: String,
    size: u64,
    state: String,
    digest: Option<String>,
    browser_download_url: String,
}

struct AuthenticAsset {
    size: u64,
    sha256: [u8; 32],
}

impl ReleaseRecord {
    /// The record as Landing relays it, held to the same checks as GitHub's own.
    fn relayed(selected: &Selected, endpoints: &Endpoints) -> Self {
        let tag_name = selected.tag.to_string();
        let assets = selected
            .relayed
            .iter()
            .map(|file| RecordAsset {
                name: file.name.clone(),
                size: file.size,
                state: "uploaded".to_owned(),
                digest: Some(format!("sha256:{}", file.sha256)),
                browser_download_url: format!(
                    "{}{tag_name}/{}",
                    endpoints.github_download, file.name
                ),
            })
            .collect();
        Self {
            tag_name,
            draft: false,
            prerelease: false,
            assets,
        }
    }

    /// The named asset, checked for upload state, digest, size and canonical URL.
    fn asset(
        &self,
        name: &str,
        endpoints: &Endpoints,
        limit: u64,
    ) -> Result<Option<AuthenticAsset>, Refusal> {
        let Some(asset) = self.assets.iter().find(|asset| asset.name == name) else {
            return Ok(None);
        };
        let refuse =
            |reason: &str| Err(Refusal::Metadata(format!("GitHub asset {name}: {reason}")));
        if asset.state != "uploaded" {
            return refuse("not fully uploaded");
        }
        if asset.size == 0 || asset.size > limit {
            return refuse("size outside the allowed range");
        }
        let expected_url = format!("{}{}/{name}", endpoints.github_download, self.tag_name);
        if asset.browser_download_url != expected_url {
            return refuse("download URL is not the canonical release URL");
        }
        let Some(sha256) = asset
            .digest
            .as_deref()
            .and_then(|digest| digest.strip_prefix("sha256:"))
            .and_then(parse_hex::<32>)
        else {
            return refuse("no SHA-256 digest");
        };
        Ok(Some(AuthenticAsset {
            size: asset.size,
            sha256,
        }))
    }
}

struct FeedEntry {
    size: u64,
    sha512: [u8; 64],
    /// Size and SHA-512 of the disk image, if the feed lists it.
    disk_image: Option<(u64, [u8; 64])>,
    minimum_system: Option<[u64; 3]>,
}

impl FeedEntry {
    /// An unknown system version does not hold an update back. The installer
    /// checks the system itself.
    fn runs_on(&self, system: Option<[u64; 3]>) -> bool {
        match (self.minimum_system, system) {
            (Some(minimum), Some(system)) => system >= minimum,
            _ => true,
        }
    }
}

#[derive(Default)]
struct FeedFile {
    url: Option<String>,
    sha512: Option<String>,
    size: Option<String>,
    block_map_size: Option<String>,
    admin: Option<String>,
}

/// The disk image beside a macOS update file.
pub(crate) fn disk_image_of(artifact: &str) -> Option<String> {
    artifact
        .strip_suffix(".zip")
        .map(|base| format!("{base}.dmg"))
}

/// Parses electron-builder's `latest*.yml` strictly: the fixed shape it writes,
/// no other keys, no duplicates. Anything else is refused, not guessed.
fn parse_feed(
    bytes: &[u8],
    tag: &ReleaseTag,
    metadata: &str,
    artifact: &str,
) -> Result<FeedEntry, Refusal> {
    let refuse = |reason: String| Refusal::Metadata(format!("{metadata}: {reason}"));
    let text = std::str::from_utf8(bytes).map_err(|_| refuse("not UTF-8".to_owned()))?;
    let (mut version, mut path, mut sha512, mut release_date) = (None, None, None, None);
    let mut minimum = None;
    let mut files: Vec<FeedFile> = Vec::new();
    let (mut in_files, mut saw_files) = (false, false);
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        if line.contains('\t') || line.contains('\r') {
            return Err(refuse("unexpected control characters".to_owned()));
        }
        if let Some(item) = line.strip_prefix("  - ") {
            if !in_files {
                return Err(refuse("list item outside files".to_owned()));
            }
            files.push(FeedFile::default());
            set_file_field(files.last_mut().expect("just pushed"), item).map_err(&refuse)?;
            continue;
        }
        if let Some(field) = line.strip_prefix("    ") {
            let Some(file) = files.last_mut().filter(|_| in_files) else {
                return Err(refuse("indented field outside a file entry".to_owned()));
            };
            set_file_field(file, field).map_err(&refuse)?;
            continue;
        }
        if line.starts_with(' ') {
            return Err(refuse("unexpected indentation".to_owned()));
        }
        in_files = false;
        let (key, value) = split_field(line).map_err(&refuse)?;
        match key {
            "version" => set_once(&mut version, value),
            "path" => set_once(&mut path, value),
            "sha512" => set_once(&mut sha512, value),
            "releaseDate" => set_once(&mut release_date, value),
            // EVB Viewer uses the Darwin version on Mac and the Windows build on PC.
            "minimumSystemVersion"
                if metadata.starts_with("latest-") || metadata.starts_with("native-nightly-") =>
            {
                set_once(&mut minimum, value)
            }
            "files" if value.is_empty() && !saw_files => {
                (in_files, saw_files) = (true, true);
                Ok(())
            }
            other => Err(format!("unsupported key {other}")),
        }
        .map_err(&refuse)?;
    }
    if version.as_deref() != Some(tag.version()) {
        return Err(refuse(format!("version is not {}", tag.version())));
    }
    if path.as_deref() != Some(artifact) {
        return Err(refuse(format!("path is not {artifact}")));
    }
    let minimum_system = minimum
        .map(|value| {
            parse_system_version(&value)
                .ok_or_else(|| refuse(format!("invalid minimumSystemVersion {value}")))
        })
        .transpose()?;
    let (mut matching, mut disk_image) = (None, None);
    let companion = disk_image_of(artifact);
    let mut names = HashSet::new();
    for file in &files {
        let (Some(url), Some(file_sha512), Some(size)) = (&file.url, &file.sha512, &file.size)
        else {
            return Err(refuse("incomplete file entry".to_owned()));
        };
        if !names.insert(url) || (url != artifact && companion.as_ref() != Some(url)) {
            return Err(refuse(format!("unexpected or repeated file {url}")));
        }
        let size = parse_decimal(size)
            .filter(|size| *size > 0)
            .ok_or_else(|| refuse(format!("invalid size for {url}")))?;
        let digest = base64::engine::general_purpose::STANDARD
            .decode(file_sha512)
            .ok()
            .and_then(|bytes| <[u8; 64]>::try_from(bytes).ok())
            .ok_or_else(|| refuse("sha512 is not a base64 SHA-512".to_owned()))?;
        if file
            .block_map_size
            .as_deref()
            .is_some_and(|value| parse_decimal(value).is_none())
            || file
                .admin
                .as_deref()
                .is_some_and(|value| value != "true" && value != "false")
        {
            return Err(refuse(format!("invalid optional field for {url}")));
        }
        if url == artifact {
            matching = Some((file_sha512, size, digest));
        } else {
            disk_image = Some((size, digest));
        }
    }
    let (file_sha512, size, digest) =
        matching.ok_or_else(|| refuse(format!("files does not list {artifact}")))?;
    if sha512.as_ref() != Some(file_sha512) {
        return Err(refuse(
            "top-level sha512 differs from the file entry".to_owned(),
        ));
    }
    Ok(FeedEntry {
        size,
        sha512: digest,
        disk_image,
        minimum_system,
    })
}

/// Exactly three numbers: electron-updater ignores any other form.
fn parse_system_version(value: &str) -> Option<[u64; 3]> {
    let mut parts = value.split('.').map(parse_decimal);
    let version = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(version)
}

fn set_file_field(file: &mut FeedFile, line: &str) -> Result<(), String> {
    let (key, value) = split_field(line)?;
    let slot = match key {
        "url" => &mut file.url,
        "sha512" => &mut file.sha512,
        "size" => &mut file.size,
        "blockMapSize" => &mut file.block_map_size,
        "isAdminRightsRequired" => &mut file.admin,
        other => return Err(format!("unsupported file key {other}")),
    };
    set_once(slot, value)
}

fn split_field(line: &str) -> Result<(&str, String), String> {
    let (key, value) = line
        .split_once(':')
        .ok_or_else(|| format!("not a key: value line: {line}"))?;
    if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err(format!("invalid key {key}"));
    }
    let value = value.trim();
    let unquoted = match value.as_bytes() {
        [b'\'', .., b'\''] if value.len() >= 2 => &value[1..value.len() - 1],
        [b'"', .., b'"'] if value.len() >= 2 => &value[1..value.len() - 1],
        _ => value,
    };
    if unquoted.contains(['\'', '"', '\\', '#']) {
        return Err(format!("unsupported value for {key}"));
    }
    Ok((key, unquoted.to_owned()))
}

fn set_once(slot: &mut Option<String>, value: String) -> Result<(), String> {
    if slot.replace(value).is_some() {
        return Err("duplicate key".to_owned());
    }
    Ok(())
}

fn parse_decimal(value: &str) -> Option<u64> {
    (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}

fn parse_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2
        || !text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let mut out = [0_u8; N];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn is_cohort(value: &str) -> bool {
    (16..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
}

fn cohort_from_set_cookie(header: &str) -> Option<String> {
    let pair = header.split(';').next()?.trim();
    let value = pair.strip_prefix(COHORT_COOKIE)?.strip_prefix('=')?;
    is_cohort(value).then(|| value.to_owned())
}

fn replaced(staged: &ReleaseTag, now: Option<ReleaseTag>) -> Refusal {
    match now {
        Some(now) if now > *staged => Refusal::Superseded {
            staged: staged.clone(),
            now,
        },
        now => Refusal::Withdrawn {
            staged: staged.clone(),
            now,
        },
    }
}

fn unavailable(error: TransportError) -> Refusal {
    Refusal::Unavailable(error.to_string())
}

fn storage(error: io::Error) -> Refusal {
    Refusal::Storage(error.to_string())
}

/// Removes the staged files when a refusal means the stage must not be used.
fn discard_on_refusal<T>(
    dir: &Path,
    operation: impl FnOnce() -> Result<T, Refusal>,
) -> Result<T, Refusal> {
    let result = operation();
    if let Err(refusal) = &result
        && refusal.disposition() == crate::Disposition::Discarded
    {
        clear_stage(dir)?;
    }
    result
}

/// An exclusive lock on a staging or handoff file. A concurrent spawn can
/// temporarily retain another descriptor for the same open file on Unix.
/// Release the lock at the end of the operation, even with that copy alive.
pub struct StageLock(File);

impl Drop for StageLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl StageLock {
    pub fn try_lock(file: File) -> Result<Self, TryLockError> {
        file.try_lock()?;
        Ok(Self(file))
    }

    fn acquire(dir: &Path) -> Result<Self, Refusal> {
        fs::create_dir_all(dir).map_err(storage)?;
        if !fs::symlink_metadata(dir).map_err(storage)?.is_dir() {
            return Err(Refusal::Storage(
                "the staging path is not a directory".to_owned(),
            ));
        }
        let path = dir.join(STAGE_LOCK_FILE);
        let file = match File::create_new(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if !fs::symlink_metadata(&path).map_err(storage)?.is_file() {
                    return Err(Refusal::Storage(
                        "the stage lock is not a regular file".into(),
                    ));
                }
                OpenOptions::new().write(true).open(path).map_err(storage)?
            }
            Err(error) => return Err(storage(error)),
        };
        match Self::try_lock(file) {
            Ok(lock) => Ok(lock),
            Err(TryLockError::WouldBlock) => Err(Refusal::Busy),
            Err(TryLockError::Error(error)) => Err(storage(error)),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    schema: u32,
    tag: String,
    artifact: String,
    size: u64,
    sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha512: Option<String>,
}

impl Receipt {
    fn matches(&self, candidate: &Candidate) -> bool {
        self.tag == candidate.tag.as_tag()
            && self.artifact == candidate.artifact.name
            && self.size == candidate.artifact.size
            && self.sha256 == hex(&candidate.artifact.sha256)
            && self.sha512 == sha512_text(&candidate.artifact)
    }
}

fn sha512_text(asset: &Asset) -> Option<String> {
    asset
        .sha512
        .map(|digest| base64::engine::general_purpose::STANDARD.encode(digest))
}

fn write_receipt(dir: &Path, candidate: &Candidate) -> Result<(), Refusal> {
    let receipt = Receipt {
        schema: RECEIPT_SCHEMA,
        tag: candidate.tag.as_tag().to_owned(),
        artifact: candidate.artifact.name.clone(),
        size: candidate.artifact.size,
        sha256: hex(&candidate.artifact.sha256),
        sha512: sha512_text(&candidate.artifact),
    };
    let temporary = dir.join(format!("{RECEIPT}.partial"));
    let mut file = File::create_new(&temporary).map_err(storage)?;
    file.write_all(
        &serde_json::to_vec(&receipt).map_err(|error| Refusal::Storage(error.to_string()))?,
    )
    .and_then(|()| crate::sync_file(&file))
    .map_err(storage)?;
    fs::rename(&temporary, dir.join(RECEIPT)).map_err(storage)?;
    sync_dir(dir)
}

fn read_receipt(dir: &Path) -> Result<Option<Receipt>, Refusal> {
    let path = dir.join(RECEIPT);
    let bytes = match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(storage(error)),
        Ok(metadata) if !metadata.is_file() || metadata.len() > 4096 => {
            return Err(Refusal::Integrity(
                "the stage receipt is not a small regular file".to_owned(),
            ));
        }
        Ok(_) => fs::read(&path).map_err(storage)?,
    };
    let receipt: Receipt = serde_json::from_slice(&bytes)
        .map_err(|_| Refusal::Integrity("the stage receipt is unreadable".to_owned()))?;
    if receipt.schema != RECEIPT_SCHEMA {
        return Err(Refusal::Integrity(
            "the stage receipt has an unknown schema".to_owned(),
        ));
    }
    Ok(Some(receipt))
}

/// Where the copy of `asset` in `dir` belongs.
fn staged(dir: &Path, asset: &Asset) -> PathBuf {
    if asset.name.ends_with(".exe") {
        dir.join(staged_setup(&asset.sha256))
    } else {
        dir.join(&asset.name)
    }
}

/// The name of a staged setup for Windows. Windows can start one from the stage long after
/// it was put there, with the arguments of its time, and also by a short name. So the name
/// says which bytes it has: no other release takes it, whether the setup is still there or
/// not. The digest comes first because a short name keeps only the start. It is no longer
/// than the name in any release, because the path has to fit into the command of a repair.
pub fn staged_setup(sha256: &[u8; 32]) -> String {
    format!("{}{SETUP}", &hex(sha256)[..DIGITS])
}

/// Whether the stage gives an installer or a part of one this name. Versions up to 0.2.0
/// keep the one that it has in the release.
fn names_artifact(name: &str) -> bool {
    let digits = name.bytes().take_while(u8::is_ascii_hexdigit).count();
    name.starts_with(ARTIFACT_PREFIX) || (digits == DIGITS && name[digits..].starts_with(SETUP))
}

fn beside(target: &Path, ending: &str) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(".");
    name.push(ending);
    name.into()
}

fn folder(target: &Path) -> &Path {
    target.parent().expect("a file in the stage")
}

/// The installers that an unfinished setup still needs.
fn awaited_setups() -> io::Result<Vec<PathBuf>> {
    #[cfg(feature = "fixture")]
    if let Some(awaited) = crate::fixture::awaited_setups() {
        return awaited;
    }
    #[cfg(windows)]
    return crate::windows::successor::awaited_setups();
    #[cfg(not(windows))]
    Ok(Vec::new())
}

/// How many copies of the installer the disk takes at the same time.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Room {
    ForOne,
    ForTwo,
}

/// As long as nobody can say which installers are awaited, every one stays, and each
/// release adds another. The disk must not fill up with them. `kept` comes from the
/// cleaning itself, because a second question can have another answer.
fn room(dir: &Path, size: u64, kept: Option<Unknown>) -> Result<Room, Refusal> {
    const SPARE: u64 = 2 * 1024 * 1024 * 1024;
    let Some(Unknown(reason)) = kept else {
        return Ok(Room::ForTwo);
    };
    let free = free_space(dir).map_err(storage)?;
    let one = size.saturating_add(SPARE);
    if free < one {
        return Err(Refusal::Storage(format!(
            "old installers have to stay ({reason}), and the disk has only {free} bytes left"
        )));
    }
    Ok(if free < one.saturating_add(size) {
        Room::ForOne
    } else {
        Room::ForTwo
    })
}

fn free_space(dir: &Path) -> io::Result<u64> {
    #[cfg(feature = "fixture")]
    if let Some(free) = crate::fixture::free_space() {
        return Ok(free);
    }
    #[cfg(windows)]
    return crate::windows::free_space(dir);
    #[cfg(not(windows))]
    {
        let _ = dir;
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Why nobody can say which installers are awaited, so that some may stay for nothing.
struct Unknown(String);

/// Removes only what the selector writes. The lock file stays with its holder.
fn clear_stage(dir: &Path) -> Result<Option<Unknown>, Refusal> {
    clear_stage_except(dir, awaited_setups())
}

/// A setup that was cut off runs again from here at the next sign-in, so its file
/// stays until then. If nobody can say which one that is, every installer stays.
fn clear_stage_except(
    dir: &Path,
    awaited: io::Result<Vec<PathBuf>>,
) -> Result<Option<Unknown>, Refusal> {
    // Windows can start it by its short name.
    let real = |path: &Path| match fs::canonicalize(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        path => path.map(Some),
    };
    let awaited = awaited.and_then(|setups| {
        let setups = setups.iter().filter_map(|setup| real(setup).transpose());
        setups.collect::<io::Result<Vec<_>>>()
    });
    let mut unknown = awaited.as_ref().err().map(|why| Unknown(why.to_string()));
    let entries = match fs::read_dir(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(unknown),
        entries => entries.map_err(storage)?,
    };
    for entry in entries {
        let entry = entry.map_err(storage)?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let artifact = names_artifact(&name);
        let owned =
            artifact || name == RECEIPT || name == format!("{RECEIPT}.partial") || name == SCRATCH;
        if !owned {
            continue;
        }
        let path = entry.path();
        // file_type() does not follow symlinks, so a planted link is unlinked, not followed.
        if entry.file_type().map_err(storage)?.is_dir() {
            fs::remove_dir_all(&path).map_err(storage)?;
            continue;
        }
        let stays = artifact
            && match &awaited {
                Ok(setups) => match real(&path) {
                    Ok(path) => path.is_some_and(|path| setups.contains(&path)),
                    Err(_) if setups.is_empty() => false,
                    Err(why) => {
                        unknown.get_or_insert(Unknown(why.to_string()));
                        true
                    }
                },
                Err(_) => path.extension().is_some_and(|extension| extension == "exe"),
            };
        if !stays {
            fs::remove_file(&path).map_err(storage)?;
        }
    }
    sync_dir(dir)?;
    Ok(unknown)
}

/// Opens a staged file for reading. On Windows the handle shares read access
/// only, so nothing can replace, rename or delete the verified bytes while it
/// is open; the image loader and NSIS open read-only and still run.
fn open_regular(path: &Path) -> io::Result<File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ: u32 = 1;
        options.share_mode(FILE_SHARE_READ);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

fn measure(file: &File) -> io::Result<(u64, [u8; 32], [u8; 64])> {
    let mut reader = file.take(MAX_ARTIFACT_BYTES + 1);
    let mut sha256 = Sha256::new();
    let mut sha512 = Sha512::new();
    let mut size = 0_u64;
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        sha256.update(&buffer[..read]);
        sha512.update(&buffer[..read]);
    }
    reader.into_inner().rewind()?;
    Ok((size, sha256.finalize().into(), sha512.finalize().into()))
}

fn sync_dir(dir: &Path) -> Result<(), Refusal> {
    #[cfg(unix)]
    File::open(dir)
        .and_then(|directory| crate::sync_file(&directory))
        .map_err(storage)?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

struct HashingWriter {
    file: File,
    sha256: Sha256,
    sha512: Sha512,
}

impl HashingWriter {
    fn new(file: File) -> Self {
        Self {
            file,
            sha256: Sha256::new(),
            sha512: Sha512::new(),
        }
    }

    fn finish(self) -> (File, [u8; 32], [u8; 64]) {
        (
            self.file,
            self.sha256.finalize().into(),
            self.sha512.finalize().into(),
        )
    }
}

impl Sink for HashingWriter {
    fn restart(&mut self) -> io::Result<()> {
        self.file.set_len(0)?;
        self.file.rewind()?;
        self.sha256 = Sha256::new();
        self.sha512 = Sha512::new();
        Ok(())
    }
}

impl Write for HashingWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.file.write(bytes)?;
        self.sha256.update(&bytes[..written]);
        self.sha512.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str, tag: &ReleaseTag) -> Result<FeedEntry, Refusal> {
        let artifact = "EVB-Viewer-Next-0.1.630-arm64.zip";
        parse_feed(text.as_bytes(), tag, "latest-mac.yml", artifact)
    }

    const MAC_FEED: &str = "version: 0.1.630
files:
  - url: EVB-Viewer-Next-0.1.630-arm64.zip
    sha512: odVPggUAU/p/woFk/5pT1VZe53eCYlllzGcPwIjaPuRpG9QVp88Rms69w8U8YBnj/EVmNOe6zXGtSBctt2KhEA==
    size: 145615846
  - url: EVB-Viewer-Next-0.1.630-arm64.dmg
    sha512: 6a95TfgAoMG9wWmkSaupvvXhz4JewVmuvr6aVdtFU63Z1TxQb42u1l6/bzvf/GCdbdiaYZWasi+RLHlGl/4Gig==
    size: 144181189
path: EVB-Viewer-Next-0.1.630-arm64.zip
sha512: odVPggUAU/p/woFk/5pT1VZe53eCYlllzGcPwIjaPuRpG9QVp88Rms69w8U8YBnj/EVmNOe6zXGtSBctt2KhEA==
releaseDate: '2026-12-19T13:32:32.386Z'
";

    #[test]
    fn parses_the_published_mac_feed() {
        let tag = ReleaseTag::parse_tag("v0.1.630").unwrap();
        let entry = parse(MAC_FEED, &tag).unwrap();
        assert_eq!(entry.size, 145_615_846);
        assert_eq!(&entry.sha512[..4], &[0xa1, 0xd5, 0x4f, 0x82]);
    }

    #[test]
    fn refuses_feeds_that_do_not_bind_exactly() {
        let tag = ReleaseTag::parse_tag("v0.1.630").unwrap();
        let other = ReleaseTag::parse_tag("v0.1.631").unwrap();
        assert!(parse(MAC_FEED, &other).is_err());
        for (from, to) in [
            (
                "path: EVB-Viewer-Next-0.1.630-arm64.zip",
                "path: EVB-Viewer-Next-0.1.630-x64.zip",
            ),
            ("releaseDate:", "stagingPercentage: 10\nreleaseDate:"),
            ("    size: 145615846", "    size: 145615846\n    size: 1"),
            (
                "sha512: odVPggUAU/p/woFk/5pT1VZe53eCYlllzGcPwIjaPuRpG9QVp88Rms69w8U8YBnj/EVmNOe6zXGtSBctt2KhEA==\nreleaseDate",
                "sha512: AAAA\nreleaseDate",
            ),
            (
                "  - url: EVB-Viewer-Next-0.1.630-arm64.dmg",
                "  - url: EVB-Viewer-Next-0.1.630-arm64.zip",
            ),
            ("version: 0.1.630", "version: 0.1.630\nversion: 0.1.630"),
            ("files:", "files:\n\t"),
        ] {
            let edited = MAC_FEED.replacen(from, to, 1);
            assert_ne!(edited, MAC_FEED, "{from}");
            assert!(parse(&edited, &tag).is_err(), "accepted {to}");
        }
    }

    #[test]
    fn the_oldest_system_is_read_from_viewer_feeds_only() {
        let tag = ReleaseTag::parse_tag("v0.1.638").unwrap();
        let digest = base64::engine::general_purpose::STANDARD.encode([7_u8; 64]);
        let name = "EVB-Viewer-0.1.638-x64-setup.exe";
        let parse = |metadata: &str, minimum: &str| {
            let text = format!(
                "version: 0.1.638\nfiles:\n  - url: {name}\n    sha512: {digest}\n    size: 24\npath: {name}\nsha512: {digest}\nminimumSystemVersion: {minimum}\nreleaseDate: '2026-12-25T00:00:00.000Z'\n"
            );
            parse_feed(text.as_bytes(), &tag, metadata, name)
        };
        let entry = parse("latest-win-x64.yml", "10.0.17134").unwrap();
        assert!(entry.runs_on(Some([10, 0, 17134])));
        assert!(entry.runs_on(Some([10, 0, 26100])));
        assert!(entry.runs_on(None));
        assert!(!entry.runs_on(Some([10, 0, 16299])));
        assert!(!entry.runs_on(Some([6, 3, 99999])));
        for invalid in ["10.0", "10.0.17134.1", "10.0.x", "''"] {
            assert!(parse("latest-win-x64.yml", invalid).is_err(), "{invalid}");
        }
        assert!(parse("native-nightly-win-x64.yml", "10.0.17134").is_ok());
        assert!(parse("next-win-x64.yml", "10.0.17134").is_err());
        assert!(parse("next-mac.yml", "23.0.0").is_err());
        // macOS 14 is Darwin 23.
        let entry = parse("latest-mac.yml", "23.0.0").unwrap();
        assert!(entry.runs_on(Some([23, 0, 0])));
        assert!(entry.runs_on(Some([25, 1, 0])));
        assert!(!entry.runs_on(Some([22, 6, 0])));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn the_running_system_has_a_version() {
        // Windows 10 or macOS 11.
        let oldest = if cfg!(windows) { 10 } else { 20 };
        assert!(system_version().unwrap()[0] >= oldest);
    }

    #[test]
    fn cohort_cookie_is_validated() {
        assert_eq!(
            cohort_from_set_cookie("evb_release_cohort=0f3c-11aa-22bb-33cc; Path=/; HttpOnly")
                .as_deref(),
            Some("0f3c-11aa-22bb-33cc")
        );
        assert_eq!(
            cohort_from_set_cookie("evb_release_cohort=; Max-Age=0"),
            None
        );
        assert_eq!(cohort_from_set_cookie("other=1"), None);
        assert!(!is_cohort("a b"));
    }

    #[test]
    fn the_stage_owns_installers_with_and_without_a_digest() {
        for (name, ours) in [
            ("EVB-Viewer-0.2.0-x64-setup.exe", true),
            ("0123456789abcdef-EVB-setup.exe", true),
            ("0123456789abcdef-EVB-setup.exe.partial", true),
            ("0123456789abcdef-EVB-setup.exe.mirror.partial", true),
            ("0123456789abcde-EVB-setup.exe", false),
            ("0123456789abcdef-another-setup.exe", false),
            ("0123456789abcdef", false),
            ("é-EVB-setup.exe", false),
        ] {
            assert_eq!(names_artifact(name), ours, "{name}");
        }
        // A path that had room for the setup of a release has room for this name.
        let shortest = "EVB-Viewer-0.2.1-x64-setup.exe";
        assert!(staged_setup(&[0; 32]).len() <= shortest.len());
    }

    #[test]
    fn newer_stable_retires_a_native_nightly_image_but_not_nexts() {
        let running = ReleaseTag::parse_version("0.2.1").unwrap();
        for (product, version, keep) in [
            ("EVB-Viewer", "0.2.1-nightly.20261228.1", false),
            ("EVB-Viewer", "0.2.2-nightly.20261228.1", true),
            ("EVB-Viewer-Next", "0.1.638-nightly.20261228.1", true),
        ] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path();
            let artifact = format!("{product}-{version}-arm64.dmg");
            fs::write(dir.join(&artifact), b"image").unwrap();
            let receipt = Receipt {
                schema: RECEIPT_SCHEMA,
                tag: format!("v{version}"),
                artifact: artifact.clone(),
                size: 5,
                sha256: hex(&[0; 32]),
                sha512: None,
            };
            fs::write(dir.join(RECEIPT), serde_json::to_vec(&receipt).unwrap()).unwrap();
            assert_eq!(Updater::discard_installed(dir, &running).unwrap(), keep);
            assert_eq!(dir.join(artifact).exists(), keep);
            assert_eq!(dir.join(RECEIPT).exists(), keep);
        }
    }

    #[test]
    fn a_setup_that_runs_again_at_the_next_sign_in_stays_staged() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        let [awaited, newer] = [
            "EVB-Viewer-0.2.1-x64-setup.exe",
            "0123456789abcdef-EVB-setup.exe",
        ]
        .map(|name| dir.join(name));
        let rest = ["0123456789abcdef-EVB-setup.exe.partial", RECEIPT];
        let fill = || {
            for path in [&awaited, &newer] {
                fs::write(path, "setup").unwrap();
            }
            for name in rest {
                fs::write(dir.join(name), "{}").unwrap();
            }
        };
        let gone = || rest.iter().all(|name| !dir.join(name).exists());

        // The next release was asked for and did not arrive.
        fill();
        let kept =
            clear_stage_except(dir, Ok(vec![awaited.clone(), dir.join("gone.exe")])).unwrap();
        assert!(kept.is_none());
        assert!(awaited.exists() && !newer.exists() && gone());
        // Nobody can say which file it is: the entries or the path cannot be read.
        let unreadable = Ok(vec![PathBuf::from("a\0b")]);
        for unknown in [Err(io::Error::other("unreadable")), unreadable] {
            fill();
            assert!(clear_stage_except(dir, unknown).unwrap().is_some());
            assert!(awaited.exists() && newer.exists() && gone());
        }
        // Once nothing starts it any more it goes like any other.
        clear_stage_except(dir, Ok(Vec::new())).unwrap();
        assert!(!awaited.exists() && !newer.exists());
    }
}
