//! Puts `EVB Viewer.app` in place from EVB Viewer Next, and removes
//! `EVB Viewer Next.app` from EVB Viewer. Both move whole bundles in one step
//! on one volume, so an interruption leaves an app that works.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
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

pub(crate) fn remove_next(own: &Path, record: &Path) -> Result<bool, Error> {
    let name = app_name(Identity::Next);
    let mut gone = true;
    for dir in own.parent().into_iter().chain([Path::new(APPLICATIONS)]) {
        gone &= remove_app(&dir.join(&name), Identity::Next, record)?;
    }
    Ok(gone)
}

/// Takes the app out of sight first, so that a cut never leaves half an app
/// under its name. `record` names it from before that until it is deleted, and
/// nothing else is ever deleted. Returns whether no such app is left there.
fn remove_app(app: &Path, identity: Identity, record: &Path) -> Result<bool, Error> {
    let failed = |error| Error::io("removing EVB Viewer Next", error);
    let hidden = format!(".{}.removed-", identity.bundle_id());
    finish_removal(record, &hidden).map_err(failed)?;
    let Some(parent) = app.parent() else {
        return Ok(true);
    };
    let is_dir = app
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir());
    if !is_dir || !is_product(app, identity) {
        return Ok(true);
    }
    if !bundle_idle(app) {
        return Ok(false);
    }
    let aside = (0u32..)
        .map(|number| parent.join(format!("{hidden}{number}")))
        .find(|path| !exists(path))
        .expect("some name is free");
    write_record(record, &aside).map_err(failed)?;
    if let Err(error) = fs::rename(app, &aside) {
        let _ = fs::remove_file(record);
        return Err(failed(error));
    }
    finish_removal(record, &hidden).map_err(failed)?;
    Ok(true)
}

fn write_record(record: &Path, aside: &Path) -> io::Result<()> {
    if let Some(dir) = record.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut file = fs::File::create(record)?;
    file.write_all(aside.as_os_str().as_bytes())?;
    file.sync_all()
}

/// Deletes the app that `record` names. A record that a cut left incomplete
/// was written before its app moved, so it names nothing.
fn finish_removal(record: &Path, hidden: &str) -> io::Result<()> {
    let aside = match fs::read(record) {
        Ok(bytes) => PathBuf::from(OsString::from_vec(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let is_ours = aside.is_absolute()
        && aside
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix(hidden))
            .is_some_and(|number| number.parse::<u32>().is_ok());
    if is_ours && exists(&aside) {
        fs::remove_dir_all(&aside)?;
    }
    fs::remove_file(record)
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

    impl Case {
        fn record(&self) -> PathBuf {
            self.staging.join("profile/next-app-removed")
        }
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
        let gone = remove_app(&next, Identity::Next, &case.record());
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
        assert!(remove_app(&next, Identity::Next, &case.record()).unwrap());
        assert_eq!(mark(&next), "other");
        fs::remove_dir_all(&next).unwrap();
        app(&next, "com.evb.viewer.next", "next");
        assert!(remove_app(&next, Identity::Next, &case.record()).unwrap());
        assert_eq!(fs::read_dir(&case.apps).unwrap().count(), 0);
        assert!(remove_app(&next, Identity::Next, &case.record()).unwrap());
    }

    #[test]
    fn only_a_folder_that_was_recorded_is_deleted() {
        let case = case();
        let next = case.apps.join("EVB Viewer Next.app");
        let hidden = |end: &str| case.apps.join(format!(".com.evb.viewer.next.removed{end}"));
        for end in ["", "-0", "-mine"] {
            app(&hidden(end), "org.example.other", "other");
        }
        app(&next, "com.evb.viewer.next", "next");
        assert!(remove_app(&next, Identity::Next, &case.record()).unwrap());
        assert!(!exists(&next) && !exists(&hidden("-1")) && !case.record().exists());

        // A cut after the app moved aside, with half of it deleted.
        fs::create_dir_all(hidden("-1").join("Contents")).unwrap();
        write_record(&case.record(), &hidden("-1")).unwrap();
        assert!(remove_app(&next, Identity::Next, &case.record()).unwrap());
        assert!(!exists(&hidden("-1")) && !case.record().exists());

        // A cut while the record was written, before the app moved.
        for torn in [case.apps.clone(), hidden(""), hidden("-"), hidden("-mine")] {
            app(&next, "com.evb.viewer.next", "next");
            write_record(&case.record(), &torn).unwrap();
            assert!(remove_app(&next, Identity::Next, &case.record()).unwrap());
            assert!(!exists(&next) && !case.record().exists());
        }
        for end in ["", "-0", "-mine"] {
            assert_eq!(mark(&hidden(end)), "other");
        }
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
