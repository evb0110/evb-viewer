//! Puts `EVB Viewer.app` in place from EVB Viewer Next, and removes
//! `EVB Viewer Next.app` from EVB Viewer. Both move whole bundles in one step
//! on one volume, so an interruption leaves an app that works. An EVB Viewer
//! that is replaced goes through the same helper as in any update, which keeps
//! it until the new one has drawn a page.

use std::ffi::{CStr, OsStr, c_void};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use super::bundle::{self, EXTRACTED_DIR};
use super::handoff::{
    HandoffChannel, HandoffManifest, HelperHandle, MOVE_FLAG, place_helper, spawn_with,
    staging_beside, staging_name,
};
use super::image::Image;
use super::install::{
    LaunchServices, Launcher, Recovery, Room, bundle_idle, check_target, obstacle, own_policy,
    recover_move,
};
use super::journal::{Journal, Phase};
use super::own_copy::own_copy;
use super::process::shipit_install_running;
use super::signature::MacVerifier;
use super::swap::{check_writable, classify, exchange, rename_new, sync_dir, sync_exchange};
use super::{Error, HANDOFF_SCHEMA, HELPER_EXECUTABLE, Reason, SCRATCH_DIR};
use crate::successor::{Native, NextApp, NextInstallation, Open, Place};
use crate::{
    Blocked, Identity, Problem, PublisherPolicy, PublisherVerifier, ReleaseTag, Updater,
    VerifiedStage,
};

pub(super) const APPLICATIONS: &str = "/Applications";
/// How long the helper may take from the go-ahead to the start of the new app.
/// It checks both bundles before the exchange and the new one after it.
const EXCHANGE: Duration = Duration::from_secs(5 * 60);

pub(super) fn app_name(identity: Identity) -> String {
    format!("{}.app", identity.product_name())
}

pub(super) fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// `app`, if it is the native EVB Viewer.
fn native_at(app: &Path) -> Option<Native> {
    let helper = app.join("Contents/MacOS").join(HELPER_EXECUTABLE);
    if !helper.is_file() {
        return None;
    }
    let info = bundle::info(app).ok()?;
    (info.identifier == Identity::Stable.bundle_id()).then(|| Native {
        app: app.to_owned(),
        version: ReleaseTag::parse_version(&info.version),
    })
}

pub(crate) struct Successor {
    next: PathBuf,
    target: PathBuf,
    /// The EVB Viewer for all users, if the target is one only for this user.
    shared: Option<PathBuf>,
    /// The one of EVB Viewer itself, where it looks for an update to confirm.
    staging: PathBuf,
    verifier: MacVerifier,
}

impl Successor {
    /// An EVB Viewer beside Next, else one in Applications, else a new one
    /// beside Next. A newer one that this user has alone comes before it.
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
        let version = |app: &Path| native_at(app).and_then(|native| native.version);
        match own_copy(&target) {
            Some(own) if version(&own) > version(&target) => {
                Self::at(next.to_owned(), own, Some(target))
            }
            _ => Self::at(next.to_owned(), target, None),
        }
    }

    fn at(next: PathBuf, target: PathBuf, shared: Option<PathBuf>) -> Result<Self, Error> {
        let staging = staging_beside(&target, &staging_name(Identity::Stable))
            .map_err(|error| Error::io("finding a staging directory", error))?;
        Ok(Self {
            next,
            verifier: MacVerifier::new(target.clone()),
            target,
            shared,
            staging,
        })
    }

    /// The helper of Next does it, from its own check of the staged release to
    /// the exchange, and stays until the new app has drawn a page. Until it is
    /// told to go on it changes nothing, and it stops when it is dropped.
    fn replace(
        &self,
        stage: VerifiedStage,
        cohort: Option<&str>,
        proceed: &dyn Fn() -> bool,
        was_cancelled: &dyn Fn() -> bool,
    ) -> Result<Open, Error> {
        let manifest = HandoffManifest {
            schema: HANDOFF_SCHEMA,
            target: self.target.clone(),
            version: stage.tag().version().to_owned(),
            channel: HandoffChannel::Stable,
            cohort: cohort.map(str::to_owned),
            app: None,
        };
        let next = MacVerifier::new(self.next.clone());
        place_helper(&self.staging, &manifest, &next, &own_policy()?)?;
        // The helper takes the lock on the directory.
        drop(stage);
        let mut helper = spawn_with(&self.staging, MOVE_FLAG)?;
        if helper.wait_ready(&|| !was_cancelled())? != manifest.version {
            return Err(Error::new(
                Reason::Version,
                "the helper prepared a different release",
            ));
        }
        if !proceed() {
            let _ = helper.cancel();
            return Err(cancelled());
        }
        let staging = self.staging.clone();
        Ok(Box::new(move || {
            helper.commit()?;
            Ok(wait_for_launch(&staging, &mut helper)?)
        }))
    }
}

fn cancelled() -> Error {
    Error::new(Reason::Cancelled, "the move was cancelled")
}

/// Returns once the helper has started the new app. Then only that app can say
/// whether it runs.
fn wait_for_launch(dir: &Path, helper: &mut HelperHandle) -> Result<(), Error> {
    let start = Instant::now();
    loop {
        // Before the journal, so that the last word of a helper is not missed.
        let ended = helper.ended();
        if let Some(journal) = Journal::load(dir)? {
            match journal.phase {
                Phase::Launched | Phase::Installed => return Ok(()),
                Phase::RolledBack | Phase::NotApplied => {
                    return Err(Error::new(
                        journal.reason.unwrap_or(Reason::Interrupted),
                        journal.detail.unwrap_or_default(),
                    ));
                }
                _ => {}
            }
        }
        if ended || start.elapsed() >= EXCHANGE {
            return Err(Error::new(
                Reason::Interrupted,
                "the update helper did not finish",
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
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
        native_at(&self.target)
    }

    fn occupied(&self) -> Result<bool, String> {
        let apps: Vec<&Path> = [Some(&self.target), self.shared.as_ref()]
            .into_iter()
            .flatten()
            .map(PathBuf::as_path)
            .collect();
        occupied(&apps)
    }

    fn obstacle(&self) -> Option<Blocked> {
        obstacle(&self.target, &self.staging)
    }

    fn for_this_user(&self) -> Option<Arc<dyn Place>> {
        let own = own_copy(&self.target)?;
        let place = Self::at(self.next.clone(), own, Some(self.target.clone())).ok()?;
        Some(Arc::new(place))
    }

    fn folder(&self) -> Option<&Path> {
        self.target.parent()
    }

    fn with_administrator(&self) -> Option<Arc<dyn Place>> {
        let place = Image::new(self.target.clone(), self.verifier.clone(), true)?;
        Some(Arc::new(place))
    }

    fn recover(&self) -> Result<bool, String> {
        recover_move(&self.staging)
            .map(|recovery| matches!(recovery, Recovery::Idle | Recovery::Resolved(_)))
            .map_err(|error| error.to_string())
    }

    fn kept(&self) -> Result<Option<PathBuf>, String> {
        kept_app(&self.staging).map_err(|error| error.to_string())
    }

    fn install(
        &self,
        stage: VerifiedStage,
        cohort: Option<&str>,
        policy: &PublisherPolicy,
        proceed: &dyn Fn() -> bool,
        was_cancelled: &dyn Fn() -> bool,
    ) -> Result<Open, Blocked> {
        // What is there now decides, and only that folder may be replaced.
        let there = Folder::at(&self.target)
            .map_err(|error| Error::io("inspecting the installation", error))?;
        // The same version again is only a repair of an app that does not run.
        let repairs = self
            .native()
            .is_some_and(|native| native.version.as_ref() == Some(stage.tag()));
        if there.is_some() && !repairs {
            return Ok(self.replace(stage, cohort, proceed, was_cancelled)?);
        }
        // The recheck that sealed `stage` just extracted and verified this
        // bundle, and `stage` still holds the lock on the directory.
        let staging = stage.artifact_path().parent().ok_or("invalid stage")?;
        if !proceed() {
            return Err(cancelled().into());
        }
        if let Some(folder) = self.target.parent() {
            fs::create_dir_all(folder).map_err(|error| cannot_create(&self.target, &error))?;
        }
        bundle::single_app(&staging.join(SCRATCH_DIR).join(EXTRACTED_DIR)).and_then(|staged| {
            let id = Identity::Stable.bundle_id();
            put_in_place(&staged, &self.target, there.as_ref(), staging, id, &|app| {
                let trust = self.verifier.trust(policy)?;
                let info = self
                    .verifier
                    .verify_bundle(app, trust, &trust.app_requirement());
                info.map(drop)
            })
        })?;
        drop(stage);
        let _ = Updater::discard(&self.staging);
        let target = self.target.clone();
        Ok(Box::new(move || {
            start(&target).map_err(|reason| Blocked::new(Problem::DidNotStart, reason))
        }))
    }

    fn launch(&self, app: &Path) -> Result<(), String> {
        start(app)
    }
}

/// Whether an EVB Viewer that runs is in the way of replacing one of `apps`.
pub(super) fn occupied(apps: &[&Path]) -> Result<bool, String> {
    let there: Vec<_> = apps.iter().filter(|app| exists(app)).collect();
    if there.is_empty() {
        return Ok(false);
    }
    let installing =
        shipit_install_running(Identity::Stable.bundle_id()).map_err(|error| error.to_string())?;
    Ok(installing || !there.into_iter().all(|app| bundle_idle(app)))
}

fn start(app: &Path) -> Result<(), String> {
    LaunchServices
        .launch(app)
        .map_err(|error| error.to_string())
}

/// Moves `staged` to `target` if nothing was `there`. Otherwise exchanges it with
/// that `bundle_id` app, which is the same version and does not run, so it is not
/// kept. Anything else that has appeared at `target` since stays as it is. If the
/// app does not pass `check` in its place, `target` is again as it was.
fn put_in_place(
    staged: &Path,
    target: &Path,
    there: Option<&Folder>,
    staging: &Path,
    bundle_id: &str,
    check: &dyn Fn(&Path) -> Result<(), Error>,
) -> Result<(), Error> {
    let inspecting = |error| Error::io("inspecting the installation", error);
    let new = Folder::at(staged).map_err(inspecting)?;
    let new = new.ok_or_else(|| changed(staged))?;
    let Some(there) = there else {
        move_new(staged, target)?;
        return check(target).map_err(|error| {
            let aside = free_name(staging);
            if is_untouched(target, &new) && rename_new(target, &aside).is_ok() {
                give_back(&aside, target, &new, staged, error)
            } else {
                error
            }
        });
    };
    let (new_info, old_info) = (bundle::info(staged)?, bundle::info(target)?);
    if old_info.identifier != bundle_id {
        return Err(Error::new(
            Reason::Invalid,
            format!("{} is another application", target.display()),
        ));
    }
    if old_info.version != new_info.version {
        return Err(changed(target));
    }
    check_target(target, staging)?;
    if !bundle_idle(target) {
        return Err(Error::new(Reason::AppStillRunning, "EVB Viewer is running"));
    }
    if Folder::at(target).ok().flatten().as_ref() != Some(there) {
        return Err(changed(target));
    }
    // What comes out gets a name that no check empties, whatever happens next.
    let aside = free_name(staging);
    rename_new(staged, &aside)
        .and_then(|()| sync_dir(staging))
        .map_err(|error| Error::io("preparing the installation", error))?;
    if let Err(error) = exchange(&aside, target) {
        let _ = rename_new(&aside, staged);
        return Err(error);
    }
    // The system cannot check the folder in the same step.
    confirm_exchange(&aside, target, there, &new, staged)?;
    if let Err(error) = check(target) {
        if is_untouched(target, &new) && exchange(&aside, target).is_ok() {
            return Err(give_back(&aside, target, &new, staged, error));
        }
        return Err(kept_at(&aside, error));
    }
    // Only a new app that is checked and safely on the disk makes the broken one
    // a mere leftover.
    sync_exchange(&aside, target).map_err(|error| kept_at(&aside, error))?;
    delete(&aside, staged);
    Ok(())
}

/// Whether the app at `target` is still the one that was put there, and nobody
/// has started it.
fn is_untouched(target: &Path, new: &Folder) -> bool {
    Folder::at(target).ok().flatten().as_ref() == Some(new) && bundle_idle(target)
}

/// Deletes an app that nobody needs. First it goes back to `staged`, which the
/// next check empties, so that half of it is never taken for a kept app.
fn delete(aside: &Path, staged: &Path) {
    let gone = rename_new(aside, staged).map_or(aside, |()| staged);
    let _ = fs::remove_dir_all(gone);
}

fn cannot_create(target: &Path, error: &io::Error) -> Error {
    Error::new(
        classify(error),
        format!("cannot create {}: {error}", target.display()),
    )
}

fn changed(target: &Path) -> Error {
    Error::new(
        Reason::Version,
        format!("{} was changed in the meantime", target.display()),
    )
}

const KEPT_PREFIX: &str = "displaced";

fn free_name(staging: &Path) -> PathBuf {
    (0u32..)
        .map(|number| staging.join(format!("{KEPT_PREFIX}-{number}.app")))
        .find(|path| !exists(path))
        .expect("some name is free")
}

/// An app that came out of its place in a move that was cut, or that could not go
/// back. Nothing in the staging directory with such a name is ever emptied.
fn kept_app(staging: &Path) -> io::Result<Option<PathBuf>> {
    let entries = match fs::read_dir(staging) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(KEPT_PREFIX) {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

/// Checks that the folder `there` came out to `aside`. Anything else goes back.
fn confirm_exchange(
    aside: &Path,
    target: &Path,
    there: &Folder,
    new: &Folder,
    staged: &Path,
) -> Result<(), Error> {
    if Folder::at(aside).ok().flatten().as_ref() == Some(there) {
        return Ok(());
    }
    if exchange(aside, target).is_ok() {
        return Err(give_back(aside, target, new, staged, changed(target)));
    }
    if rename_new(aside, target).is_ok() {
        return Err(changed(target));
    }
    Err(kept_at(aside, changed(target)))
}

/// Ends with `error` after the `new` app was taken out of `target` to `aside`.
/// Another app that came out instead goes back, or stays there and is named.
fn give_back(aside: &Path, target: &Path, new: &Folder, staged: &Path, error: Error) -> Error {
    if Folder::at(aside).ok().flatten().as_ref() == Some(new) {
        // Until the way back is on the disk, a cut could undo it.
        if sync_exchange(aside, target).is_err() {
            return kept_at(aside, error);
        }
        let _ = rename_new(aside, staged);
        return error;
    }
    if rename_new(aside, target).is_ok() {
        return error;
    }
    kept_at(aside, error)
}

fn kept_at(aside: &Path, mut error: Error) -> Error {
    error.detail = format!("{}; it is kept at {}", error.detail, aside.display());
    error
}

/// Whether `staged`, on the volume of the staging directory, can move to
/// `target`, where nothing is yet. A missing folder is made by the installation.
pub(super) fn check_new(target: &Path, staged: &Path) -> Result<(), Error> {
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
    let folder = parent
        .ancestors()
        .find(|dir| dir.exists())
        .unwrap_or(parent);
    let there = fs::metadata(folder)
        .map_err(|error| Error::io("inspecting the installation", error))?
        .dev();
    if Room::of(staged)?.device != there {
        return Err(Error::new(
            Reason::CrossVolume,
            "the staging directory is on another volume",
        ));
    }
    check_writable(folder).map_err(|error| cannot_create(target, &error))
}

pub(super) fn move_new(staged: &Path, target: &Path) -> Result<(), Error> {
    check_new(target, staged)?;
    rename_new(staged, target).map_err(|error| cannot_create(target, &error))?;
    let parent = target.parent().expect("a checked target has a folder");
    sync_dir(parent).map_err(|error| Error::io("syncing the installation", error))
}

pub(crate) fn remove_next(
    own: &Path,
    record: &Path,
    source: &NextInstallation,
) -> Result<NextApp, Error> {
    let Some(home) = std::env::home_dir() else {
        return Ok(NextApp::Later);
    };
    remove_next_with(
        own,
        Path::new(APPLICATIONS),
        &home,
        record,
        registered_bundles(Identity::Next.bundle_id()),
        source,
        next_bundle_contents,
    )
}

fn next_bundle_contents(app: &Path) -> Result<(), NextApp> {
    let info = bundle::info(app).map_err(|_| NextApp::Later)?;
    if info.identifier != Identity::Next.bundle_id() {
        return Err(NextApp::Later);
    }
    if bundle::unsealed_file(app, &info.executable).map_err(|_| NextApp::Later)? {
        return Err(NextApp::Kept(app.to_owned()));
    }
    let verifier = MacVerifier::new(app.to_owned());
    let trust = own_policy()
        .and_then(|policy| verifier.trust(&policy.of_product(Identity::Next)))
        .map_err(|_| NextApp::Later)?;
    verifier
        .verify_bundle(app, trust, &trust.app_requirement())
        .map(|_| ())
        .map_err(|_| NextApp::Later)
}

fn aside_for_next(app: &Path) -> PathBuf {
    app.with_file_name(format!(".{}.removed-0", Identity::Next.bundle_id()))
}

pub(crate) fn removable_next_bundle(own: &Path) -> Option<PathBuf> {
    removable_next_bundle_in(
        own,
        Path::new(APPLICATIONS),
        &std::env::home_dir()?,
        registered_bundles(Identity::Next.bundle_id()).ok()?,
        Caller::Next(std::process::id()),
        next_bundle_contents,
    )
    .ok()
}

enum Caller<'a> {
    Next(u32),
    Stable(&'a NextInstallation),
}

fn remove_next_with(
    own: &Path,
    applications: &Path,
    home: &Path,
    record: &Path,
    registered: io::Result<Vec<PathBuf>>,
    source: &NextInstallation,
    verified: impl FnOnce(&Path) -> Result<(), NextApp>,
) -> Result<NextApp, Error> {
    let failed = |error| Error::io("looking for EVB Viewer Next", error);
    let private = home.join("Applications").join(app_name(Identity::Next));
    let user = super::swap::this_user();
    // A cut after rename may leave this exact folder out of sight. Never
    // follow any path from a record or resume deletion. Still name added files.
    let aside = aside_for_next(&private);
    if user != 0
        && source.path == private
        && record.symlink_metadata().is_ok_and(|meta| meta.is_file())
        && NextInstallation::folder_at(&aside).ok() == Some(source.folder)
        && aside.canonicalize().is_ok_and(|real| real == aside)
    {
        return Ok(next_bundle_contents(&aside).err().unwrap_or(NextApp::Later));
    }
    match removable_next_bundle_in(
        own,
        applications,
        home,
        registered.map_err(failed)?,
        Caller::Stable(source),
        verified,
    ) {
        Ok(_) => remove_app(source, record, bundle_idle),
        Err(kept) => Ok(kept),
    }
}

/// Only the normal private installation can belong unambiguously to this
/// user. Discover every other location before starting a removal. A shared
/// app, even a writable one, can still belong to somebody else's migration.
fn removable_next_bundle_in(
    own: &Path,
    applications: &Path,
    home: &Path,
    mut paths: Vec<PathBuf>,
    caller: Caller<'_>,
    verified: impl FnOnce(&Path) -> Result<(), NextApp>,
) -> Result<PathBuf, NextApp> {
    let failed = |_| NextApp::Later;
    let Some(sibling) = own.parent() else {
        return Err(NextApp::Later);
    };
    if own
        .components()
        .any(|part| part == Component::Normal("AppTranslocation".as_ref()))
    {
        return Err(NextApp::Later);
    }
    let name = app_name(Identity::Next);
    let bundle_id = Identity::Next.bundle_id();
    let user_apps = home.join("Applications");
    let private = user_apps.join(&name);

    paths.retain(|path| !is_next_scratch(path, home));
    paths.extend([
        sibling.join(&name),
        applications.join(&name),
        private.clone(),
    ]);
    let mut copies = std::collections::BTreeSet::new();
    for path in paths {
        let real = match path.canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(failed(error)),
        };
        // A symlink in a shared location can expose even a private target.
        if real == private && path != private {
            return Err(NextApp::Later);
        }
        if !copies.contains(&real)
            && bundle::info(&real).map_err(|_| NextApp::Later)?.identifier == bundle_id
        {
            copies.insert(real);
        }
    }
    let user = super::swap::this_user();
    if copies.is_empty() {
        return Err(NextApp::Gone);
    }
    let device = fs::metadata(home).map_err(failed)?.dev();
    if user == 0
        || copies.len() != 1
        || !copies.contains(&private)
        || fs::metadata(&user_apps).map_err(failed)?.dev() != device
        || fs::metadata(&private).map_err(failed)?.dev() != device
        || fs::metadata(&user_apps).map_err(failed)?.uid() != user
        || fs::metadata(&private).map_err(failed)?.uid() != user
    {
        return Err(NextApp::Later);
    }
    match caller {
        Caller::Next(_) if own != private => return Err(NextApp::Later),
        Caller::Stable(source)
            if source.path != private
                || NextInstallation::folder_at(&private).map_err(failed)? != source.folder =>
        {
            return Err(NextApp::Later);
        }
        _ => {}
    }
    verified(&private)?;
    if let Caller::Next(pid) = caller {
        // Include proxies and helpers. Even one more image in this bundle
        // belongs to another operation, regardless of the login session.
        let running = super::process::processes_inside(&private).map_err(failed)?;
        if !matches!(running.as_slice(), [(only, _)] if *only == pid) {
            return Err(NextApp::Later);
        }
    }
    Ok(private)
}

/// Throwaway extracted bundles inside Next's own verification scratch directory
/// are not installed copies. Kept/displaced or swap bundles still count.
fn is_next_scratch(path: &Path, home: &Path) -> bool {
    let scratch = home
        .join("Library/Caches")
        .join(staging_name(Identity::Next))
        .join(SCRATCH_DIR);
    matches!((path.canonicalize(), scratch.canonicalize()), (Ok(path), Ok(dir)) if path.starts_with(&dir))
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> *const c_void;
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
    fn CFURLGetFileSystemRepresentation(
        url: *const c_void,
        resolve_against_base: u8,
        buffer: *mut u8,
        max_buf_len: isize,
    ) -> u8;
    fn CFErrorGetCode(error: *const c_void) -> isize;
    fn CFRelease(cf: *const c_void);
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn LSCopyApplicationURLsForBundleIdentifier(
        bundle_identifier: *const c_void,
        out_error: *mut *const c_void,
    ) -> *const c_void;
}

struct CfRef(*const c_void);

impl Drop for CfRef {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was created or copied by CoreFoundation/LaunchServices.
            unsafe { CFRelease(self.0) };
        }
    }
}

/// Application bundles LaunchServices knows for `bundle_id`. Returns empty only
/// when LaunchServices reports that none is registered; any other error stays
/// an error so caches are kept when lookup fails.
fn registered_bundles(bundle_id: &str) -> io::Result<Vec<PathBuf>> {
    const UTF8: u32 = 0x0800_0100;
    const APPLICATION_NOT_FOUND: isize = -10814;
    let bytes = bundle_id.as_bytes();
    // SAFETY: `bytes` is valid UTF-8 of `bytes.len()` bytes; allocator null means default.
    let id = CfRef(unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
            UTF8,
            0,
        )
    });
    if id.0.is_null() {
        return Err(io::Error::other("creating CFString for bundle identifier"));
    }
    let mut raw_error = std::ptr::null();
    // SAFETY: `id.0` is a valid CFStringRef and `raw_error` is a writable pointer.
    let array = CfRef(unsafe { LSCopyApplicationURLsForBundleIdentifier(id.0, &mut raw_error) });
    let error = CfRef(raw_error);
    if array.0.is_null() {
        if !error.0.is_null() {
            // SAFETY: `error.0` is a valid CFErrorRef returned by LaunchServices.
            let code = unsafe { CFErrorGetCode(error.0) };
            if code == APPLICATION_NOT_FOUND {
                return Ok(Vec::new());
            }
            return Err(io::Error::other(format!(
                "LaunchServices lookup failed (error {code})"
            )));
        }
        return Err(io::Error::other("LaunchServices lookup failed"));
    }
    // SAFETY: `array.0` is a valid CFArrayRef of CFURLRefs.
    let count = unsafe { CFArrayGetCount(array.0) };
    let mut found = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
    for index in 0..count {
        // SAFETY: `index` is within `0..count`; returned CFURLRef is borrowed from `array`.
        let url = unsafe { CFArrayGetValueAtIndex(array.0, index) };
        if url.is_null() {
            return Err(io::Error::other("LaunchServices returned a null URL"));
        }
        let mut buffer = [0u8; 4096];
        // SAFETY: `url` is a valid CFURLRef and `buffer` holds `buffer.len()` writable bytes.
        let ok = unsafe {
            CFURLGetFileSystemRepresentation(url, 1, buffer.as_mut_ptr(), buffer.len() as isize)
        };
        if ok == 0 {
            return Err(io::Error::other(
                "LaunchServices returned an unreadable application path",
            ));
        }
        let path = CStr::from_bytes_until_nul(&buffer)
            .map_err(|_| io::Error::other("unterminated application path"))?;
        found.push(PathBuf::from(OsStr::from_bytes(path.to_bytes())));
    }
    Ok(found)
}

/// Which folder it is, under any name. The device is left out because its
/// number can change when the computer restarts.
#[derive(PartialEq, Serialize, Deserialize)]
pub(super) struct Folder {
    inode: u64,
    created: SystemTime,
}

impl Folder {
    /// `None` only if nothing has this name.
    pub(super) fn at(path: &Path) -> io::Result<Option<Self>> {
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

/// Never follow a hidden path from an earlier run. A cut can leave an
/// aside, but neither that aside nor a replacement becomes a new target.
fn remove_app(
    source: &NextInstallation,
    record: &Path,
    idle: impl Fn(&Path) -> bool,
) -> Result<NextApp, Error> {
    let failed = |error| Error::io("removing EVB Viewer Next", error);
    let app = &source.path;
    if NextInstallation::at(app).map_err(failed)? != *source || !idle(app) {
        return Ok(NextApp::Later);
    }
    let parent = app.parent().expect("the private app has a folder");
    let aside = aside_for_next(app);
    if exists(&aside) || !source.claim(record).map_err(failed)? {
        return Ok(NextApp::Later);
    }
    rename_new(app, &aside).map_err(failed)?;
    if !NextInstallation::at(&aside).is_ok_and(|moved| moved.tree == source.tree)
        || !idle(app)
        || !idle(&aside)
    {
        // An intervening start or replacement means hands off, even if
        // another copy has since taken the original name.
        rename_new(&aside, app).map_err(failed)?;
        return Ok(NextApp::Later);
    }
    sync_dir(parent).map_err(failed)?;
    fs::remove_dir_all(&aside).map_err(failed)?;
    Ok(NextApp::Gone)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(path: &Path, identifier: &str, mark: &str) {
        for dir in ["MacOS", "Resources"] {
            fs::create_dir_all(path.join("Contents").join(dir)).unwrap();
        }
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
        fs::write(path.join("Contents/Resources/mark"), mark).unwrap();
    }

    fn mark(path: &Path) -> String {
        fs::read_to_string(path.join("Contents/Resources/mark")).unwrap()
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

        fn put_in_place(&self, target: &Path) -> Result<(), Error> {
            self.put_and_check(target, &|_| Ok(()))
        }

        fn put_and_check(
            &self,
            target: &Path,
            check: &dyn Fn(&Path) -> Result<(), Error>,
        ) -> Result<(), Error> {
            let there = Folder::at(target).unwrap();
            let id = "com.evb.viewer";
            put_in_place(
                &self.staged,
                target,
                there.as_ref(),
                &self.staging,
                id,
                check,
            )
        }
    }

    fn case() -> Case {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        fs::create_dir_all(base.join("staging/profile")).unwrap();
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
    fn a_new_app_moves_in_and_a_broken_one_is_exchanged() {
        for broken in [false, true] {
            let case = case();
            let target = case.apps.join("EVB Viewer.app");
            if broken {
                app(&target, "com.evb.viewer", "broken");
            }
            case.put_in_place(&target).unwrap();
            assert_eq!(mark(&target), "native");
            assert!(!case.staged.exists());
            assert_eq!(kept_app(&case.staging).unwrap(), None);
        }
    }

    /// The user copies an EVB Viewer into Applications after the choice.
    #[test]
    fn an_app_that_appears_before_the_last_step_is_never_replaced() {
        for repairs in [false, true] {
            let case = case();
            let target = case.apps.join("EVB Viewer.app");
            if repairs {
                app(&target, "com.evb.viewer", "broken");
            }
            let there = Folder::at(&target).unwrap();
            assert_eq!(there.is_some(), repairs);
            // Kept, so that the new folder cannot get its number.
            let _ = fs::rename(&target, case.apps.join("Older.app"));
            app(&target, "com.evb.viewer", "copied");
            let refused = put_in_place(
                &case.staged,
                &target,
                there.as_ref(),
                &case.staging,
                "com.evb.viewer",
                &|_| Ok(()),
            );
            assert!(refused.is_err(), "{repairs}");
            assert_eq!(mark(&target), "copied");
            assert_eq!(mark(&case.staged), "native");
        }
    }

    /// It appeared between the last look and the exchange.
    #[test]
    fn another_app_that_came_out_goes_back() {
        for target_is_gone in [false, true] {
            let case = case();
            let target = case.apps.join("EVB Viewer.app");
            let older = case.apps.join("Older.app");
            app(&older, "com.evb.viewer", "broken");
            let there = Folder::at(&older).unwrap().unwrap();
            app(&target, "com.evb.viewer", "copied");
            let (aside, new) = exchanged(&case, &target);
            if target_is_gone {
                fs::remove_dir_all(&target).unwrap();
            }
            assert!(confirm_exchange(&aside, &target, &there, &new, &case.staged).is_err());
            assert_eq!(mark(&target), "copied");
            assert_eq!(case.staged.exists(), !target_is_gone);
            assert_eq!(kept_app(&case.staging).unwrap(), None);
        }
    }

    /// As [`put_in_place`] leaves it if it is cut right after the exchange.
    fn exchanged(case: &Case, target: &Path) -> (PathBuf, Folder) {
        let aside = free_name(&case.staging);
        let new = Folder::at(&case.staged).unwrap().unwrap();
        rename_new(&case.staged, &aside).unwrap();
        exchange(&aside, target).unwrap();
        (aside, new)
    }

    /// Its folder accepts no more changes, and an older kept app has a name too.
    #[test]
    fn an_app_that_cannot_go_back_is_kept_and_named_at_every_check() {
        use std::os::unix::fs::PermissionsExt;
        let case = case();
        let target = case.apps.join("EVB Viewer.app");
        let older = case.apps.join("Older.app");
        let kept_before = case.staging.join("displaced-0.app");
        app(&kept_before, "com.evb.viewer", "kept before");
        app(&older, "com.evb.viewer", "broken");
        let there = Folder::at(&older).unwrap().unwrap();
        app(&target, "com.evb.viewer", "copied");
        let (aside, new) = exchanged(&case, &target);
        let writable = |mode| {
            fs::set_permissions(&case.apps, fs::Permissions::from_mode(mode)).unwrap();
        };
        writable(0o500);
        let refused = confirm_exchange(&aside, &target, &there, &new, &case.staged);
        writable(0o700);
        let detail = refused.unwrap_err().detail;
        assert!(detail.contains(&*aside.to_string_lossy()), "{detail}");
        Updater::discard(&case.staging).unwrap();
        assert_eq!(mark(&aside), "copied");
        assert_eq!(mark(&kept_before), "kept before");
    }

    /// Nobody was told, because the computer went off. The next check does it.
    #[test]
    fn an_app_that_a_cut_left_aside_is_named_at_the_next_check() {
        let case = case();
        let target = case.apps.join("EVB Viewer.app");
        app(&target, "com.evb.viewer", "copied");
        let place = Successor {
            next: case.apps.join("EVB Viewer Next.app"),
            target: target.clone(),
            shared: None,
            staging: case.staging.clone(),
            verifier: MacVerifier::new(target.clone()),
        };
        assert_eq!(place.kept(), Ok(None));
        let (aside, _) = exchanged(&case, &target);
        for _ in 0..2 {
            assert_eq!(place.recover(), Ok(true));
            assert_eq!(place.kept(), Ok(Some(aside.clone())));
            Updater::discard(&case.staging).unwrap();
            assert_eq!(mark(&aside), "copied");
        }
        fs::remove_dir_all(&aside).unwrap();
        assert_eq!(place.kept(), Ok(None));
    }

    #[test]
    fn an_app_that_is_refused_in_its_place_leaves_the_folder_as_it_was() {
        for broken in [false, true] {
            let case = case();
            let target = case.apps.join("EVB Viewer.app");
            if broken {
                app(&target, "com.evb.viewer", "broken");
            }
            let refused = case.put_and_check(&target, &|placed| {
                assert_eq!((placed, &*mark(placed)), (&*target, "native"));
                Err(Error::new(Reason::Untrusted, "Gatekeeper refused it"))
            });
            let error = refused.unwrap_err();
            assert_eq!(error.reason, Reason::Untrusted);
            assert_eq!(error.detail, "Gatekeeper refused it");
            assert_eq!(exists(&target), broken);
            if broken {
                assert_eq!(mark(&target), "broken");
            }
            assert_eq!(kept_app(&case.staging).unwrap(), None);
        }
    }

    /// The user puts another app there while the new one is checked.
    #[test]
    fn a_refusal_never_moves_an_app_that_came_later() {
        for broken in [false, true] {
            let case = case();
            let target = case.apps.join("EVB Viewer.app");
            if broken {
                app(&target, "com.evb.viewer", "broken");
            }
            let refused = case.put_and_check(&target, &|_| {
                fs::rename(&target, case.apps.join("Moved.app")).unwrap();
                app(&target, "com.evb.viewer", "copied");
                Err(Error::new(Reason::Untrusted, "Gatekeeper refused it"))
            });
            assert!(refused.is_err());
            assert_eq!(mark(&target), "copied");
            let kept = kept_app(&case.staging).unwrap();
            assert_eq!(
                kept.map(|kept| mark(&kept)),
                broken.then(|| "broken".into())
            );
        }
    }

    /// The check refuses the new app and the way back fails, or the new app is
    /// fine but nobody knows whether the exchange is on the disk.
    #[test]
    fn the_old_app_stays_until_the_new_one_is_checked_and_on_the_disk() {
        use std::os::unix::fs::PermissionsExt;
        for (mode, refused) in [(0o500, true), (0o300, false)] {
            let case = case();
            let target = case.apps.join("EVB Viewer.app");
            app(&target, "com.evb.viewer", "broken");
            let allow = |mode| {
                fs::set_permissions(&case.apps, fs::Permissions::from_mode(mode)).unwrap();
            };
            let result = case.put_and_check(&target, &|_| {
                allow(mode);
                if refused {
                    return Err(Error::new(Reason::Untrusted, "Gatekeeper refused it"));
                }
                Ok(())
            });
            allow(0o700);
            let kept = kept_app(&case.staging)
                .unwrap()
                .expect("the old app is kept");
            assert_eq!((&*mark(&kept), &*mark(&target)), ("broken", "native"));
            let detail = result.unwrap_err().detail;
            assert!(detail.contains(&*kept.to_string_lossy()), "{detail}");
            Updater::discard(&case.staging).unwrap();
            assert_eq!(mark(&kept), "broken");
        }
    }

    /// The same folder can get another version, for one from a copy over it.
    #[test]
    fn a_repair_never_replaces_another_version() {
        let case = case();
        let target = case.apps.join("EVB Viewer.app");
        app(&target, "com.evb.viewer", "newer");
        let plist = target.join("Contents/Info.plist");
        let newer = fs::read_to_string(&plist).unwrap();
        fs::write(&plist, newer.replace("0.1.700", "0.1.701")).unwrap();
        assert!(case.put_in_place(&target).is_err());
        assert_eq!(mark(&target), "newer");
        assert_eq!(mark(&case.staged), "native");
    }

    #[test]
    fn another_app_with_the_name_is_left_alone() {
        let case = case();
        let target = case.apps.join("EVB Viewer.app");
        app(&target, "org.example.other", "other");
        assert!(case.put_in_place(&target).is_err());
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
        let there = Folder::at(&target).unwrap();
        let refused = put_in_place(
            &case.staged,
            &target,
            there.as_ref(),
            &case.staging,
            STARTED_ID,
            &|_| Ok(()),
        );
        assert!(running.stays());
        assert_eq!(refused.unwrap_err().reason, Reason::AppStillRunning);
        assert_eq!(mark(&target), "electron");
    }

    #[test]
    fn a_next_that_runs_is_still_there() {
        let case = case();
        let next = case.apps.join("Started by a test.app");
        let mut running = Running::start(&next, "next");
        let source = NextInstallation::at(&next).unwrap();
        let gone = remove_app(&source, &case.record(), bundle_idle);
        assert!(running.stays());
        assert_eq!(gone.unwrap(), NextApp::Later);
        assert_eq!(mark(&next), "next");
    }

    #[test]
    fn a_reinstall_or_edit_does_not_inherit_the_old_handover() {
        let case = case();
        let next = case.apps.join(app_name(Identity::Next));
        let id = Identity::Next.bundle_id();
        app(&next, id, "old");
        let source = NextInstallation::at(&next).unwrap();
        let retire = || remove_app(&source, &case.record(), bundle_idle).unwrap();
        fs::write(next.join("Contents/Resources/mark"), "new").unwrap();
        assert_eq!(retire(), NextApp::Later);
        fs::write(next.join("Contents/Resources/mark"), "old").unwrap();
        fs::write(next.join("notes"), "mine").unwrap();
        assert_eq!(retire(), NextApp::Later);
        fs::rename(&next, case.apps.join("previous")).unwrap();
        app(&next, id, "old");
        for _ in 0..2 {
            assert_eq!(retire(), NextApp::Later);
            assert_eq!(mark(&next), "old");
        }
    }

    #[test]
    fn a_cut_never_replays_a_hidden_path_or_removes_its_replacement() {
        let case = case();
        let next = case.apps.join(app_name(Identity::Next));
        let aside = case.apps.join(".com.evb.viewer.next.removed-0");
        let id = Identity::Next.bundle_id();
        app(&next, id, "old");
        let source = NextInstallation::at(&next).unwrap();
        assert!(source.claim(&case.record()).unwrap());
        // Before rename, then after rename, with a fresh copy present.
        let retire = || remove_app(&source, &case.record(), bundle_idle).unwrap();
        assert_eq!(retire(), NextApp::Later);
        fs::rename(&next, &aside).unwrap();
        app(&next, id, "replacement");
        for _ in 0..2 {
            assert_eq!(retire(), NextApp::Later);
            assert_eq!(mark(&next), "replacement");
            assert_eq!(mark(&aside), "old");
        }
    }

    #[test]
    fn a_legacy_record_cannot_replay_a_move_outside_the_private_folder() {
        let case = case();
        let shared = case.apps.join(".com.evb.viewer.next.removed-1");
        let next = case.staged.with_file_name(app_name(Identity::Next));
        app(&shared, Identity::Next.bundle_id(), "shared");
        app(&next, Identity::Next.bundle_id(), "private");
        let source = NextInstallation::at(&next).unwrap();
        let legacy = serde_json::json!({"aside": shared, "folder": Folder::at(&shared).unwrap()});
        for marker in [legacy.to_string(), String::new(), "{cut".to_owned()] {
            fs::write(case.record(), &marker).unwrap();
            for _ in 0..2 {
                assert_eq!(
                    remove_app(&source, &case.record(), bundle_idle).unwrap(),
                    NextApp::Later
                );
                assert_eq!(mark(&shared), "shared");
                assert_eq!(mark(&next), "private");
                assert_eq!(fs::read_to_string(case.record()).unwrap(), marker);
            }
        }
    }

    #[test]
    fn a_late_start_restores_the_bundle_without_overwriting_another_copy() {
        for replacement in [false, true] {
            let case = case();
            let next = case.apps.join(app_name(Identity::Next));
            let aside = case.apps.join(".com.evb.viewer.next.removed-0");
            let id = Identity::Next.bundle_id();
            app(&next, id, "old");
            let source = NextInstallation::at(&next).unwrap();
            let result = remove_app(&source, &case.record(), |path| {
                if path == aside {
                    if replacement {
                        app(&next, id, "new");
                    }
                    return false;
                }
                true
            });
            if replacement {
                assert!(result.is_err());
                assert_eq!(mark(&next), "new");
                assert_eq!(mark(&aside), "old");
            } else {
                assert_eq!(result.unwrap(), NextApp::Later);
                assert_eq!(mark(&next), "old");
                assert!(!aside.exists());
            }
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

    #[test]
    fn next_is_removed_only_when_the_private_copy_is_the_only_one() {
        let case = case();
        let home = case.apps.parent().unwrap().join("home");
        let stable = home.join("Applications/EVB Viewer.app");
        let user = stable.with_file_name("EVB Viewer Next.app");
        let shared = case.apps.join("EVB Viewer Next.app");
        let other = home.join("Elsewhere/Renamed.app");
        let id = Identity::Next.bundle_id();
        app(&user, id, "private");
        let source = NextInstallation::at(&user).unwrap();
        let retire = |own: &Path, registered| {
            remove_next_with(
                own,
                &case.apps,
                &home,
                &case.record(),
                registered,
                &source,
                |_| Ok(()),
            )
        };
        app(&shared, id, "shared");
        assert_eq!(retire(&stable, Ok(vec![])).unwrap(), NextApp::Later);
        assert_eq!(mark(&user), "private");
        assert_eq!(mark(&shared), "shared");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::rename(&user, &other).unwrap();
        assert_eq!(retire(&stable, Ok(vec![])).unwrap(), NextApp::Later);
        assert_eq!(mark(&shared), "shared");
        fs::remove_dir_all(&shared).unwrap();

        fs::rename(&other, &user).unwrap();
        app(&other, id, "other");
        assert_eq!(
            retire(&stable, Ok(vec![other.clone()])).unwrap(),
            NextApp::Later
        );
        assert_eq!(mark(&other), "other");
        assert!(retire(&stable, Err(io::Error::other("lookup failed"))).is_err());
        let moved = home.join("AppTranslocation/EVB Viewer.app");
        assert_eq!(retire(&moved, Ok(vec![])).unwrap(), NextApp::Later);
        assert_eq!(mark(&user), "private");
        fs::remove_dir_all(&other).unwrap();

        std::os::unix::fs::symlink(&user, &shared).unwrap();
        assert_eq!(retire(&stable, Ok(vec![])).unwrap(), NextApp::Later);
        fs::remove_file(&shared).unwrap();
        // A plist alone is not a signed release.
        assert_eq!(
            remove_next_with(
                &stable,
                &case.apps,
                &home,
                &case.record(),
                Ok(vec![]),
                &source,
                next_bundle_contents
            )
            .unwrap(),
            NextApp::Later
        );
        assert_eq!(mark(&user), "private");

        // Duplicate registrations and stale paths do not imply a second copy.
        let aliases = vec![other, user.clone(), user.clone()];
        assert_eq!(retire(&stable, Ok(aliases)).unwrap(), NextApp::Gone);
        assert!(!user.exists());
        assert!(case.record().exists());
    }

    #[test]
    fn a_custom_sibling_or_registered_copy_defers_retirement_quietly() {
        let case = case();
        let home = case.apps.parent().unwrap().join("home");
        let other = home.join("External/EVB Viewer Next.app");
        let stable = other.with_file_name("EVB Viewer.app");
        let id = Identity::Next.bundle_id();
        app(&other, id, "custom");
        let source = NextInstallation::at(&other).unwrap();
        let retire = |own: &Path, paths| {
            remove_next_with(
                own,
                &case.apps,
                &home,
                &case.record(),
                Ok(paths),
                &source,
                |_| Ok(()),
            )
            .unwrap()
        };
        assert_eq!(retire(&stable, vec![]), NextApp::Later);
        let own = case.apps.join("EVB Viewer.app");
        assert_eq!(retire(&own, vec![other.clone()]), NextApp::Later);
        assert_eq!(mark(&other), "custom");
        let scratch = home
            .join("Library/Caches")
            .join(staging_name(Identity::Next))
            .join(SCRATCH_DIR)
            .join("bundle/EVB Viewer Next.app");
        app(&scratch, id, "scratch");
        fs::remove_dir_all(&other).unwrap();
        assert_eq!(retire(&own, vec![scratch]), NextApp::Gone);
    }

    #[test]
    fn farewell_excludes_only_its_own_process_in_the_sole_private_bundle() {
        let case = case();
        let home = case.apps.parent().unwrap().join("home");
        let next = home.join("Applications").join(app_name(Identity::Next));
        let shared = case.apps.join(app_name(Identity::Next));
        app(&next, Identity::Next.bundle_id(), "private");
        let mut caller = Running::start(&next.join("Contents/Helpers/Caller.app"), "caller");
        let pid = caller.0.id();
        let check =
            |own: &Path| {
                removable_next_bundle_in(own, &case.apps, &home, vec![], Caller::Next(pid), |_| {
                    Ok(())
                })
                .ok()
            };
        assert_eq!(check(&next), Some(next.clone()));
        assert_eq!(check(&case.staged), None);
        app(&shared, Identity::Next.bundle_id(), "shared");
        assert_eq!(check(&next), None);
        fs::remove_dir_all(&shared).unwrap();
        let mut second = Running::start(&next.join("Contents/Helpers/Other.app"), "other");
        assert_eq!(check(&next), None);
        assert!(second.stays());
        drop(second);
        assert_eq!(check(&next), Some(next.clone()));
        assert!(caller.stays());
        assert_eq!(mark(&next), "private");
    }

    #[test]
    fn a_shared_next_in_use_stays_even_when_this_user_owns_it() {
        let case = case();
        let home = case.apps.parent().unwrap().join("home");
        fs::create_dir(&home).unwrap();
        let shared = case.apps.join(app_name(Identity::Next));
        app(&shared, Identity::Next.bundle_id(), "shared");
        // The shared installation can serve a different login session.
        // Its eligibility must not depend on being able to see that process.
        let mut busy = Running::start(&shared.join("Contents/Helpers/Busy.app"), "other");
        let source = NextInstallation::at(&shared).unwrap();
        let retire = || {
            remove_next_with(
                &case.staged,
                &case.apps,
                &home,
                &case.record(),
                Ok(vec![]),
                &source,
                |_| panic!("must not reach deletion"),
            )
            .unwrap()
        };
        assert_eq!(retire(), NextApp::Later);
        assert!(busy.stays());
        drop(busy);
        assert_eq!(retire(), NextApp::Later);
        assert_eq!(mark(&shared), "shared");
    }

    #[test]
    fn added_files_are_named_before_removal_and_after_an_interrupted_move() {
        let case = case();
        let home = case.apps.parent().unwrap().join("home");
        let next = home.join("Applications").join(app_name(Identity::Next));
        let aside = aside_for_next(&next);
        app(&next, Identity::Next.bundle_id(), "private");
        let seal = next.join("Contents/_CodeSignature/CodeResources");
        fs::create_dir_all(seal.parent().unwrap()).unwrap();
        fs::write(&seal, r#"<plist version="1.0"><dict><key>files2</key><dict><key>Resources/mark</key><dict/></dict></dict></plist>"#).unwrap();
        assert!(!bundle::unsealed_file(&next, "app").unwrap());
        let source = NextInstallation::at(&next).unwrap();
        let retire = || {
            remove_next_with(
                &case.staged,
                &case.apps,
                &home,
                &case.record(),
                Ok(vec![]),
                &source,
                next_bundle_contents,
            )
            .unwrap()
        };
        let extra = "Contents/Resources/notes.txt";
        fs::write(next.join(extra), "mine").unwrap();
        assert_eq!(retire(), NextApp::Kept(next.clone()));
        assert_eq!(
            removable_next_bundle_in(
                &next,
                &case.apps,
                &home,
                vec![],
                Caller::Next(std::process::id()),
                next_bundle_contents
            ),
            Err(NextApp::Kept(next.clone()))
        );
        assert_eq!(fs::read_to_string(next.join(extra)).unwrap(), "mine");
        assert!(source.claim(&case.record()).unwrap());
        fs::rename(&next, &aside).unwrap();
        for _ in 0..2 {
            assert_eq!(retire(), NextApp::Kept(aside.clone()));
            assert_eq!(fs::read_to_string(aside.join(extra)).unwrap(), "mine");
        }
    }

    #[test]
    fn a_running_private_copy_never_causes_removal_of_the_idle_shared_copy() {
        let case = case();
        let home = case.apps.parent().unwrap().join("home");
        let own = home.join("Applications/EVB Viewer.app");
        let user = own.with_file_name("EVB Viewer Next.app");
        let shared = case.apps.join("EVB Viewer Next.app");
        app(&user, Identity::Next.bundle_id(), "private");
        let mut running = Running::start(&user.join("Contents/Helpers/Busy.app"), "running");
        assert!(!bundle_idle(&user));
        app(&shared, Identity::Next.bundle_id(), "shared");
        let result = remove_next_with(
            &own,
            &case.apps,
            &home,
            &case.record(),
            Ok(vec![]),
            &NextInstallation::at(&user).unwrap(),
            |_| Ok(()),
        );
        assert_eq!(result.unwrap(), NextApp::Later);
        assert!(running.stays());
        assert_eq!(mark(&user), "private");
        assert_eq!(mark(&shared), "shared");
    }
}
