//! The copy in the Applications folder of the user, for whoever may not change
//! the app for all users. It is this same app at another place, so it takes the
//! update the usual way, with the journal and the way back, and later updates
//! need no rights at all.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::handoff::staging_dir;
use super::install::{bundle_idle, is_left};
use super::journal::{Journal, SWAP_APP};
use super::opening::{self, Item};
use super::signature::MacVerifier;
use super::successor::{Folder, exists, move_new};
use super::swap::write_durable;
use super::{Error, Reason, SCRATCH_DIR, bundle};
use crate::successor::Native;
use crate::{PublisherPolicy, ReleaseTag, Target};

/// In the staging directory of the own copy: the folder that was opened there
/// and has not been usable since. The copy itself removes it.
const NOT_STARTED: &str = "not-started";

/// Where the copy of the app `bundle` belongs, unless it is that copy.
pub fn own_copy(bundle: &Path) -> Option<PathBuf> {
    own_copy_in(&std::env::home_dir()?, bundle)
}

fn own_copy_in(home: &Path, bundle: &Path) -> Option<PathBuf> {
    let applications = home.join("Applications");
    let copy = applications
        .canonicalize()
        .unwrap_or(applications)
        .join(bundle.file_name()?);
    (copy.is_absolute() && copy != bundle).then_some(copy)
}

/// The user's own copy, if it is newer than this build. An error means that it
/// is newer but does not pass the check that an update has to pass.
pub fn newer_copy(bundle: &Path) -> Result<Option<Native>, Error> {
    let (Some(copy), Some(running), Some(target)) = (
        own_copy(bundle).filter(|copy| exists(copy)),
        ReleaseTag::this_build(),
        Target::this_build(),
    ) else {
        return Ok(None);
    };
    let policy =
        PublisherPolicy::for_this_build(target).map_err(|refusal| Error::from_refusal(&refusal))?;
    newer_than(
        &running,
        &copy,
        &MacVerifier::new(bundle.to_owned()),
        &policy,
    )
}

fn newer_than(
    running: &ReleaseTag,
    copy: &Path,
    verifier: &MacVerifier,
    policy: &PublisherPolicy,
) -> Result<Option<Native>, Error> {
    let version = ReleaseTag::parse_version(&bundle::info(copy)?.version);
    if version.as_ref().is_none_or(|version| version <= running) {
        return Ok(None);
    }
    let requirement = verifier.installed_requirement()?;
    verifier.verify_bundle(copy, verifier.trust(policy)?, &requirement)?;
    Ok(Some(Native {
        app: copy.to_owned(),
        version,
    }))
}

/// A first copy that an update is about to replace. It goes again if the update
/// does not go on, but only once nothing in `staging` needs it any more: the
/// recovery of an exchange that is not settled looks for the app it names.
pub struct Placed {
    app: PathBuf,
    /// The user can put another app there while the update waits.
    folder: Option<Folder>,
    staging: PathBuf,
    kept: bool,
}

impl Placed {
    pub fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for Placed {
    fn drop(&mut self) {
        if !self.kept
            && settled(&self.staging).unwrap_or(false)
            && bundle_idle(&self.app)
            && Folder::at(&self.app).is_ok_and(|there| there == self.folder)
        {
            let _ = fs::remove_dir_all(&self.app);
        }
    }
}

/// Whether `staging` holds no exchange, or one that has ended and is cleaned up.
fn settled(staging: &Path) -> Result<bool, Error> {
    Ok(match Journal::load(staging)? {
        Some(journal) => journal.phase.is_terminal() && !is_left(&staging.join(SWAP_APP))?,
        None => true,
    })
}

/// Copies the running app `bundle` to `target`, on whose volume `staging` is.
/// Whatever is there already stays, and the update replaces it like any other
/// installation. The update helper checks the copy before it does anything with it.
pub fn place_copy(bundle: &Path, target: &Path, staging: &Path) -> Result<Option<Placed>, Error> {
    if exists(target) {
        return Ok(None);
    }
    let failed = |error| Error::io("preparing the app folder of the user", error);
    let folder = target
        .parent()
        .ok_or_else(|| Error::new(Reason::Invalid, "the target has no parent"))?;
    fs::create_dir_all(folder).map_err(failed)?;
    let scratch = staging.join(SCRATCH_DIR);
    fs::create_dir_all(&scratch).map_err(failed)?;
    let copy = scratch.join("own-copy.app");
    match fs::remove_dir_all(&copy) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(failed(error)),
        _ => {}
    }
    bundle::copy(bundle, &copy)?;
    // The move keeps it.
    let folder = Folder::at(&copy).map_err(failed)?;
    move_new(&copy, target)?;
    Ok(Some(Placed {
        app: target.to_owned(),
        folder,
        staging: staging.to_owned(),
        kept: false,
    }))
}

/// Opens the user's own copy `copy` once this process has ended, because both
/// copies share one profile and only one of them can have it. The running app
/// `bundle` opens again if that fails.
pub fn open_copy(copy: &Path, bundle: &Path, tag: &ReleaseTag) -> io::Result<()> {
    let staging = staging_dir(copy)?;
    fs::create_dir_all(&staging)?;
    let main = bundle::info(copy).map_err(|error| io::Error::other(error.to_string()))?;
    if main.version != tag.version() {
        return Err(io::Error::other("the installed version changed"));
    }
    expect_start(copy, &staging)?;
    let main = copy.join("Contents/MacOS").join(main.executable);
    let mark = staging.join(NOT_STARTED);
    let item = Item::App {
        app: copy,
        version: tag.version(),
        main: &main,
        otherwise: bundle,
        mark: &mark,
    };
    opening::open(item, &staging).inspect_err(|_| {
        let _ = fs::remove_file(&mark);
    })
}

fn expect_start(copy: &Path, staging: &Path) -> io::Result<()> {
    let folder = serde_json::to_vec(&Folder::at(copy)?)?;
    write_durable(&staging.join(NOT_STARTED), &folder)
}

/// Whether exactly this copy was opened by the app for all users and has not
/// been usable since. The copy itself then has to say that it is. It can still be
/// a good one: the computer can have been switched off before the start. An error
/// means that nobody knows, which is never the same as no.
pub fn start_is_awaited(copy: &Path, staging: &Path) -> Result<bool, Error> {
    let failed = |error| Error::io("looking for an awaited start", error);
    let mark = match fs::read(staging.join(NOT_STARTED)) {
        Ok(mark) => mark,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(failed(error)),
    };
    // It is written in one step, so anything else in it names no folder.
    let Ok(folder) = serde_json::from_slice::<Folder>(&mark) else {
        return Ok(false);
    };
    Ok(Folder::at(copy).map_err(failed)? == Some(folder))
}

/// Gives that word.
pub fn report_copy_started(copy: &Path, staging: &Path) -> Result<(), Error> {
    if !start_is_awaited(copy, staging)? {
        return Ok(());
    }
    match fs::remove_file(staging.join(NOT_STARTED)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(Error::io("confirming the start", error))
        }
        _ => Ok(()),
    }
}

/// Why the user's own copy did not open for the app `bundle`, told once.
pub fn copy_not_opened(bundle: &Path) -> Option<String> {
    opening::take_failure(&staging_dir(&own_copy(bundle)?).ok()?)
}

#[cfg(test)]
mod tests {
    use super::super::journal::Phase;
    use super::*;

    #[test]
    fn the_copy_has_the_name_of_the_app_and_is_never_the_app_itself() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let shared = Path::new("/Applications/EVB Viewer Next.app");
        let copy = home.join("Applications/EVB Viewer Next.app");
        for made in [false, true] {
            if made {
                fs::create_dir(home.join("Applications")).unwrap();
            }
            assert_eq!(own_copy_in(&home, shared).as_ref(), Some(&copy));
            assert_eq!(own_copy_in(&home, &copy), None);
        }
    }

    fn app(path: &Path, id: &str, mark: &str) {
        fs::create_dir_all(path.join("Contents")).unwrap();
        fs::write(path.join("Contents/mark"), mark).unwrap();
        fs::write(
            path.join("Contents/Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{id}</string>
<key>CFBundleExecutable</key><string>app</string>
<key>CFBundleShortVersionString</key><string>0.1.700</string>
</dict></plist>"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn a_copy_that_was_not_there_goes_again_unless_the_update_goes_on() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let (shared, staging) = (root.join("Shared/Viewer.app"), root.join("staging"));
        let target = root.join("home/Applications/Viewer.app");
        app(&shared, "test.viewer", "running");
        let mark = || fs::read_to_string(target.join("Contents/mark")).ok();

        let placed = place_copy(&shared, &target, &staging).unwrap();
        assert!(placed.is_some());
        assert_eq!(mark().as_deref(), Some("running"));
        drop(placed);
        assert_eq!(mark(), None);

        let placed = place_copy(&shared, &target, &staging).unwrap();
        placed.unwrap().keep();
        assert_eq!(mark().as_deref(), Some("running"));
    }

    #[test]
    fn an_app_that_took_the_place_of_the_new_copy_stays() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let target = root.join("home/Applications/Viewer.app");
        let shared = root.join("Shared/Viewer.app");
        app(&shared, "test.viewer", "running");
        let placed = place_copy(&shared, &target, &root.join("staging")).unwrap();
        assert!(placed.is_some());
        fs::remove_dir_all(&target).unwrap();
        app(&target, "test.viewer", "theirs");
        drop(placed);
        let mark = fs::read_to_string(target.join("Contents/mark")).unwrap();
        assert_eq!(mark, "theirs");
    }

    /// The computer was switched off before the start, or the start failed. Nothing
    /// here can tell which, so the running app never takes its place.
    #[test]
    fn a_copy_without_a_confirmed_start_stays_whatever_is_there() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let (shared, staging) = (root.join("Shared/Viewer.app"), root.join("staging"));
        let target = root.join("home/Applications/Viewer.app");
        app(&shared, "test.viewer", "running");
        app(&target, "test.viewer", "newer");
        fs::create_dir_all(&staging).unwrap();
        let mark = || fs::read_to_string(target.join("Contents/mark")).unwrap();
        assert!(!start_is_awaited(&target, &staging).unwrap());
        expect_start(&target, &staging).unwrap();
        assert!(start_is_awaited(&target, &staging).unwrap());
        drop(place_copy(&shared, &target, &staging).unwrap());
        assert_eq!(mark(), "newer");

        // One that the user has put there since was never opened.
        fs::remove_dir_all(&target).unwrap();
        app(&target, "test.viewer", "theirs");
        assert!(!start_is_awaited(&target, &staging).unwrap());
        drop(place_copy(&shared, &target, &staging).unwrap());
        report_copy_started(&target, &staging).unwrap();
        assert_eq!(mark(), "theirs");
    }

    /// The disk is full, so the helper can neither write down that it was
    /// cancelled nor clean up.
    #[test]
    fn a_new_copy_stays_while_an_exchange_names_it() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let (shared, staging) = (root.join("Shared/Viewer.app"), root.join("staging"));
        let target = root.join("home/Applications/Viewer.app");
        app(&shared, "test.viewer", "running");
        let swap = staging.join(SWAP_APP);
        for (phase, left, stays) in [
            (Phase::Verified, true, true),
            (Phase::Verified, false, true),
            (Phase::NotApplied, true, true),
            (Phase::NotApplied, false, false),
        ] {
            let placed = place_copy(&shared, &target, &staging).unwrap();
            assert!(placed.is_some());
            let mut journal = Journal::new(
                target.clone(),
                swap.clone(),
                "0.1.700".into(),
                "0.1.701".into(),
            );
            journal.phase = phase;
            journal.store(&staging).unwrap();
            if left {
                fs::create_dir_all(&swap).unwrap();
            }
            drop(placed);
            assert_eq!(target.exists(), stays, "{phase:?} {left}");
            let _ = fs::remove_dir_all(&swap);
            let _ = fs::remove_dir_all(&target);
        }
    }

    #[test]
    fn an_older_copy_stays_when_the_update_does_not_go_on() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let (shared, target) = (root.join("Shared/Viewer.app"), root.join("home/Viewer.app"));
        app(&shared, "test.viewer", "running");
        app(&target, "test.viewer", "older");
        drop(place_copy(&shared, &target, &root.join("staging")).unwrap());
        let mark = fs::read_to_string(target.join("Contents/mark")).unwrap();
        assert_eq!(mark, "older");
    }
}
