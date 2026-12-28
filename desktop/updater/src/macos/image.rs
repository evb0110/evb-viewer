//! The disk image of a release, for whoever has an administrator at hand. The
//! app checks the image as it checks an update and opens it. The person drags
//! the app to Applications, and Finder asks for the administrator's name and
//! password. Nothing of ours runs with those rights.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::opening::{self, Item};
use super::process::run_tool;
use super::signature::MacVerifier;
use super::successor::{APPLICATIONS, app_name, occupied};
use super::{Error, install};
use crate::successor::{Native, Open, Place};
use crate::{
    Blocked, Identity, Problem, PublisherPolicy, PublisherVerifier, ReleaseTag, Updater,
    VerifiedStage,
};

pub(super) struct Image {
    /// The app that the person replaces, or puts there for the first time.
    target: PathBuf,
    staging: PathBuf,
    verifier: MacVerifier,
    /// Whether it is another app than this one. Then nothing here says what its
    /// signature was before, and it may be running.
    other: bool,
}

/// The way through an administrator for the update of the app at `bundle`.
/// `None` where dragging the app to Applications would not replace this one.
pub fn image_place(bundle: &Path) -> Option<Arc<dyn Place>> {
    let place = Image::new(
        bundle.to_owned(),
        MacVerifier::new(bundle.to_owned()),
        false,
    )?;
    Some(Arc::new(place))
}

impl Image {
    pub(super) fn new(target: PathBuf, verifier: MacVerifier, other: bool) -> Option<Self> {
        let identity = if other {
            Identity::Stable
        } else {
            Identity::THIS_BUILD
        };
        if target != Path::new(APPLICATIONS).join(app_name(identity)) {
            return None;
        }
        Some(Self {
            target,
            staging: staging()?,
            verifier,
            other,
        })
    }
}

/// In the caches of the user, because an image can be on any volume.
fn staging() -> Option<PathBuf> {
    let caches = std::env::home_dir()?.join("Library/Caches");
    caches
        .is_absolute()
        .then(|| caches.join(format!("{}.image", Identity::THIS_BUILD.bundle_id())))
}

/// Removes the image once `bundle` is no older than it. The person did the
/// installation, so nothing reports its end. Not while the app runs from the
/// open image itself. Tells once why an image that is still wanted did not open.
pub fn recover_image(bundle: &Path, running: &ReleaseTag) -> Option<String> {
    let staging = staging().filter(|staging| staging.exists())?;
    let from_image = install::obstacle(bundle, &staging)
        .is_some_and(|blocked| blocked.problem == Problem::Misplaced);
    let failed = opening::take_failure(&staging);
    if from_image || Updater::discard_installed(&staging, running) == Ok(false) {
        return None;
    }
    failed
}

impl PublisherVerifier for Image {
    fn verify(
        &self,
        artifact: &Path,
        _: &Path,
        policy: &PublisherPolicy,
    ) -> Result<String, String> {
        let installed = (!self.other)
            .then(|| self.verifier.installed_requirement())
            .transpose()
            .map_err(|error| error.to_string())?;
        verify(&self.verifier, artifact, policy, installed.as_deref())
            .map_err(|error| error.to_string())
    }
}

pub(super) fn verify(
    verifier: &MacVerifier,
    image: &Path,
    policy: &PublisherPolicy,
    installed: Option<&str>,
) -> Result<String, Error> {
    // Outside the staging directory, so that an image which an interruption
    // leaves open cannot keep that from being cleared.
    let mount = std::env::temp_dir().join(format!(
        "evb-viewer-image-{}-{}",
        std::process::id(),
        now().as_nanos()
    ));
    fs::create_dir(&mount).map_err(|error| Error::io("opening the disk image", error))?;
    let verified = verifier.verify_image(image, &mount, policy, installed);
    // Only the empty folder: never what may still be open in it.
    let _ = fs::remove_dir(&mount);
    verified
}

fn now() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

/// Marks `image` as a download, as a browser does, so that macOS checks the
/// app that comes out of it before its first start.
pub(super) fn quarantine(image: &Path) -> Result<(), Error> {
    let value = format!("0081;{:x};EVB Viewer;", now().as_secs());
    let args = [
        "-w".as_ref(),
        "com.apple.quarantine".as_ref(),
        value.as_ref(),
        image.as_os_str(),
    ];
    let output = run_tool("/usr/bin/xattr", &args, Duration::from_secs(10))
        .map_err(|error| Error::io("marking the disk image", error))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(Error::new(
            super::Reason::Io,
            format!("marking the disk image: {}", output.stderr.trim()),
        ))
    }
}

impl Place for Image {
    fn staging(&self) -> &Path {
        &self.staging
    }

    /// The installed successor, not the app that the image would install.
    fn native(&self) -> Option<Native> {
        self.other
            .then(|| super::successor::native_at(&self.target))
            .flatten()
    }

    /// Finder cannot replace an app that runs. This one quits by itself.
    fn occupied(&self) -> Result<bool, String> {
        if self.other {
            occupied(&[&self.target])
        } else {
            Ok(false)
        }
    }

    fn obstacle(&self) -> Option<Blocked> {
        None
    }

    fn install(
        &self,
        stage: VerifiedStage,
        _: Option<&str>,
        _: &PublisherPolicy,
        _: &dyn Fn() -> bool,
        _: &dyn Fn() -> bool,
    ) -> Result<Open, Blocked> {
        quarantine(stage.artifact_path())?;
        let staging = self.staging.clone();
        // The stage keeps the image as it was checked until it is opened.
        Ok(Box::new(move || {
            opening::open(Item::Image(stage.artifact_path()), &staging)
                .map_err(|error| Blocked::new(Problem::NotOpened, error.to_string()))
        }))
    }

    fn launch(&self, image: &Path) -> Result<(), String> {
        opening::open(Item::Image(image), &self.staging).map_err(|error| error.to_string())
    }
}

/// Whether the user of this session may answer for an administrator.
pub fn is_administrator() -> bool {
    run_tool("/usr/bin/id", &["-Gn".as_ref()], Duration::from_secs(10)).is_ok_and(|output| {
        output.status.success()
            && output
                .stdout
                .split_whitespace()
                .any(|group| group == "admin")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_app_that_the_dragged_one_replaces_has_this_way() {
        let stable = app_name(Identity::Stable);
        for (identity, other) in [(Identity::THIS_BUILD, false), (Identity::Stable, true)] {
            let offered = |target: PathBuf| {
                Image::new(target.clone(), MacVerifier::new(target), other).is_some()
            };
            let name = app_name(identity);
            let applications = Path::new("/Applications");
            assert!(offered(applications.join(&name)));
            for elsewhere in [
                applications.join("Utilities").join(&name),
                applications.join("Old").join(&stable),
                applications.join("My viewer.app"),
                Path::new("/Users/example/Applications").join(&name),
            ] {
                assert!(!offered(elsewhere.clone()), "{}", elsewhere.display());
            }
        }
    }
}
