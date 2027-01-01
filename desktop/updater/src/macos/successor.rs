//! Where the app belongs in a folder, and the EVB Viewer Next that may lie beside it.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::install::Room;
use super::swap::{check_writable, classify, rename_new, sync_dir};
use super::{Error, Reason, bundle};
use crate::Identity;

pub(super) const APPLICATIONS: &str = "/Applications";

pub(super) fn app_name(identity: Identity) -> String {
    format!("{}.app", identity.product_name())
}

pub(super) fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn cannot_create(target: &Path, error: &io::Error) -> Error {
    Error::new(
        classify(error),
        format!("cannot create {}: {error}", target.display()),
    )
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

/// Finder can reveal a known bundle. Never open or modify it.
pub fn next_bundle_in(folders: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    folders
        .into_iter()
        .map(|dir| dir.join(app_name(Identity::Next)))
        .find(|app| {
            app.is_absolute()
                && bundle::info(app).is_ok_and(|info| info.identifier == Identity::Next.bundle_id())
        })
}

/// The 0.2.0 record predates the rename. Only reveal the same directory at
/// its recorded hidden name, never a link or a replacement at that path.
pub fn hidden_next(record: &Path) -> Option<PathBuf> {
    #[derive(Deserialize)]
    struct Removal {
        aside: PathBuf,
        folder: Folder,
    }
    let Removal { aside, folder } = serde_json::from_slice(&fs::read(record).ok()?).ok()?;
    let prefix = format!(".{}.removed-", Identity::Next.bundle_id());
    aside
        .file_name()?
        .to_str()?
        .strip_prefix(&prefix)?
        .parse::<u32>()
        .ok()?;
    (aside.is_absolute()
        && aside.symlink_metadata().ok()?.is_dir()
        && Folder::at(&aside).ok()?? == folder)
        .then_some(aside)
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
