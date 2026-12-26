//! ReplaceFileW keeps the replaced file's DACL and named streams. The backup
//! also lets us check what was displaced, even if the editor saved mid-call.
use super::*;
use std::os::windows::fs::MetadataExt;
use windows_sys::Win32::{
    Foundation::{
        ERROR_UNABLE_TO_MOVE_REPLACEMENT, ERROR_UNABLE_TO_MOVE_REPLACEMENT_2,
        ERROR_UNABLE_TO_REMOVE_REPLACED,
    },
    Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, ReplaceFileW},
};

pub(super) fn reparse(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn conflict(backup: &Path) -> Error {
    Error::Conflict(backup.file_name().unwrap().to_string_lossy().into_owned())
}

fn prefix(target: &Path) -> String {
    format!(
        ".{}.evb-mcp-",
        target.file_name().unwrap().to_string_lossy()
    )
}

fn backup_path(target: &Path, stat: witness::Stat, nonce: &str) -> PathBuf {
    target.with_file_name(format!(
        "{}{:x}-{:x}-{nonce}.backup",
        prefix(target),
        stat.dev,
        stat.ino
    ))
}

// Never restore by suffix alone. The name records both the intended target
// and the original file ID. A competing create must win over restoration.
fn restore(target: &Path, backup: &Path, expected: witness::Stat) -> Result<(), Error> {
    let original = open(backup, false).map_err(|_| conflict(backup))?;
    fsio::retry_windows(|| {
        if expected.nlink != 1
            || witness::stat(&original)? != expected
            || !same_file(&original, backup)?
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fsio::rename_to_missing(backup, target)
    })
    .map_err(|_| conflict(backup))
}

/// A leftover backup alone cannot distinguish a crash from a later deletion.
/// Only the user can request restoration of the specific version shown.
#[derive(Debug, PartialEq, Eq)]
pub struct Backup {
    target: PathBuf,
    path: PathBuf,
    stat: witness::Stat,
}

impl Backup {
    pub(super) fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    pub fn restore(&self) -> Result<(), Error> {
        let dir = witness::open_for_metadata(parent(&self.target))?;
        let _lock = writer_lock(&dir)?;
        if !same_file(&dir, parent(&self.target))? || pending(&self.target)?.as_ref() != Some(self)
        {
            return Err(Error::Changed);
        }
        restore(&self.target, &self.path, self.stat)
    }
}

pub(super) fn check_backup(target: &Path) -> Result<(), Error> {
    match pending(target)? {
        Some(backup) => Err(Error::Recovery(Box::new(backup))),
        None => Ok(()),
    }
}

fn pending(target: &Path) -> Result<Option<Backup>, Error> {
    let prefix = prefix(target);
    let mut found = None;
    for entry in fs::read_dir(parent(target))? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(stem) = name
            .to_str()
            .and_then(|n| n.strip_prefix(&prefix))
            .and_then(|n| n.strip_suffix(".backup"))
        else {
            continue;
        };
        let backup = entry.path();
        let nonce = stem.rsplit('-').next().unwrap_or_default();
        let stat = witness::stat(&open(&backup, false).map_err(|_| conflict(&backup))?)?;
        if nonce.len() != 16
            || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
            || stat.ino == 0
            || stat.nlink != 1
            || !entry.file_type()?.is_file()
            || backup_path(target, stat, nonce) != backup
            || found.is_some()
            || target.try_exists()?
        {
            return Err(conflict(&backup));
        }
        found = Some(Backup {
            target: target.to_owned(),
            path: backup,
            stat,
        });
    }
    Ok(found)
}

// With a backup name, 1175 and 1176 leave both inputs at their original
// names. 1177 moves the old file to the backup and leaves the draft in place.
// https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-replacefilew
fn failed(code: u32, target: &Path, backup: &Path, expected: witness::Stat) -> Error {
    match code {
        ERROR_UNABLE_TO_MOVE_REPLACEMENT_2 => restore(target, backup, expected)
            .err()
            .unwrap_or(Error::Manual),
        ERROR_UNABLE_TO_REMOVE_REPLACED | ERROR_UNABLE_TO_MOVE_REPLACEMENT => Error::Manual,
        _ => Error::Unsafe,
    }
}

pub(super) fn install(
    target: &Path,
    old: &Snapshot,
    stage: &Stage,
    bytes: &[u8],
    current: impl Fn() -> Result<bool, Error>,
) -> Result<bool, Error> {
    let expected_rights = rights(&old.file, target)?;
    let backup = backup_path(target, old.stat, &fsio::random_hex(8));
    let destination = fsio::wide(target)?;
    let replacement = fsio::wide(&stage.path)?;
    let displaced = fsio::wide(&backup)?;
    let result = fsio::retry_windows(|| {
        if !current().map_err(|_| io::ErrorKind::InvalidData)? {
            return Ok(false);
        }
        if !matches!(fs::symlink_metadata(&backup), Err(e) if e.kind() == io::ErrorKind::NotFound) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        #[cfg(test)]
        crate::store::drill::point("config-windows-replace")?;
        // SAFETY: The three NUL-terminated buffers outlive the call. No
        // ignore-merge flags, and both reserved parameters must be null.
        if unsafe {
            ReplaceFileW(
                destination.as_ptr(),
                replacement.as_ptr(),
                displaced.as_ptr(),
                0,
                std::ptr::null(),
                std::ptr::null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(true)
    });
    match result {
        Ok(false) => return Ok(false),
        Err(e) => {
            return Err(failed(
                e.raw_os_error().unwrap_or_default() as u32,
                target,
                &backup,
                old.stat,
            ));
        }
        Ok(true) => {}
    }
    // A successful call installs the replacement's file ID. Recheck before
    // every deletion attempt, including a retry after a sharing violation.
    #[cfg(test)]
    crate::store::drill::point("config-before-discard").unwrap();
    fsio::retry_windows(|| {
        let Ok(Some(installed)) = snapshot(target) else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        if installed.bytes != bytes
            || !stage.owns(&installed.file)?
            || rights(&installed.file, target)? != expected_rights
            || rights(&old.file, &backup)? != expected_rights
            || !same_file(&installed.file, target)?
            || !matches!(old.matches(&backup, true), Ok(true))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::remove_file(&backup)
    })
    .map_err(|_| conflict(&backup))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_keeps_a_second_save_between_read_and_replace() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        fs::write(&target, "first").unwrap();
        let editor = target.clone();
        crate::store::drill::testing::on("config-windows-replace", move || {
            fs::write(&editor, "second")
        });
        let result = update_file(&target, |_| {
            Ok(Edit::Write {
                bytes: b"draft".to_vec(),
                output: (),
            })
        });
        crate::store::drill::testing::clear();
        let Err(Error::Conflict(name)) = result else {
            panic!("{result:?}")
        };
        assert_eq!(fs::read(&target).unwrap(), b"draft");
        assert_eq!(
            update_file(&target, |_| Ok(Edit::Keep(()))),
            Err(Error::Conflict(name.clone()))
        );
        assert_eq!(read_file(&target), Err(Error::Conflict(name.clone())));
        assert_eq!(fs::read(dir.path().join(name)).unwrap(), b"second");
    }

    #[test]
    fn windows_keeps_the_backup_if_the_installed_file_changes_before_discard() {
        for change in ["truncate", "link", "rights"] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("config.toml");
            fs::write(&target, "original").unwrap();
            let original = fs::metadata(&target).unwrap().permissions();
            let editor = target.clone();
            crate::store::drill::testing::on("config-before-discard", move || match change {
                "truncate" => fs::write(&editor, ""),
                "link" => fs::hard_link(&editor, editor.with_extension("link")),
                _ => {
                    let mut permissions = fs::metadata(&editor)?.permissions();
                    permissions.set_readonly(true);
                    fs::set_permissions(&editor, permissions)
                }
            });
            let result = update_file(&target, |_| {
                Ok(Edit::Write {
                    bytes: b"draft".to_vec(),
                    output: (),
                })
            });
            crate::store::drill::testing::clear();
            fs::set_permissions(&target, original).unwrap();
            let Err(Error::Conflict(name)) = result else {
                panic!("{change}: {result:?}")
            };
            assert_eq!(fs::read(dir.path().join(name)).unwrap(), b"original");
            assert_eq!(
                fs::read_to_string(target).unwrap(),
                if change == "truncate" { "" } else { "draft" }
            );
        }
    }

    #[test]
    fn windows_offers_a_known_backup_without_undoing_a_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        fs::write(&target, "original").unwrap();
        let stat = witness::path_stat(&target).unwrap().unwrap();
        let backup = backup_path(&target, stat, "0123456789abcdef");
        fs::rename(&target, &backup).unwrap();
        let Err(Error::Recovery(offer)) = read_file(&target) else {
            panic!("missing recovery offer")
        };
        assert!(matches!(
            update_file(&target, |_| Ok(Edit::Keep(()))),
            Err(Error::Recovery(_))
        ));
        assert!(!target.exists());
        assert_eq!(fs::read(&backup).unwrap(), b"original");
        offer.restore().unwrap();
        assert_eq!(fs::read(target).unwrap(), b"original");
        assert!(!backup.exists());
    }

    #[test]
    fn windows_rechecks_the_offered_backup_and_never_overwrites_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        fs::write(&target, "original").unwrap();
        let stat = witness::path_stat(&target).unwrap().unwrap();
        let backup = backup_path(&target, stat, "0123456789abcdef");
        fs::rename(&target, &backup).unwrap();
        let Err(Error::Recovery(offer)) = read_file(&target) else {
            panic!("missing recovery offer")
        };
        fs::write(&target, "new").unwrap();
        assert!(matches!(offer.restore(), Err(Error::Conflict(_))));
        assert_eq!(fs::read(&target).unwrap(), b"new");
        fs::remove_file(&target).unwrap();
        let other = dir.path().join("other");
        fs::write(&other, "another").unwrap();
        let other_backup = backup_path(
            &target,
            witness::path_stat(&other).unwrap().unwrap(),
            "0000000000000000",
        );
        fs::rename(&other, &other_backup).unwrap();
        assert!(matches!(read_file(&target), Err(Error::Conflict(_))));
        assert!(matches!(offer.restore(), Err(Error::Conflict(_))));
        fs::rename(&other_backup, &other).unwrap();
        fs::rename(&backup, dir.path().join("kept")).unwrap();
        fs::write(&backup, "different").unwrap();
        assert!(matches!(offer.restore(), Err(Error::Conflict(_))));
        assert!(!target.exists());
        assert_eq!(fs::read(&backup).unwrap(), b"different");
    }

    #[test]
    fn windows_does_not_adopt_an_unidentified_backup() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        let name = ".config.toml.evb-mcp-0-0-0123456789abcdef.backup";
        let backup = dir.path().join(name);
        fs::write(&backup, "unrelated").unwrap();
        let result = update_file(&target, |_| {
            Ok(Edit::Write {
                bytes: b"new".to_vec(),
                output: (),
            })
        });
        assert_eq!(result, Err(Error::Conflict(name.into())));
        assert!(!target.exists());
        assert_eq!(fs::read(backup).unwrap(), b"unrelated");
    }

    #[test]
    fn windows_failed_replacement_never_overwrites_a_later_create() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        let backup = dir.path().join("old.backup");
        fs::write(&target, "original").unwrap();
        let stat = witness::path_stat(&target).unwrap().unwrap();
        for code in [
            ERROR_UNABLE_TO_REMOVE_REPLACED,
            ERROR_UNABLE_TO_MOVE_REPLACEMENT,
        ] {
            assert_eq!(failed(code, &target, &backup, stat), Error::Manual);
            assert_eq!(fs::read(&target).unwrap(), b"original");
        }
        fs::rename(&target, &backup).unwrap();
        assert_eq!(
            failed(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2, &target, &backup, stat),
            Error::Manual
        );
        assert_eq!(fs::read(&target).unwrap(), b"original");
        fs::rename(&target, &backup).unwrap();
        fs::write(&target, "editor").unwrap();
        assert_eq!(
            failed(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2, &target, &backup, stat),
            Error::Conflict("old.backup".into())
        );
        assert_eq!(fs::read(target).unwrap(), b"editor");
        assert_eq!(fs::read(backup).unwrap(), b"original");
    }
}
