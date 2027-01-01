//! The disk image of a release, for whoever has an administrator at hand. The
//! app checks the image as it checks an update and opens it. The person drags
//! the app to Applications, and Finder asks for the administrator's name and
//! password. Nothing of ours runs with those rights.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::opening::{self, Item};
use super::process::run_tool;
use super::signature::MacVerifier;
use super::successor::{APPLICATIONS, app_name};
use super::{Error, install};
use crate::{
    Blocked, Identity, Problem, PublisherPolicy, PublisherVerifier, ReleaseTag, Updater,
    VerifiedStage,
};

/// The way through an administrator for the update of this app.
pub struct Image {
    staging: PathBuf,
    verifier: MacVerifier,
}

impl Image {
    /// For the app at `bundle`. `None` where dragging the app to Applications
    /// would not replace this one.
    pub fn of(bundle: &Path) -> Option<Self> {
        if bundle != Path::new(APPLICATIONS).join(app_name(Identity::THIS_BUILD)) {
            return None;
        }
        Some(Self {
            staging: staging()?,
            verifier: MacVerifier::new(bundle.to_owned()),
        })
    }

    pub fn staging(&self) -> &Path {
        &self.staging
    }

    /// Prepares the checked image, which opens when the result is called.
    pub fn open(&self, stage: VerifiedStage) -> Result<Open, Blocked> {
        quarantine(stage.artifact_path())?;
        let staging = self.staging.clone();
        // The stage keeps the image as it was checked until it is opened.
        Ok(Box::new(move || {
            opening::open(Item::Image(stage.artifact_path()), &staging)
                .map_err(|error| Blocked::new(Problem::NotOpened, error.to_string()))
        }))
    }
}

/// Asks the system to open the image. Dropped, nothing opens.
pub type Open = Box<dyn FnOnce() -> Result<(), Blocked> + Send>;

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
        self.verifier
            .installed_requirement()
            .and_then(|installed| verify(&self.verifier, artifact, policy, &installed))
            .map_err(|error| error.to_string())
    }
}

pub(super) fn verify(
    verifier: &MacVerifier,
    image: &Path,
    policy: &PublisherPolicy,
    installed: &str,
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
        let name = app_name(Identity::THIS_BUILD);
        let applications = Path::new("/Applications");
        assert!(Image::of(&applications.join(&name)).is_some());
        for elsewhere in [
            applications.join("Utilities").join(&name),
            applications.join("Old").join(&name),
            applications.join("My viewer.app"),
            Path::new("/Users/example/Applications").join(&name),
        ] {
            assert!(Image::of(&elsewhere).is_none(), "{}", elsewhere.display());
        }
    }
}
