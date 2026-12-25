//! Puts `EVB Viewer.app` in place from EVB Viewer Next, and removes
//! `EVB Viewer Next.app` from EVB Viewer. Both move whole bundles in one step
//! on one volume, so an interruption leaves an app that works.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use super::bundle::{self, EXTRACTED_DIR};
use super::handoff::staging_beside;
use super::install::{LaunchServices, Launcher, bundle_idle, check_target};
use super::process::shipit_install_running;
use super::signature::MacVerifier;
use super::swap::{check_writable, classify, exchange, sync_dir, sync_exchange};
use super::{Error, HELPER_EXECUTABLE, Reason, SCRATCH_DIR};
use crate::successor::{Native, Place};
use crate::{Identity, PublisherPolicy, PublisherVerifier, ReleaseTag, VerifiedStage};

const APPLICATIONS: &str = "/Applications";

fn app_name(identity: Identity) -> String {
    format!("{}.app", identity.product_name())
}

fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn is_product(app: &Path, identity: Identity) -> bool {
    bundle::info(app).is_ok_and(|info| info.identifier == identity.bundle_id())
}

pub(crate) struct Successor {
    target: PathBuf,
    staging: PathBuf,
    verifier: MacVerifier,
}

impl Successor {
    /// An EVB Viewer beside Next, else one in Applications, else a new one
    /// beside Next.
    pub(crate) fn beside(next: &Path) -> Result<Self, Error> {
        let parent = next
            .parent()
            .ok_or_else(|| Error::new(Reason::Invalid, "the app bundle has no parent"))?;
        let name = app_name(Identity::Stable);
        let sibling = parent.join(&name);
        let shared = Path::new(APPLICATIONS).join(&name);
        let target = if !exists(&sibling) && exists(&shared) {
            shared
        } else {
            sibling
        };
        let staging = staging_beside(
            &target,
            &format!("{}.successor", Identity::Next.bundle_id()),
        )
        .map_err(|error| Error::io("finding a staging directory", error))?;
        Ok(Self {
            verifier: MacVerifier::new(target.clone()),
            target,
            staging,
        })
    }
}

impl PublisherVerifier for Successor {
    fn verify(
        &self,
        artifact: &Path,
        scratch: &Path,
        policy: &PublisherPolicy,
    ) -> Result<String, String> {
        self.verifier.verify_new(artifact, scratch, policy)
    }
}

impl Place for Successor {
    fn staging(&self) -> &Path {
        &self.staging
    }

    fn native(&self) -> Option<Native> {
        let helper = self.target.join("Contents/MacOS").join(HELPER_EXECUTABLE);
        let info = bundle::info(&self.target).ok()?;
        (helper.is_file() && info.identifier == Identity::Stable.bundle_id()).then(|| Native {
            app: self.target.clone(),
            version: ReleaseTag::parse_version(&info.version),
        })
    }

    fn occupied(&self) -> Result<bool, String> {
        if !exists(&self.target) {
            return Ok(false);
        }
        let installing = shipit_install_running(Identity::Stable.bundle_id())
            .map_err(|error| error.to_string())?;
        Ok(installing || !bundle_idle(&self.target))
    }

    fn install(&self, stage: &VerifiedStage, _: &PublisherPolicy) -> Result<PathBuf, String> {
        // The recheck that sealed `stage` just extracted and verified this
        // bundle, and `stage` still holds the lock on the directory.
        let staging = stage.artifact_path().parent().ok_or("invalid stage")?;
        bundle::single_app(&staging.join(SCRATCH_DIR).join(EXTRACTED_DIR))
            .and_then(|staged| {
                put_in_place(&staged, &self.target, staging, Identity::Stable.bundle_id())
            })
            .map_err(|error| error.to_string())?;
        Ok(self.target.clone())
    }

    fn launch(&self, app: &Path) -> Result<(), String> {
        LaunchServices
            .launch(app)
            .map_err(|error| error.to_string())
    }
}

/// Moves `staged` to `target`, or exchanges it with the `bundle_id` app there.
fn put_in_place(
    staged: &Path,
    target: &Path,
    staging: &Path,
    bundle_id: &str,
) -> Result<(), Error> {
    if !exists(target) {
        return move_new(staged, target);
    }
    if bundle::info(target)?.identifier != bundle_id {
        return Err(Error::new(
            Reason::Invalid,
            format!("{} is another application", target.display()),
        ));
    }
    check_target(target, staging)?;
    if !bundle_idle(target) {
        return Err(Error::new(Reason::AppStillRunning, "EVB Viewer is running"));
    }
    exchange(staged, target)?;
    // The new app is in place now, and its predecessor is only a leftover.
    let synced = sync_exchange(staged, target);
    let _ = fs::remove_dir_all(staged);
    synced
}

fn move_new(staged: &Path, target: &Path) -> Result<(), Error> {
    let parent = target
        .parent()
        .ok_or_else(|| Error::new(Reason::Invalid, "the target has no parent"))?;
    if parent
        .components()
        .any(|component| component == Component::Normal("AppTranslocation".as_ref()))
    {
        return Err(Error::new(
            Reason::ReadOnly,
            "the app runs from a translocated copy; move it to Applications",
        ));
    }
    let device = |path: &Path| {
        fs::metadata(path)
            .map(|metadata| metadata.dev())
            .map_err(|error| Error::io("inspecting the installation", error))
    };
    if device(staged)? != device(parent)? {
        return Err(Error::new(
            Reason::CrossVolume,
            "the staging directory is on another volume",
        ));
    }
    let refused = |error: io::Error| {
        Error::new(
            classify(&error),
            format!("cannot create {}: {error}", target.display()),
        )
    };
    check_writable(parent).map_err(refused)?;
    fs::rename(staged, target).map_err(refused)?;
    sync_dir(parent).map_err(|error| Error::io("syncing the installation", error))
}

pub(crate) fn remove_next(own: &Path) -> Result<bool, Error> {
    let name = app_name(Identity::Next);
    let mut gone = true;
    for dir in own.parent().into_iter().chain([Path::new(APPLICATIONS)]) {
        gone &= remove_app(&dir.join(&name), Identity::Next)?;
    }
    Ok(gone)
}

/// Takes the app out of sight first, so that a cut never leaves half an app
/// under its name. Returns whether no such app is left there.
fn remove_app(app: &Path, identity: Identity) -> Result<bool, Error> {
    let Some(parent) = app.parent() else {
        return Ok(true);
    };
    let aside = parent.join(format!(".{}.removed", identity.bundle_id()));
    if exists(&aside) {
        fs::remove_dir_all(&aside).map_err(|error| Error::io("removing EVB Viewer Next", error))?;
    }
    let is_dir = app
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir());
    if !is_dir || !is_product(app, identity) {
        return Ok(true);
    }
    if !bundle_idle(app) {
        return Ok(false);
    }
    fs::rename(app, &aside)
        .and_then(|()| fs::remove_dir_all(&aside))
        .map_err(|error| Error::io("removing EVB Viewer Next", error))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(path: &Path, identifier: &str, mark: &str) {
        fs::create_dir_all(path.join("Contents/MacOS")).unwrap();
        fs::write(
            path.join("Contents/Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{identifier}</string>
<key>CFBundleExecutable</key><string>app</string>
<key>CFBundleShortVersionString</key><string>0.1.700</string>
</dict></plist>"#
            ),
        )
        .unwrap();
        fs::write(path.join("Contents/mark"), mark).unwrap();
    }

    fn mark(path: &Path) -> String {
        fs::read_to_string(path.join("Contents/mark")).unwrap()
    }

    struct Case {
        _root: tempfile::TempDir,
        apps: PathBuf,
        staging: PathBuf,
        staged: PathBuf,
    }

    fn case() -> Case {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let (apps, staging) = (base.join("Apps"), base.join("staging"));
        let staged = staging.join("scratch/bundle/EVB Viewer.app");
        fs::create_dir_all(&apps).unwrap();
        app(&staged, "com.evb.viewer", "native");
        Case {
            _root: root,
            apps,
            staging,
            staged,
        }
    }

    #[test]
    fn a_new_app_moves_in_and_an_older_one_is_exchanged() {
        for older in [false, true] {
            let case = case();
            let target = case.apps.join("EVB Viewer.app");
            if older {
                app(&target, "com.evb.viewer", "electron");
            }
            put_in_place(&case.staged, &target, &case.staging, "com.evb.viewer").unwrap();
            assert_eq!(mark(&target), "native");
            assert!(!case.staged.exists());
        }
    }

    #[test]
    fn another_app_with_the_name_is_left_alone() {
        let case = case();
        let target = case.apps.join("EVB Viewer.app");
        app(&target, "org.example.other", "other");
        assert!(put_in_place(&case.staged, &target, &case.staging, "com.evb.viewer").is_err());
        assert_eq!(mark(&target), "other");
        assert_eq!(mark(&case.staged), "native");
    }

    #[test]
    fn an_app_that_runs_is_not_exchanged() {
        let case = case();
        let target = case.apps.join("EVB Viewer.app");
        app(&target, "com.evb.viewer", "electron");
        let executable = target.join("Contents/MacOS/app");
        fs::copy("/bin/sleep", &executable).unwrap();
        let mut child = std::process::Command::new(&executable)
            .arg("30")
            .spawn()
            .unwrap();
        let refused = put_in_place(&case.staged, &target, &case.staging, "com.evb.viewer");
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(refused.unwrap_err().reason, Reason::AppStillRunning);
        assert_eq!(mark(&target), "electron");
    }

    #[test]
    fn a_next_that_runs_is_still_there() {
        let case = case();
        let next = case.apps.join("EVB Viewer Next.app");
        app(&next, "com.evb.viewer.next", "next");
        let executable = next.join("Contents/MacOS/app");
        fs::copy("/bin/sleep", &executable).unwrap();
        let mut child = std::process::Command::new(&executable)
            .arg("30")
            .spawn()
            .unwrap();
        let gone = remove_app(&next, Identity::Next);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!gone.unwrap());
        assert_eq!(mark(&next), "next");
    }

    #[test]
    fn next_is_removed_only_under_its_own_identifier() {
        let case = case();
        let next = case.apps.join("EVB Viewer Next.app");
        app(&next, "org.example.other", "other");
        assert!(remove_app(&next, Identity::Next).unwrap());
        assert_eq!(mark(&next), "other");
        fs::remove_dir_all(&next).unwrap();
        app(&next, "com.evb.viewer.next", "next");
        assert!(remove_app(&next, Identity::Next).unwrap());
        assert_eq!(fs::read_dir(&case.apps).unwrap().count(), 0);
        assert!(remove_app(&next, Identity::Next).unwrap());
    }

    #[test]
    fn an_app_beside_next_is_found_first() {
        let case = case();
        let next = case.apps.join("EVB Viewer Next.app");
        app(&next, "com.evb.viewer.next", "next");
        let target = case.apps.join("EVB Viewer.app");
        app(&target, "com.evb.viewer", "electron");
        let place = Successor::beside(&next).unwrap();
        assert_eq!(place.target, target);
        assert_eq!(place.native(), None);
        fs::write(target.join("Contents/MacOS").join(HELPER_EXECUTABLE), "").unwrap();
        let version = ReleaseTag::parse_version("0.1.700");
        assert_eq!(
            place.native(),
            Some(Native {
                app: target,
                version
            })
        );
    }
}
