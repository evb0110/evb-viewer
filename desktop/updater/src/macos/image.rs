//! The disk image of a release, for whoever has an administrator at hand. The
//! app checks the image as it checks an update and opens it. The person drags
//! the app to Applications, and Finder asks for the administrator's name and
//! password. Nothing of ours runs with those rights.

use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::process::run_tool;
use super::signature::MacVerifier;
use super::successor::{APPLICATIONS, app_name, occupied};
use super::{Error, install};
use crate::successor::{Native, Open, Place};
use crate::{
    Blocked, Identity, Problem, PublisherPolicy, PublisherVerifier, ReleaseTag, Updater,
    VerifiedStage,
};

/// Beside the image, if it did not open.
const NOT_OPENED: &str = "not-opened";
/// How long macOS may take to check and mount the image, in seconds.
const PATIENCE: u32 = 60;

/// Waits for the end of `$1`, opens the image `$3` with `$2` and leaves in `$4`
/// what went wrong. `open` ends before macOS has mounted the image, so that is
/// looked for as well, for `$5` seconds.
const OPEN: &str = r#"rm -f "$4"
while kill -0 "$1"; do sleep 0.1; done
if failed=$("$2" "$3" 2>&1); then
  left=$5
  while [ "$left" -gt 0 ]; do
    if hdiutil info | grep -qF "${3##*/}"; then exit; fi
    left=$((left - 1))
    sleep 1
  done
  failed="macOS did not mount it"
fi
printf '%s: %s\n' "$3" "$failed" >"$4"
"#;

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
    caches.is_absolute().then(|| {
        // `successor::NEXT_CACHES` names it too.
        caches.join(format!("{}.image", Identity::THIS_BUILD.bundle_id()))
    })
}

/// Removes the image once `bundle` is no older than it. The person did the
/// installation, so nothing reports its end. Not while the app runs from the
/// open image itself. Tells once why an image that is still wanted did not open.
pub fn recover_image(bundle: &Path, running: &ReleaseTag) -> Option<String> {
    let staging = staging().filter(|staging| staging.exists())?;
    let from_image = install::obstacle(bundle, &staging)
        .is_some_and(|blocked| blocked.problem == Problem::Misplaced);
    let failed = take_failure(&staging);
    if from_image || Updater::discard_installed(&staging, running) == Ok(false) {
        return None;
    }
    failed
}

fn open(image: &Path, staging: &Path) -> io::Result<()> {
    let opener = Path::new("/usr/bin/open");
    open_after(std::process::id(), opener, image, staging, PATIENCE)
}

fn take_failure(staging: &Path) -> Option<String> {
    let path = staging.join(NOT_OPENED);
    let failed = fs::read(&path).ok()?;
    let _ = fs::remove_file(path);
    Some(String::from_utf8_lossy(&failed).trim().to_owned())
}

/// Opens `image` once the process `app` has ended, because Finder cannot replace
/// an app that runs. Nobody is left then to hear of a failure, so it is kept for
/// the next start.
fn open_after(
    app: u32,
    opener: &Path,
    image: &Path,
    staging: &Path,
    patience: u32,
) -> io::Result<()> {
    Command::new("/bin/sh")
        .args(["-c", OPEN, "sh", &app.to_string()])
        .args([opener, image, &staging.join(NOT_OPENED)])
        .arg(patience.to_string())
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(drop)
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

    /// Nothing here knows when the person is done.
    fn native(&self) -> Option<Native> {
        None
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
            open(stage.artifact_path(), &staging)
                .map_err(|error| Blocked::new(Problem::NotOpened, error.to_string()))
        }))
    }

    fn launch(&self, image: &Path) -> Result<(), String> {
        open(image, &self.staging).map_err(|error| error.to_string())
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
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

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

    /// Opens an image with a stand-in for `open` once an app has ended, and
    /// waits for what the next start is told.
    fn told(root: &Path, image: &Path, opener: &str) -> Option<String> {
        let staging = root.join("staging");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join(NOT_OPENED), "an older failure").unwrap();
        let path = root.join("opener");
        fs::write(
            &path,
            format!("#!/bin/sh\necho asked >>\"$0.log\"\n{opener}\n"),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        let log = root.join("opener.log");
        let _ = fs::remove_file(&log);

        let mut app = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        open_after(app.id(), &path, image, &staging, 3).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(!log.exists(), "it opens while the app still runs");
        app.kill().unwrap();
        app.wait().unwrap();

        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            if let Some(failed) = take_failure(&staging) {
                assert!(take_failure(&staging).is_none(), "it is told once");
                return Some(failed);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(log.exists());
        None
    }

    #[test]
    fn an_image_that_does_not_open_is_told_at_the_next_start() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let image = root.join(format!("EVB-Viewer-{}.dmg", now().as_nanos()));
        fs::write(&image, "not an image").unwrap();
        let failed = told(&root, &image, "echo 'no application knows it' >&2; exit 1").unwrap();
        assert!(failed.contains("no application knows it"), "{failed}");
        assert!(failed.contains(&*image.to_string_lossy()), "{failed}");
        // `open` is content once it has passed the image on.
        let failed = told(&root, &image, "exit 0").unwrap();
        assert!(failed.contains("did not mount"), "{failed}");
        assert!(image.exists());
    }

    #[test]
    fn an_image_that_opens_leaves_nothing_to_tell() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let content = root.join("content");
        fs::create_dir(&content).unwrap();
        fs::write(content.join("app"), "app").unwrap();
        let image = root.join(format!("EVB-Viewer-{}.dmg", now().as_nanos()));
        let made = Command::new("/usr/bin/hdiutil")
            .args(["create", "-quiet", "-format", "UDZO", "-volname", "Fixture"])
            .arg("-srcfolder")
            .args([&content, &image])
            .status();
        assert!(made.unwrap().success());
        let mount = root.join("mount");
        fs::create_dir(&mount).unwrap();
        let opener = format!(
            "exec /usr/bin/hdiutil attach -quiet -nobrowse -mountpoint '{}' \"$1\"",
            mount.display()
        );
        let failed = told(&root, &image, &opener);
        let _ = Command::new("/usr/bin/hdiutil")
            .args(["detach", "-quiet", "-force"])
            .arg(&mount)
            .status();
        assert_eq!(failed, None);
    }
}
