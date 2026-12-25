//! The copy in the Applications folder of the user, for whoever may not change
//! the app for all users. It is this same app at another place, so it takes the
//! update the usual way, with the journal and the way back, and later updates
//! need no rights at all.

use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::install::bundle_idle;
use super::signature::MacVerifier;
use super::successor::{Folder, exists, place_over};
use super::{Error, Reason, SCRATCH_DIR, bundle};
use crate::successor::Native;
use crate::{Identity, PublisherPolicy, ReleaseTag, Target};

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

/// The copy an update is about to replace. If the update does not go on, a copy
/// that was not there before goes again.
pub struct Placed {
    app: PathBuf,
    new: bool,
}

impl Placed {
    pub fn app(&self) -> &Path {
        &self.app
    }

    pub fn keep(mut self) {
        self.new = false;
    }
}

impl Drop for Placed {
    fn drop(&mut self) {
        if self.new && bundle_idle(&self.app) {
            let _ = fs::remove_dir_all(&self.app);
        }
    }
}

/// Copies the running app `bundle` to `target`. `staging` is on the volume of
/// `target`. The update helper checks the copy before it does anything with it.
pub fn place_copy(bundle: &Path, target: &Path, staging: &Path) -> Result<Placed, Error> {
    place(bundle, target, staging, Identity::THIS_BUILD.bundle_id())
}

pub(super) fn place(
    bundle: &Path,
    target: &Path,
    staging: &Path,
    id: &str,
) -> Result<Placed, Error> {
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
    let there = Folder::at(target).map_err(failed)?;
    place_over(&copy, target, there.as_ref(), staging, id)?;
    Ok(Placed {
        app: target.to_owned(),
        new: there.is_none(),
    })
}

/// Opens `app` once this process has ended, because both copies of the app
/// share one profile and only one of them can have it.
pub fn open_after_exit(app: &Path) -> io::Result<()> {
    Command::new("/bin/sh")
        .arg("-c")
        .arg("while kill -0 \"$1\"; do sleep 0.1; done; exec /usr/bin/open \"$2\"")
        .arg("sh")
        .arg(std::process::id().to_string())
        .arg(app)
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(drop)
}

#[cfg(test)]
mod tests {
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

        let placed = place(&shared, &target, &staging, "test.viewer").unwrap();
        assert_eq!(placed.app(), target);
        assert_eq!(mark().as_deref(), Some("running"));
        drop(placed);
        assert_eq!(mark(), None);

        place(&shared, &target, &staging, "test.viewer")
            .unwrap()
            .keep();
        fs::write(target.join("Contents/mark"), "older").unwrap();
        drop(place(&shared, &target, &staging, "test.viewer").unwrap());
        assert_eq!(mark().as_deref(), Some("running"));

        fs::remove_dir_all(&target).unwrap();
        app(&target, "test.other", "other");
        assert!(place(&shared, &target, &staging, "test.viewer").is_err());
        assert_eq!(mark().as_deref(), Some("other"));
    }
}
