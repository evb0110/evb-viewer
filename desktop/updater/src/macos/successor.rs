//! Puts `EVB Viewer.app` in place from EVB Viewer Next, and removes
//! `EVB Viewer Next.app` from EVB Viewer. Both move whole bundles in one step
//! on one volume, so an interruption leaves an app that works.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::bundle::{self, EXTRACTED_DIR};
use super::handoff::staging_beside;
use super::install::{LaunchServices, Launcher, bundle_idle, check_target};
use super::process::shipit_install_running;
use super::signature::MacVerifier;
use super::swap::{check_writable, classify, exchange, sync_dir, sync_exchange, write_durable};
use super::{Error, HELPER_EXECUTABLE, Reason, SCRATCH_DIR};
use crate::successor::{Native, NextApp, Place};
use crate::{Identity, PublisherPolicy, PublisherVerifier, ReleaseTag, VerifiedStage};

const APPLICATIONS: &str = "/Applications";

fn app_name(identity: Identity) -> String {
    format!("{}.app", identity.product_name())
}

fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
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

pub(crate) fn remove_next(own: &Path, record: &Path) -> Result<NextApp, Error> {
    let name = app_name(Identity::Next);
    let mut left = NextApp::Gone;
    for dir in own.parent().into_iter().chain([Path::new(APPLICATIONS)]) {
        match remove_app(&dir.join(&name), Identity::Next.bundle_id(), record)? {
            NextApp::Gone => {}
            other => left = other,
        }
    }
    Ok(left)
}

/// The app that is being deleted. Written before it moves, so that it is known
/// again by more than its path.
#[derive(Serialize, Deserialize)]
struct Removal {
    aside: PathBuf,
    folder: Folder,
}

/// Which folder it is, under any name. The device is left out because its
/// number can change when the computer restarts.
#[derive(PartialEq, Serialize, Deserialize)]
struct Folder {
    inode: u64,
    created: SystemTime,
}

impl Folder {
    /// `None` only if nothing has this name.
    fn at(path: &Path) -> io::Result<Option<Self>> {
        match path.symlink_metadata() {
            Ok(metadata) => Ok(Some(Self {
                inode: metadata.ino(),
                created: metadata.created()?,
            })),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// Takes the app out of sight first, so that a cut never leaves half an app
/// under its name. `record` names it from before that until it is deleted, and
/// nothing else is ever deleted.
fn remove_app(app: &Path, bundle_id: &str, record: &Path) -> Result<NextApp, Error> {
    let failed = |error| Error::io("removing EVB Viewer Next", error);
    let hidden = format!(".{bundle_id}.removed-");
    finish_removal(record, &hidden).map_err(failed)?;
    let Some(folder) = Folder::at(app).map_err(failed)? else {
        return Ok(NextApp::Gone);
    };
    let is_dir = app.symlink_metadata().map_err(failed)?.is_dir();
    if !is_dir || bundle::info(app)?.identifier != bundle_id {
        return Ok(NextApp::Gone);
    }
    if !bundle_idle(app) {
        return Ok(NextApp::Later);
    }
    let parent = app.parent().expect("the app has a folder");
    let aside = (0u32..)
        .map(|number| parent.join(format!("{hidden}{number}")))
        .find(|path| !exists(path))
        .expect("some name is free");
    let removal = Removal { aside, folder };
    write_record(record, &removal).map_err(failed)?;
    if let Err(error) = fs::rename(app, &removal.aside) {
        let _ = fs::remove_file(record);
        return Err(failed(error));
    }
    if Folder::at(&removal.aside).map_err(failed)?.as_ref() != Some(&removal.folder) {
        // Another app took its place in between, so that one goes back.
        fs::rename(&removal.aside, app).map_err(failed)?;
        fs::remove_file(record).map_err(failed)?;
        return Ok(NextApp::Later);
    }
    sync_dir(parent).map_err(failed)?;
    finish_removal(record, &hidden).map_err(failed)?;
    Ok(NextApp::Gone)
}

fn write_record(record: &Path, removal: &Removal) -> io::Result<()> {
    if let Some(dir) = record.parent() {
        fs::create_dir_all(dir)?;
    }
    write_durable(record, &serde_json::to_vec(removal)?)
}

/// Deletes the app that `record` names, if the folder there is still that app.
/// Any other folder stays. So does the record if the folder cannot be looked at.
fn finish_removal(record: &Path, hidden: &str) -> io::Result<()> {
    let bytes = match fs::read(record) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if let Ok(Removal { aside, folder }) = serde_json::from_slice(&bytes) {
        let is_ours = aside.is_absolute()
            && aside
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix(hidden))
                .is_some_and(|number| number.parse::<u32>().is_ok());
        if is_ours && Folder::at(&aside)? == Some(folder) {
            fs::remove_dir_all(&aside)?;
        }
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

    /// Of the apps that a test starts. If macOS objects to one, it shows a window
    /// to whoever uses this computer, so it must not look like EVB Viewer.
    const STARTED_ID: &str = "com.evb.viewer.updater-fixture";
    const STAYS: &str = "EVB_TEST_STAYS";

    /// Not a test: what an app started by [`Running`] does.
    #[test]
    #[ignore = "started by other tests"]
    fn stays_until_it_is_ended() {
        if std::env::var_os(STAYS).is_some() {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    /// An app that runs, signed, since macOS calls an unsigned one damaged.
    struct Running(std::process::Child);

    impl Running {
        fn start(path: &Path, mark: &str) -> Self {
            use std::process::{Command, Stdio};
            app(path, STARTED_ID, mark);
            let executable = path.join("Contents/MacOS/app");
            fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
            for args in [
                &["--force", "--sign", "-"][..],
                &["--verify", "--deep", "--strict"],
            ] {
                let signed = Command::new("/usr/bin/codesign")
                    .args(args)
                    .arg(path)
                    .output()
                    .unwrap();
                assert!(signed.status.success(), "{args:?}: {signed:?}");
            }
            let child = Command::new(&executable)
                .args(["--ignored", "--exact"])
                .arg(
                    concat!(module_path!(), "::stays_until_it_is_ended")
                        .split_once("::")
                        .unwrap()
                        .1,
                )
                .env(STAYS, "1")
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            Self(child)
        }

        fn stays(&mut self) -> bool {
            self.0.try_wait().unwrap().is_none()
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn an_app_that_runs_is_not_exchanged() {
        let case = case();
        let target = case.apps.join("Started by a test.app");
        let mut running = Running::start(&target, "electron");
        let refused = put_in_place(&case.staged, &target, &case.staging, STARTED_ID);
        assert!(running.stays());
        assert_eq!(refused.unwrap_err().reason, Reason::AppStillRunning);
        assert_eq!(mark(&target), "electron");
    }

    #[test]
    fn a_next_that_runs_is_still_there() {
        let case = case();
        let next = case.apps.join("Started by a test.app");
        let mut running = Running::start(&next, "next");
        let gone = remove_app(&next, STARTED_ID, &case.record());
        assert!(running.stays());
        assert_eq!(gone.unwrap(), NextApp::Later);
        assert_eq!(mark(&next), "next");
    }

    #[test]
    fn next_is_removed_only_under_its_own_identifier() {
        let case = case();
        let next = case.apps.join("EVB Viewer Next.app");
        app(&next, "org.example.other", "other");
        assert_eq!(
            remove_app(&next, Identity::Next.bundle_id(), &case.record()).unwrap(),
            NextApp::Gone
        );
        assert_eq!(mark(&next), "other");
        fs::remove_dir_all(&next).unwrap();
        app(&next, "com.evb.viewer.next", "next");
        assert_eq!(
            remove_app(&next, Identity::Next.bundle_id(), &case.record()).unwrap(),
            NextApp::Gone
        );
        assert_eq!(fs::read_dir(&case.apps).unwrap().count(), 0);
        assert_eq!(
            remove_app(&next, Identity::Next.bundle_id(), &case.record()).unwrap(),
            NextApp::Gone
        );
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
        assert_eq!(
            remove_app(&next, Identity::Next.bundle_id(), &case.record()).unwrap(),
            NextApp::Gone
        );
        assert!(!exists(&next) && !exists(&hidden("-1")) && !case.record().exists());

        // A cut after the app moved aside, with half of it deleted.
        fs::create_dir_all(hidden("-1").join("Contents")).unwrap();
        write_record(&case.record(), &removal(&hidden("-1"), &hidden("-1"))).unwrap();
        assert_eq!(
            remove_app(&next, Identity::Next.bundle_id(), &case.record()).unwrap(),
            NextApp::Gone
        );
        assert!(!exists(&hidden("-1")) && !case.record().exists());

        // A record that does not name an app we hid.
        for path in [case.apps.clone(), hidden(""), hidden("-"), hidden("-mine")] {
            app(&next, "com.evb.viewer.next", "next");
            write_record(&case.record(), &removal(&path, &case.apps)).unwrap();
            assert_eq!(
                remove_app(&next, Identity::Next.bundle_id(), &case.record()).unwrap(),
                NextApp::Gone
            );
            assert!(!exists(&next) && !case.record().exists());
        }
        for end in ["", "-0", "-mine"] {
            assert_eq!(mark(&hidden(end)), "other");
        }
    }

    fn removal(aside: &Path, folder: &Path) -> Removal {
        Removal {
            aside: aside.to_owned(),
            folder: Folder::at(folder).unwrap().unwrap(),
        }
    }

    #[test]
    fn another_folder_at_the_recorded_path_stays() {
        let case = case();
        let next = case.apps.join("EVB Viewer Next.app");
        let aside = case.apps.join(".com.evb.viewer.next.removed-0");
        // The app was gone, and something else has its name now. The first
        // folder still exists, so the second cannot have its number.
        app(&next, "com.evb.viewer.next", "next");
        write_record(&case.record(), &removal(&aside, &next)).unwrap();
        app(&aside, "com.evb.viewer.next", "mine");
        finish_removal(&case.record(), ".com.evb.viewer.next.removed-").unwrap();
        assert_eq!(mark(&aside), "mine");
        assert_eq!(mark(&next), "next");
        assert!(!case.record().exists());

        // A record that says less than that names nothing.
        for bytes in [aside.as_os_str().as_encoded_bytes(), b"", b"{\"aside\":"] {
            fs::write(case.record(), bytes).unwrap();
            finish_removal(&case.record(), ".com.evb.viewer.next.removed-").unwrap();
            assert_eq!(mark(&aside), "mine");
            assert!(!case.record().exists());
        }
    }

    #[test]
    fn a_folder_that_cannot_be_looked_at_is_neither_deleted_nor_forgotten() {
        use std::os::unix::fs::PermissionsExt;
        let case = case();
        let closed = case.apps.join("closed");
        let aside = closed.join(".com.evb.viewer.next.removed-0");
        app(&aside, "com.evb.viewer.next", "next");
        write_record(&case.record(), &removal(&aside, &aside)).unwrap();
        let next = closed.join("EVB Viewer Next.app");
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
        let refused = remove_app(&next, Identity::Next.bundle_id(), &case.record());
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(refused.is_err());
        assert_eq!(mark(&aside), "next");
        assert_eq!(
            remove_app(&next, Identity::Next.bundle_id(), &case.record()).unwrap(),
            NextApp::Gone
        );
        assert!(!exists(&aside) && !case.record().exists());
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
