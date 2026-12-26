//! The move from EVB Viewer Next to EVB Viewer. The last Next stages a native
//! EVB Viewer through [`crate::Updater::for_successor`], puts it in place
//! while it still runs itself and then starts it. EVB Viewer removes the Next
//! app later, once it holds all of Next's work.
//!
//! Neither side touches a profile here.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::{Blocked, PublisherPolicy, PublisherVerifier, ReleaseTag, VerifiedStage};

/// An installed EVB Viewer that is the native app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Native {
    pub app: PathBuf,
    /// Its registered version, if it is one of ours.
    pub version: Option<ReleaseTag>,
}

/// What an attempt to remove the EVB Viewer Next app came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NextApp {
    /// This user has no such app.
    Gone,
    /// Retirement must wait. Keep the staging folders and retry quietly.
    Later,
    /// This folder of the app also holds something that no release installed.
    /// All of it stays.
    Kept(PathBuf),
}

/// Starts the app that was installed. It only asks the system to: the answer
/// says nothing about whether the app runs. Dropped, nothing starts.
pub type Open = Box<dyn FnOnce() -> Result<(), Blocked> + Send>;

/// Where EVB Viewer belongs on this system.
pub trait Place: PublisherVerifier + Send + Sync {
    /// The staging directory, apart from the one of Next's own updates.
    fn staging(&self) -> &Path;
    fn native(&self) -> Option<Native>;
    /// Whether an EVB Viewer that runs is in the way.
    fn occupied(&self) -> Result<bool, String>;
    /// What stays in the way of [`Self::install`], known without a download.
    fn obstacle(&self) -> Option<Blocked>;
    /// The place that only this user has, where no rights are needed. `None` if
    /// this is it or the system has none.
    fn for_this_user(&self) -> Option<Arc<dyn Place>> {
        None
    }
    /// The folder of the EVB Viewer for everyone, if only its administrator can
    /// change it by hand. `None` where the system has another way.
    fn folder(&self) -> Option<&Path> {
        None
    }
    /// The way to change this place through an administrator, who does it by
    /// hand. No code of the app runs with their rights. `None` where that is
    /// not offered.
    fn with_administrator(&self) -> Option<Arc<dyn Place>> {
        None
    }
    /// Settles a move that was cut, with the previous EVB Viewer back if the new
    /// one never got as far as a page. `false` while that one may still get there.
    fn recover(&self) -> Result<bool, String> {
        Ok(true)
    }
    /// An app that was at this place and could not go back.
    fn kept(&self) -> Result<Option<PathBuf>, String> {
        Ok(None)
    }
    /// Installs the verified stage. Until this succeeds an EVB Viewer that was
    /// there before still works. `proceed` is asked once, just before the first
    /// step that cannot be taken back, and `false` ends the installation there.
    /// An installation without such a step does not ask.
    /// `cancelled` can be asked at any time and ends a long wait before that.
    /// Where the system lets us, the last such step is part of [`Open`] and the
    /// previous app is kept until the new one has drawn a page.
    fn install(
        &self,
        stage: VerifiedStage,
        cohort: Option<&str>,
        policy: &PublisherPolicy,
        proceed: &dyn Fn() -> bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Open, Blocked>;
    /// Only asks the system to start `app`. It says nothing about whether it runs.
    fn launch(&self, app: &Path) -> Result<(), String>;
}

/// What Next asks EVB Viewer's feed with: every release there is newer.
pub fn before_any() -> ReleaseTag {
    ReleaseTag::parse_tag("v0.0.0").expect("a valid tag")
}

/// The place for EVB Viewer, seen from the running EVB Viewer Next.
#[cfg(any(windows, target_os = "macos"))]
pub fn beside_next() -> Result<Arc<dyn Place>, String> {
    #[cfg(windows)]
    let place = crate::windows::successor::Successor::for_this_user()?;
    #[cfg(target_os = "macos")]
    let place = crate::macos::successor::Successor::beside(&own_bundle()?)
        .map_err(|error| error.to_string())?;
    Ok(Arc::new(place))
}

/// Only Next can supply this at handover. An import without it never
/// acquires authority over an installation found on a later start.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NextInstallation {
    pub(crate) path: PathBuf,
    pub(crate) tree: [u8; 32],
    #[cfg(target_os = "macos")]
    pub(crate) folder: (u64, u64, std::time::SystemTime),
}

impl NextInstallation {
    pub fn running() -> Option<Self> {
        #[cfg(any(windows, target_os = "macos"))]
        {
            if crate::Identity::THIS_BUILD != crate::Identity::Next {
                return None;
            }
            #[cfg(target_os = "macos")]
            let path = own_bundle().ok()?;
            #[cfg(windows)]
            let path = std::env::current_exe()
                .ok()?
                .canonicalize()
                .ok()?
                .parent()?
                .to_owned();
            Self::at(&path).ok()
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        None
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl NextInstallation {
    #[cfg(target_os = "macos")]
    pub(crate) fn folder_at(path: &Path) -> std::io::Result<(u64, u64, std::time::SystemTime)> {
        use std::os::unix::fs::MetadataExt;
        let meta = path.symlink_metadata()?;
        Ok((meta.dev(), meta.ino(), meta.created()?))
    }

    pub(crate) fn at(path: &Path) -> std::io::Result<Self> {
        use sha2::{Digest, Sha256};
        use std::{fs, io};
        // Include every name, persistent object identity and file digest.
        // A byte-for-byte reinstall and an in-place edit must both differ.
        let mut hash = Sha256::new();
        let mut paths = vec![path.to_owned()];
        while let Some(entry) = paths.pop() {
            let meta = entry.symlink_metadata()?;
            #[cfg(windows)]
            let file = {
                use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
                use std::os::windows::io::AsRawHandle;
                use windows_sys::Win32::Storage::FileSystem::{
                    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
                    FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
                };
                if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(io::Error::other("linked installation entry"));
                }
                let file = fs::File::options()
                    .read(true)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                    .open(&entry)?;
                let mut info = BY_HANDLE_FILE_INFORMATION::default();
                // SAFETY: the open handle and writable result live through this call.
                if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                hash.update(info.dwVolumeSerialNumber.to_le_bytes());
                hash.update(info.nFileIndexHigh.to_le_bytes());
                hash.update(info.nFileIndexLow.to_le_bytes());
                file
            };
            #[cfg(target_os = "macos")]
            {
                use std::os::unix::fs::MetadataExt;
                hash.update(meta.dev().to_le_bytes());
                hash.update(meta.ino().to_le_bytes());
                hash.update(meta.uid().to_le_bytes());
            }
            hash.update(
                meta.created()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(io::Error::other)?
                    .as_nanos()
                    .to_le_bytes(),
            );
            let relative = entry
                .strip_prefix(path)
                .expect("descendant")
                .as_os_str()
                .as_encoded_bytes();
            hash.update((relative.len() as u64).to_le_bytes());
            hash.update(relative);
            hash.update([u8::from(meta.is_dir())]);
            if meta.is_dir() {
                let mut children = fs::read_dir(&entry)?
                    .map(|child| child.map(|e| e.path()))
                    .collect::<io::Result<Vec<_>>>()?;
                children.sort();
                paths.extend(children);
            } else if meta.is_file() {
                #[cfg(target_os = "macos")]
                let file = fs::File::open(&entry)?;
                hash.update(crate::windows::fingerprint(&file)?);
            } else {
                return Err(io::Error::other("unexpected installation entry"));
            }
        }
        Ok(Self {
            path: path.to_owned(),
            tree: hash.finalize().into(),
            #[cfg(target_os = "macos")]
            folder: Self::folder_at(path)?,
        })
    }

    /// Never replay a request after a cut. Even an empty or legacy record
    /// means an old removal might still be in progress.
    pub(crate) fn claim(&self, record: &Path) -> std::io::Result<bool> {
        use std::io::{self, Write};
        let mut file = match std::fs::File::create_new(record) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
            Err(error) => return Err(error),
        };
        file.write_all(&serde_json::to_vec(self)?)?;
        crate::sync_file(&file)?;
        #[cfg(target_os = "macos")]
        crate::sync_file(&std::fs::File::open(
            record.parent().expect("migration directory"),
        )?)?;
        Ok(true)
    }
}

/// Retires only the recorded private copy. Its profile and update stages
/// have their own owners and are never part of a removal.
pub fn remove_next(record: &Path, source: &NextInstallation) -> Result<NextApp, String> {
    #[cfg(windows)]
    {
        crate::windows::successor::remove_next(record, source).map_err(|error| error.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::successor::remove_next(&own_bundle()?, record, source)
            .map_err(|error| error.to_string())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (record, source);
        Ok(NextApp::Later)
    }
}

/// Staging directories Next leaves in the user's caches.
pub const NEXT_CACHES: &[&str] = if cfg!(windows) {
    &["evb-viewer-next-updater", "evb-viewer-next-successor"]
} else {
    &[
        "com.evb.viewer.next.update",
        "com.evb.viewer.next.successor",
        "com.evb.viewer.next.image",
    ]
};

#[cfg(target_os = "macos")]
fn own_bundle() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| error.to_string())?;
    exe.parent()
        .filter(|dir| dir.ends_with("Contents/MacOS"))
        .and_then(|dir| dir.ancestors().nth(2))
        .filter(|bundle| bundle.extension().is_some_and(|ext| ext == "app"))
        .map(Path::to_owned)
        .ok_or_else(|| "not running in an application bundle".to_owned())
}

/// For Next's farewell window. Check off the UI thread before offering
/// removal and repeat immediately before moving the returned bundle to
/// Trash. A previous answer confers no authority. This never moves files.
#[cfg(target_os = "macos")]
pub fn removable_next_bundle() -> Option<PathBuf> {
    if crate::Identity::THIS_BUILD != crate::Identity::Next {
        return None;
    }
    crate::macos::successor::removable_next_bundle(&own_bundle().ok()?)
}
