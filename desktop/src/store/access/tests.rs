use super::super::publication::{self, Expected, Journal, Source};
use super::*;
use std::fs;
use std::path::PathBuf;

const OLD: &[u8] = b"old";
const NEW: &[u8] = b"new bytes";

/// Replaces `destination` as a Save does.
fn save(destination: &Path) {
    let source = destination.with_extension("source");
    fs::write(&source, NEW).unwrap();
    let fact = crate::store::witness::path_fact(destination)
        .unwrap()
        .unwrap();
    let outcome = publication::publish(
        destination,
        Source {
            path: &source,
            length: NEW.len() as u64,
        },
        &Expected::Version(fact),
        None,
        Journal {
            reserve: &mut |_| Ok(()),
            stage: &mut |_| Ok(()),
        },
    );
    assert!(matches!(
        outcome,
        Ok(publication::Outcome::Published {
            kept_original: None,
            ..
        })
    ));
    assert_eq!(fs::read(destination).unwrap(), NEW);
}

fn book(dir: &tempfile::TempDir) -> PathBuf {
    let book = fs::canonicalize(dir.path()).unwrap().join("Book.pdf");
    fs::write(&book, OLD).unwrap();
    book
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o777
    }

    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// A group of the reader that new files do not get by themselves; none on some machines.
    fn other_group(than: u32) -> Option<u32> {
        // SAFETY: the first call only asks for the count, the second fills a buffer of that size.
        let groups = unsafe {
            let count = libc::getgroups(0, std::ptr::null_mut());
            let mut groups = vec![0; usize::try_from(count).unwrap()];
            assert!(libc::getgroups(count, groups.as_mut_ptr()) >= 0);
            groups
        };
        groups.into_iter().find(|group| *group != than)
    }

    #[test]
    fn a_save_keeps_the_group_and_the_mode() {
        let dir = tempfile::tempdir().unwrap();
        let book = book(&dir);
        let Some(group) = other_group(fs::metadata(&book).unwrap().gid()) else {
            eprintln!("the user is in one group only: skipped");
            return;
        };
        chown(&book, None, Some(group)).unwrap();
        set_mode(&book, 0o640);
        save(&book);
        assert_eq!(fs::metadata(&book).unwrap().gid(), group);
        assert_eq!(mode(&book), 0o640);
    }

    /// A refused mode costs the Save only where the new file would be open to more people.
    #[test]
    fn a_refused_mode_never_opens_the_file_to_more_people() {
        let dir = tempfile::tempdir().unwrap();
        let book = book(&dir);
        let temp = dir.path().join("staged.tmp");
        fs::write(&temp, NEW).unwrap();
        for (old, staged, saved) in [
            (0o640, 0o600, true),
            (0o600, 0o644, false),
            (0o400, 0o600, true),
        ] {
            set_mode(&book, old);
            set_mode(&temp, staged);
            let mut called = false;
            let kept = keep_with(&book, &temp, |_, _| {
                called = true;
                Err(io::ErrorKind::PermissionDenied.into())
            });
            assert!(called);
            assert_eq!(kept.is_ok(), saved, "{old:o} over {staged:o}");
            assert_eq!(fs::read(&temp).unwrap(), NEW);
        }
    }

    #[cfg(target_os = "macos")]
    fn list(path: &Path) -> String {
        let output = std::process::Command::new("ls")
            .arg("-le")
            .arg(path)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        text.lines().skip(1).collect::<Vec<_>>().join("\n")
    }

    #[cfg(target_os = "macos")]
    fn chmod(arguments: &[&str], path: &Path) {
        let status = std::process::Command::new("chmod")
            .args(arguments)
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_save_keeps_the_access_list_and_takes_none_from_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let book = book(&dir);
        chmod(
            &["+a", "everyone allow read,file_inherit,directory_inherit"],
            dir.path(),
        );
        // Made before the folder's list: only the owner may read it.
        set_mode(&book, 0o600);
        assert_eq!(list(&book), "");
        save(&book);
        assert_eq!(list(&book), "");
        assert_eq!(mode(&book), 0o600);

        chmod(&["+a", "group:daemon deny read"], &book);
        let restricted = list(&book);
        assert!(restricted.contains("deny read"), "{restricted}");
        save(&book);
        assert_eq!(list(&book), restricted);
    }

    /// The staged copy could not be removed either if it got such a list.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_that_may_not_be_deleted_is_refused_before_staging() {
        let dir = tempfile::tempdir().unwrap();
        let book = book(&dir);
        chmod(&["+a", "everyone deny delete"], &book);
        let error = publication::assert_writable(&book).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        chmod(&["-N"], &book);
        publication::assert_writable(&book).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_save_keeps_the_access_list_and_takes_none_from_the_folder() {
        use crate::store::attributes::sys;
        /// Version 2 of the kernel's list: tag, permissions and id of each entry.
        fn list(entries: &[(u16, u16, u32)]) -> Vec<u8> {
            let mut bytes = 2u32.to_le_bytes().to_vec();
            for (tag, permissions, id) in entries {
                bytes.extend(tag.to_le_bytes());
                bytes.extend(permissions.to_le_bytes());
                bytes.extend(id.to_le_bytes());
            }
            bytes
        }
        const NONE: u32 = u32::MAX;
        let named = |group| {
            list(&[
                (0x01, 6, NONE),
                (0x02, 4, 12_345),
                (0x04, group, NONE),
                (0x10, 4, NONE),
                (0x20, 0, NONE),
            ])
        };
        let dir = tempfile::tempdir().unwrap();
        let book = book(&dir);
        set_mode(&book, 0o600);
        let folder = fs::File::open(dir.path()).unwrap();
        if sys::set(&folder, c"system.posix_acl_default", &named(4)).is_err() {
            eprintln!("this volume keeps no access lists: skipped");
            return;
        }
        let read = || {
            let file = fs::File::open(&book).unwrap();
            sys::get(&file, c"system.posix_acl_access").ok()
        };
        save(&book);
        assert_eq!(read(), None);
        assert_eq!(mode(&book), 0o600);

        // The owning group may read nothing, which the mode alone does not tell.
        let file = fs::File::open(&book).unwrap();
        sys::set(&file, c"system.posix_acl_access", &named(0)).unwrap();
        assert_eq!(mode(&book), 0o640);
        save(&book);
        assert_eq!(read(), Some(named(0)));
        assert_eq!(mode(&book), 0o640);
    }
}

#[cfg(windows)]
mod windows {
    use super::*;

    fn icacls(path: &Path, arguments: &[&str]) {
        let output = std::process::Command::new("icacls")
            .arg(path)
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    /// One with entries of its own, one cut off from its folder, and one moved in from another folder.
    #[test]
    fn a_save_keeps_the_access_list() {
        let user = std::env::var("USERNAME").unwrap();
        let full = format!("{user}:(F)");
        for case in ["own entries", "no inheritance", "moved in"] {
            let dir = tempfile::tempdir().unwrap();
            let book = book(&dir);
            match case {
                "own entries" => icacls(&book, &["/deny", "*S-1-5-32-546:(R)"]),
                "no inheritance" => icacls(&book, &["/inheritance:r", "/grant:r", &full]),
                _ => icacls(dir.path(), &["/grant", "*S-1-1-0:(OI)(R)", "/grant", &full]),
            }
            if case == "moved in" {
                let private = tempfile::tempdir().unwrap();
                icacls(
                    private.path(),
                    &["/inheritance:r", "/grant:r", &format!("{user}:(OI)(CI)(F)")],
                );
                let made = private.path().join("Book.pdf");
                fs::write(&made, OLD).unwrap();
                fs::remove_file(&book).unwrap();
                fs::rename(&made, &book).unwrap();
            }
            let sibling = book.with_extension("other");
            fs::write(&sibling, OLD).unwrap();
            let before = list::read(&book).unwrap();
            assert_ne!(before, list::read(&sibling).unwrap(), "{case}");
            save(&book);
            assert_eq!(list::read(&book).unwrap(), before, "{case}");
        }
    }
}
