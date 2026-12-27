//! The installed document store is separate from the roaming settings
//! profile. Follow packages/node-runtime/appTempNamespace.ts exactly. The
//! profile comes from a live Instance, never a command-line argument.
pub(super) mod inspection;
pub(crate) mod left_out;
pub(super) mod lock;
pub(crate) mod next;
#[cfg(test)]
mod next_tests;
pub(super) mod space;
#[cfg(test)]
mod tests;
use super::{
    drill, fsio, guard,
    manifest::{self, DOCUMENTS_DIR, MANIFEST_NAME},
    witness,
};
use crate::workspace::checkpoint::{self, WORKSPACES_DIR};
use evb_updater::{Channel, ReleaseTag};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::SystemTime,
};

const OWNER: &str = ".evb-app-temp-owner.json";
const STORE: &str = "document-store";

/// Available bytes on the volume holding `path` (or its nearest existing ancestor).
pub(crate) fn available_space(path: &Path) -> io::Result<u64> {
    space::available(path)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Owner {
    namespace: String,
    user_data_path: String,
}

fn normalize(path: &str, windows: bool) -> String {
    if windows {
        path.trim().replace('\\', "/").to_lowercase()
    } else {
        path.trim().to_owned()
    }
}

fn namespace(profile: &str, user: &str, windows: bool) -> String {
    let digest = Sha256::digest(normalize(profile, windows).as_bytes());
    format!("{user}-{}", witness::hex(&digest[..8]))
}

fn user_id() -> String {
    #[cfg(unix)]
    {
        // SAFETY: getuid takes no arguments and always returns the real UID.
        format!("u{}", unsafe { libc::getuid() })
    }
    #[cfg(windows)]
    {
        "user".to_string()
    }
}

/// Electron names the store after the profile path before links are followed.
fn electron_spelling(profile: &Path, spelled: Option<PathBuf>) -> PathBuf {
    spelled
        .filter(|path| {
            fsio::resolve_linked_directory(path.clone()).is_ok_and(|real| real == profile)
        })
        .unwrap_or_else(|| profile.to_owned())
}

/// The store root for `profile`, and a second store which this session does not open and has to name.
///
/// Earlier native builds named the store after the resolved profile, so
/// a profile behind a link can have one store under each name.
fn choose(
    profile: &Path,
    spelled: Option<PathBuf>,
    state: &Path,
) -> io::Result<(PathBuf, Option<PathBuf>)> {
    let spelled = electron_spelling(profile, spelled);
    if spelled == profile {
        return Ok((resolve(profile, state)?, None));
    }
    let root = store_root(&spelled, state)?;
    let other = store_root(profile, state)?;
    let mut patience = inspection::Patience::default();
    let mut work = |root: &Path| {
        let work = patience.read(|| last_work(root));
        if let Err(error) = &work {
            stderr_line!("evb-viewer-next: one of two document stores cannot be used: {error}");
        }
        work
    };
    let (own, others) = (work(&root), work(&other));
    let open_other = match (&own, &others) {
        (Ok(own), Ok(work)) => own < work,
        (Ok(_), Err(_)) => false,
        (Err(_), Ok(Some(_))) => true,
        // With no work to open, a store of this profile that cannot be read is set aside in its place.
        (Err(_), _) => admit(&root).is_err() && admit(&other).is_ok(),
    };
    let (opened, left, work) = if open_other {
        (other, root, own)
    } else {
        (root, other, others)
    };
    admit(&opened)?;
    Ok((opened, (!matches!(work, Ok(None))).then_some(left)))
}

/// When the store at `root` was last used, or `None` without work in it. An error means that this
/// session may not open it, or cannot read it.
fn last_work(root: &Path) -> io::Result<Option<SystemTime>> {
    admit(root)?;
    let mut last = work_inside(root)?;
    // An earlier start can have moved the whole store aside because it could not be read.
    for store in left_out::stores_aside(root)? {
        last = last.max(Some(store.symlink_metadata()?.modified()?));
    }
    Ok(last)
}

/// When a store that holds documents, or windows that show some, was last used.
fn work_inside(root: &Path) -> io::Result<Option<SystemTime>> {
    let documents = root.join(DOCUMENTS_DIR);
    let windows = root.join(WORKSPACES_DIR);
    fsio::assert_no_symlink(&documents)?;
    fsio::assert_no_symlink(&windows)?;
    // The names inside can be known while the folder itself cannot be listed.
    let names = fsio::list(root)?;
    let mut last = None;
    for id in fsio::list(&documents)? {
        let dir = documents.join(&id);
        let meta = dir.symlink_metadata()?;
        if manifest::is_store_id(&id) && meta.is_dir() {
            last = last.max(Some(meta.modified()?));
            if let Ok(meta) = dir.join(MANIFEST_NAME).symlink_metadata() {
                last = last.max(Some(meta.modified()?));
            }
        }
    }
    // A window can name a PDF that has no directory, and a damaged record is kept as evidence.
    let shown = checkpoint::read_all(root)?
        .iter()
        .any(|(_, read)| match read {
            Ok(stored) => stored.as_ref().is_some_and(|stored| stored.has_document()),
            Err(_) => true,
        });
    if last.is_some() || shown {
        for name in fsio::list(&windows)? {
            last = last.max(Some(windows.join(name).symlink_metadata()?.modified()?));
        }
    }
    // An earlier start can have moved a folder aside because it could not be read.
    for name in names.iter().filter(|name| name.contains(left_out::UNREAD)) {
        last = last.max(Some(root.join(name).symlink_metadata()?.modified()?));
    }
    Ok(last)
}

fn folder_name(namespace: &str) -> String {
    format!("evb-viewer-{namespace}")
}

/// The store root for one spelling of a profile.
fn store_root(profile: &Path, state: &Path) -> io::Result<PathBuf> {
    let profile = profile
        .to_str()
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| fsio::invalid("invalid installed profile path"))?;
    let namespace = namespace(profile, &user_id(), cfg!(windows));
    Ok(state.join(folder_name(&namespace)).join(STORE))
}

fn resolve(profile: &Path, state: &Path) -> io::Result<PathBuf> {
    let root = store_root(profile, state)?;
    admit(&root)?;
    Ok(root)
}

/// Fails unless the store at `root` belongs to the profile its folder is named after.
fn admit(root: &Path) -> io::Result<()> {
    let dir = root.parent().expect("namespace contains document-store");
    let marker = dir.join(OWNER);
    let in_store = |error| fsio::at(dir, error);
    fsio::assert_no_symlink(&marker)?;
    fsio::assert_no_symlink(root)?;
    match fs::symlink_metadata(&marker) {
        Ok(meta) if meta.is_file() && meta.len() <= 64 * 1024 => {
            // A power cut can leave this late hint empty. One that does not name
            // a profile says nothing, as when it is missing.
            let stored = serde_json::from_slice::<Owner>(&fs::read(&marker).map_err(in_store)?);
            if stored.is_ok_and(|stored| {
                let profile = namespace(&stored.user_data_path, &user_id(), cfg!(windows));
                stored.namespace != profile || !dir.ends_with(folder_name(&profile))
            }) {
                return Err(fsio::invalid(
                    "the document store belongs to another profile",
                ));
            }
        }
        Ok(_) => return Err(fsio::invalid("invalid document store owner record")),
        // The predecessor publishes this hint asynchronously. A missing
        // marker does not invalidate the profile-derived namespace.
        Err(error) if fsio::is_missing(&error) => {}
        Err(error) => return Err(in_store(error)),
    }
    Ok(())
}

pub(super) struct Prepared {
    pub(super) root: PathBuf,
    /// The documents this session must not open.
    pub(super) refused: BTreeSet<String>,
    /// What the list on disk does not name.
    pub(super) unrecorded: left_out::Untold,
    /// Still to record.
    pub(super) activation: Option<Activation>,
    pub(super) lock: Option<lock::StoreLock>,
}

/// The store of this start, held against other processes from the moment it was chosen. What the import
/// from EVB Viewer Next brings goes into it, so it is chosen before that.
pub(crate) struct Chosen {
    root: PathBuf,
    /// A second store, which this session does not open and has to name.
    aside: Option<PathBuf>,
    /// None until the folder of the store exists.
    lock: Option<lock::StoreLock>,
}

impl Chosen {
    pub(crate) fn find(profile: &Path) -> io::Result<Self> {
        let state = guard::installed_state(&guard::Environment::current())
            .ok_or_else(|| fsio::invalid("no local application state folder"))?;
        Self::find_in(profile, crate::application::profile_spelling().ok(), &state)
    }

    fn find_in(profile: &Path, spelled: Option<PathBuf>, state: &Path) -> io::Result<Self> {
        let (root, aside) = choose(profile, spelled, state)?;
        // A store without a folder has nothing to inspect and is locked once it is made.
        let namespace = root.parent().expect("namespace contains document-store");
        let lock =
            lock::StoreLock::of_existing(namespace).map_err(|error| fsio::at(namespace, error))?;
        Ok(Self { root, aside, lock })
    }

    /// Makes the folder of the store if needed, keeps other users out of it and locks it.
    fn own(&mut self) -> io::Result<()> {
        let namespace = self
            .root
            .parent()
            .expect("namespace contains document-store");
        let in_store = |error| fsio::at(namespace, error);
        private(namespace).map_err(in_store)?;
        if self.lock.is_none() {
            self.lock = Some(lock::StoreLock::new(namespace).map_err(in_store)?);
        }
        Ok(())
    }
}

pub(super) fn prepare(
    profile: &Path,
    chosen: Chosen,
    cancel: Option<Arc<AtomicBool>>,
) -> io::Result<Prepared> {
    let build = ReleaseTag::this_build()
        .ok_or_else(|| fsio::invalid("missing installed release version"))?;
    prepare_with(profile, chosen, &build, space::available, cancel)
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    schema: u8,
    product: String,
    version: String,
    channel: String,
    namespace: String,
    store_format: u8,
    exclusive: bool,
    free_bytes: u64,
    documents_checked: usize,
    checkpoints_checked: usize,
    // None is an intent. Only a completed session inspection fills this in.
    restored_documents: Option<usize>,
}

pub(super) struct Activation {
    path: PathBuf,
    receipt: Receipt,
}

impl Activation {
    pub(super) fn ready(&self, documents: usize) -> io::Result<()> {
        let mut record = serde_json::to_value(&self.receipt)?;
        record["restoredDocuments"] = documents.into();
        // Report the adoption policy without looking inside Chromium's database.
        record["excludedRendererPreferences"] =
            serde_json::json!(crate::profile_inspect::EXCLUDED_RENDERER_PREFERENCES);
        fsio::write_atomic(&self.path, &serde_json::to_vec(&record)?)?;
        drill::point("profile-ready")
    }
}

/// The user's files that the document in `dir` belongs to.
pub(super) fn files_of(dir: &Path) -> Vec<PathBuf> {
    inspection::destinations(dir)
}

pub(super) use inspection::waits_for_drive;

/// Creates the namespace if needed and keeps other users out of it.
fn private(namespace: &Path) -> io::Result<()> {
    fsio::ensure_dir(namespace)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let metadata = fs::symlink_metadata(namespace)?;
        // SAFETY: getuid takes no arguments and always returns the real UID.
        if !metadata.is_dir() || metadata.uid() != unsafe { libc::getuid() } {
            return Err(fsio::invalid("the local state directory has another owner"));
        }
        if metadata.mode() & 0o077 != 0 {
            fs::set_permissions(namespace, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// The store format is already shared. Do not copy back, rename or run
/// recovery on anything until the entire candidate has been inspected. Only
/// what an earlier start could not read returns to its place before that.
/// A crash can leave a pending receipt, never authority to skip inspection.
#[cfg(test)]
fn prepare_in(
    profile: &Path,
    chosen: Chosen,
    build: &ReleaseTag,
    free: fn(&Path) -> io::Result<u64>,
) -> io::Result<Prepared> {
    prepare_with(profile, chosen, build, free, None)
}

fn prepare_with(
    profile: &Path,
    chosen: Chosen,
    build: &ReleaseTag,
    free: fn(&Path) -> io::Result<u64>,
    cancel: Option<Arc<AtomicBool>>,
) -> io::Result<Prepared> {
    let mut exposed = Vec::new();
    prepare_store(profile, chosen, build, free, &mut exposed, cancel)
        .map_err(|error| left_out::with_exposed(error, exposed))
}

/// `exposed` gets the folders the old app would delete, whether or not the start goes on.
fn prepare_store(
    profile: &Path,
    mut chosen: Chosen,
    build: &ReleaseTag,
    free: fn(&Path) -> io::Result<u64>,
    exposed: &mut Vec<PathBuf>,
    cancel: Option<Arc<AtomicBool>>,
) -> io::Result<Prepared> {
    let root = chosen.root.clone();
    let namespace = root.parent().expect("namespace contains document-store");
    // An error without a folder is about the profile.
    let in_store = |error| fsio::at(namespace, error);
    let path = profile
        .join("native-migration")
        .join(format!("{}.json", build.version()));
    let label = namespace.file_name().and_then(|n| n.to_str()).unwrap();
    let channel = match build.channel() {
        Channel::Nightly => "nightly",
        Channel::Stable => "stable",
    };
    // It never lets a start skip the inspection. One that is damaged, foreign, unreadable
    // or not even a file is set aside below and written again.
    let (existing, unusable) = match fs::symlink_metadata(&path) {
        Err(error) if fsio::is_missing(&error) => (None, false),
        found => {
            let is_ours = found.is_ok_and(|meta| meta.is_file() && meta.len() <= 64 * 1024)
                && fsio::assert_no_symlink(&path).is_ok();
            let receipt = is_ours
                .then(|| fs::read(&path).ok())
                .flatten()
                .and_then(|bytes| serde_json::from_slice::<Receipt>(&bytes).ok())
                .filter(|previous| {
                    previous.schema == 1
                        && previous.store_format == 1
                        && previous.version == build.version()
                        && previous.namespace == label
                        && previous.channel == channel
                        && previous.product == "EVB Viewer"
                        && previous.exclusive
                });
            let unusable = receipt.is_none();
            (receipt, unusable)
        }
    };
    inspection::cancelled(cancel.as_deref())?;
    let (returned, still_aside) = left_out::take_back(&root);
    let mut checked = inspection::inspect_cancellable(&root, cancel.clone())?;
    checked.still_aside = still_aside;
    if returned {
        checked.settle_unclaimed();
    }
    inspection::cancelled(cancel.as_deref())?;
    // First, because the reader can go back to the old app after any failure below. The store is locked.
    *exposed = left_out::mark(&root, checked.left_out.keys());
    // Checkpoints live in the store. The profile can be on another volume
    // and its activation receipt is optional, as on a failed write below.
    let free_bytes = free(namespace).map_err(in_store)?;
    if free_bytes < checked.write_budget {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "insufficient space to restore the session",
        ));
    }
    drill::point("profile-checked")?;
    let recorded = existing.is_some();
    let receipt = existing.unwrap_or_else(|| Receipt {
        schema: 1,
        product: "EVB Viewer".to_owned(),
        version: build.version().to_owned(),
        channel: channel.to_owned(),
        namespace: label.to_owned(),
        store_format: 1,
        exclusive: true,
        free_bytes,
        documents_checked: checked.documents,
        checkpoints_checked: checked.checkpoints,
        restored_documents: None,
    });
    let write = || -> io::Result<()> {
        // A link that leads to the folder belongs to somebody else, and so does what is behind it.
        fsio::assert_no_symlink(path.parent().expect("the receipt has a folder"))?;
        if unusable {
            crate::shell::settings::quarantine_corrupt_file(&path)?;
        }
        if !recorded {
            fsio::write_atomic(&path, &serde_json::to_vec(&receipt)?)?;
        }
        Ok(())
    };
    // The work of the user does not depend on it, so the start goes on without one.
    let written = write().inspect_err(|error| {
        stderr_line!("evb-viewer-next: the record of this activation is not written: {error}");
    });
    drill::point("profile-intent")?;
    chosen.own()?;
    fsio::ensure_dir(&root).map_err(in_store)?;
    drill::point("profile-prepared")?;
    let activation = (written.is_ok() && receipt.restored_documents.is_none())
        .then_some(Activation { path, receipt });
    // The intent is on disk and everything was inspected, so records may move now.
    let (refused, unrecorded) = left_out::keep(&root, checked, chosen.aside.as_deref());
    Ok(Prepared {
        root,
        refused,
        unrecorded,
        activation,
        lock: chosen.lock,
    })
}

#[cfg(test)]
mod namespace_tests {
    use super::*;
    use crate::store::{Store, testing::scratch};
    use serde_json::json;

    #[test]
    fn namespaces_match_the_predecessor_on_all_three_platforms() {
        assert_eq!(
            namespace(r" C:\Users\Test\AppData\Roaming\EVB Viewer ", "user", true),
            "user-ddbbf44c4628e6dd"
        );
        assert_eq!(
            namespace(
                "/Users/Test/Library/Application Support/EVB Viewer",
                "u501",
                false
            ),
            "u501-df727dd8ccbdad16"
        );
        assert_eq!(
            namespace("/home/test/.config/EVB Viewer", "u1000", false),
            "u1000-47d512f0bce7f457"
        );
    }

    #[test]
    fn only_the_exact_owner_is_accepted_and_inspection_never_writes() {
        let base = scratch("profile-ns");
        let profile = base.join("EVB Viewer");
        let state = base.join("evb-viewer-state");
        let root = resolve(&profile, &state).unwrap();
        assert!(!state.exists());
        let ns = namespace(profile.to_str().unwrap(), &user_id(), cfg!(windows));
        let dir = state.join(format!("evb-viewer-{ns}"));
        assert_eq!(root, dir.join("document-store"));
        fs::create_dir_all(&dir).unwrap();
        let marker = dir.join(OWNER);
        for (name, path, valid) in [
            (ns.as_str(), &profile, true),
            ("user-0000000000000000", &profile, false),
            (&ns, &base, false),
        ] {
            let content =
                json!({"namespace":name,"userDataPath":path,"pid":42,"startTime":null}).to_string();
            fs::write(&marker, &content).unwrap();
            assert_eq!(resolve(&profile, &state).is_ok(), valid);
            assert_eq!(fs::read_to_string(&marker).unwrap(), content);
            assert!(!root.exists());
        }
        // Cut short by a power cut, or filled with zeros.
        for damaged in [&b""[..], b"{", b"\0\0\0\0", b"{}"] {
            fs::write(&marker, damaged).unwrap();
            assert_eq!(resolve(&profile, &state).unwrap(), root);
            assert_eq!(fs::read(&marker).unwrap(), damaged);
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn ordinary_store_open_still_refuses_the_installed_namespace() {
        let path = std::env::temp_dir()
            .join(format!("evb-viewer-{}", fsio::random_hex(12)))
            .join("document-store");
        assert!(matches!(
            Store::open(&path),
            Err(super::super::StoreError::LiveProfile(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_profile_behind_a_link_keeps_the_store_electron_named() {
        let base = fs::canonicalize(scratch("profile-moved")).unwrap();
        let real = base.join("other-disk/EVB Viewer");
        fs::create_dir_all(&real).unwrap();
        let spelled = base.join("EVB Viewer");
        std::os::unix::fs::symlink(&real, &spelled).unwrap();
        assert_eq!(
            fsio::resolve_linked_directory(spelled.clone()).unwrap(),
            real
        );
        assert_eq!(electron_spelling(&real, Some(spelled.clone())), spelled);
        assert_eq!(electron_spelling(&base, Some(spelled)), base);
        assert_eq!(electron_spelling(&base, None), base);
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn redirects_are_refused_without_following_or_removing_them() {
        use std::os::unix::fs::symlink;
        let base = scratch("profile-links");
        let profile = base.join("EVB Viewer");
        let state = base.join("state");
        let root = resolve(&profile, &state).unwrap();
        let dir = root.parent().unwrap();
        fs::create_dir_all(dir).unwrap();
        for path in [dir.join(OWNER), root.clone()] {
            symlink(&base, &path).unwrap();
            assert!(resolve(&profile, &state).is_err());
            assert_eq!(fs::read_link(&path).unwrap(), base);
            fs::remove_file(&path).unwrap();
        }
        fs::remove_dir(dir).unwrap();
        symlink(&base, dir).unwrap();
        assert!(resolve(&profile, &state).is_err());
        assert!(!base.join("document-store").exists());
        fs::remove_dir_all(base).unwrap();
    }
}
