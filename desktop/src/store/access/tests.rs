use super::super::publication::{self, Expected, Journal, Source};
use super::*;
use std::fs;
use std::path::PathBuf;

const OLD: &[u8] = b"old";
const NEW: &[u8] = b"new bytes";

/// Replaces `destination` as a Save does. Answers whether it lost rights of its own.
fn save(destination: &Path) -> bool {
    let fact = crate::store::witness::path_fact(destination)
        .unwrap()
        .unwrap();
    replace(destination, &Expected::Version(fact))
}

fn replace(destination: &Path, expected: &Expected) -> bool {
    let source = destination.with_extension("source");
    fs::write(&source, NEW).unwrap();
    let outcome = publication::publish(
        destination,
        Source {
            path: &source,
            length: NEW.len() as u64,
        },
        expected,
        None,
        Journal {
            reserve: &mut |_, _| Ok(()),
            stage: &mut |_, _| Ok(()),
        },
        &mut Vec::new(),
        &mut Default::default(),
    );
    let Ok(publication::Outcome::Published {
        kept_original: None,
        lost_rights,
        ..
    }) = outcome
    else {
        panic!("the Save did not replace the file");
    };
    assert_eq!(fs::read(destination).unwrap(), NEW);
    lost_rights
}

fn book(dir: &tempfile::TempDir) -> PathBuf {
    let book = fs::canonicalize(dir.path()).unwrap().join("Book.pdf");
    fs::write(&book, OLD).unwrap();
    book
}

#[test]
fn rights_from_the_folder_are_not_the_files_own() {
    const PROTECTED: u16 = 0x9004;
    /// A self-relative descriptor with entries of these flags. The second byte pair is its control word.
    fn descriptor(control: u16, entries: &[u8]) -> Vec<u64> {
        let mut bytes = vec![1, 0];
        bytes.extend(control.to_le_bytes());
        bytes.extend([0; 12]);
        bytes.extend(20u32.to_le_bytes());
        let size = 8 + 20 * entries.len() as u16;
        bytes.extend([2, 0]);
        bytes.extend(size.to_le_bytes());
        bytes.extend((entries.len() as u16).to_le_bytes());
        bytes.extend([0; 2]);
        for flags in entries {
            bytes.extend([0, *flags, 20, 0]);
            bytes.extend([0; 16]);
        }
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        let (parts, _) = bytes.as_chunks::<8>();
        parts.iter().copied().map(u64::from_ne_bytes).collect()
    }
    for (control, entries, own) in [
        (0x8404, &[0x10, 0x10][..], false),
        (0x8404, &[0x10, 0x00], true),
        (0x8404, &[], false),
        (PROTECTED, &[0x10], true),
        // No list at all: open to everyone.
        (0x8000, &[], false),
    ] {
        assert_eq!(has_own_rights(&descriptor(control, entries)), own);
    }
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

    #[test]
    fn new_save_as_has_the_revision_mode_before_promotion() {
        use crate::store::drill::testing as hooks;
        // The mask belongs to the process, so give each case its own test process.
        let Ok(mask) = std::env::var("EVB_TEST_SAVE_MASK") else {
            for mask in ["0022", "0077"] {
                let status = std::process::Command::new("sh")
                    .args(["-c", r#"umask "$EVB_TEST_SAVE_MASK" && exec "$@""#, "sh"])
                    .arg(std::env::current_exe().unwrap())
                    .arg("new_save_as_has_the_revision_mode_before_promotion")
                    .env("EVB_TEST_SAVE_MASK", mask)
                    .status()
                    .unwrap();
                assert!(status.success(), "umask {mask}");
            }
            return;
        };
        for expected in [Expected::Missing, Expected::New, Expected::Any] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("Copy.pdf");
            let source = target.with_extension("source");
            fs::write(&source, NEW).unwrap();
            let normal = if mask == "0022" { 0o644 } else { 0o600 };
            assert_eq!(mode(&source), normal);
            let folder = dir.path().to_owned();
            for (point, wanted) in [("s3-copied", 0o600), ("s4-checked", normal)] {
                let folder = folder.clone();
                hooks::on(point, move || {
                    let staged = fs::read_dir(&folder)?
                        .flatten()
                        .map(|e| e.path())
                        .find(|p| p.extension().is_some_and(|ext| ext == "tmp"))
                        .unwrap();
                    assert_eq!(mode(&staged), wanted);
                    Ok(())
                });
            }
            assert!(!replace(&target, &expected));
            hooks::clear();
            assert_eq!(mode(&target), normal);
            fs::remove_file(&target).unwrap();
            set_mode(&source, 0o644);
            assert!(!replace(&target, &expected));
            assert_eq!(mode(&target), 0o644);
            set_mode(&target, 0o640);
            assert!(!save(&target));
            assert_eq!(mode(&target), 0o640);
        }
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
        assert!(!save(&book));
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
            let kept = copy_with(&book, &temp, |_, _| {
                called = true;
                Err(io::ErrorKind::PermissionDenied.into())
            });
            assert!(called);
            assert_eq!(kept.is_ok(), saved, "{old:o} over {staged:o}");
            assert_eq!(fs::read(&temp).unwrap(), NEW);
        }
    }

    /// Another program changes who may open the file while a Save runs: the saved file follows, on every way
    /// of replacing it.
    #[test]
    fn a_save_follows_rights_changed_while_it_runs() {
        use crate::store::drill::{Forced, testing as hooks};
        let refuse = || Err(io::Error::other(Forced));
        for (point, exchange, any) in [
            ("s3-staged", true, false),
            ("s4-checked", true, false),
            ("s4-checked", false, false),
            ("s4-checked", true, true),
            ("s4-exchange", true, false),
            ("s4-exchange", false, false),
        ] {
            for (before, after) in [(0o644, 0o600), (0o600, 0o640)] {
                let dir = tempfile::tempdir().unwrap();
                let book = book(&dir);
                set_mode(&book, before);
                if !exchange {
                    hooks::on("s4-exchange", refuse);
                }
                let racing = book.clone();
                hooks::on(point, move || {
                    set_mode(&racing, after);
                    if exchange || point != "s4-exchange" {
                        Ok(())
                    } else {
                        refuse()
                    }
                });
                if any {
                    replace(&book, &Expected::Any);
                } else {
                    save(&book);
                }
                hooks::clear();
                let case = format!("{point}, exchange: {exchange}, any: {any}");
                assert_eq!(mode(&book), after, "{case}");
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_save_follows_an_access_list_changed_while_it_runs() {
        use crate::store::drill::testing as hooks;
        let dir = tempfile::tempdir().unwrap();
        let book = book(&dir);
        let racing = book.clone();
        hooks::on("s4-exchange", move || {
            chmod(&["+a", "group:daemon deny read"], &racing);
            Ok(())
        });
        save(&book);
        hooks::clear();
        assert!(list(&book).contains("deny read"));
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
        assert!(!save(&book));
        assert_eq!(list(&book), "");
        assert_eq!(mode(&book), 0o600);

        chmod(&["+a", "group:daemon deny read"], &book);
        let restricted = list(&book);
        assert!(restricted.contains("deny read"), "{restricted}");
        assert!(!save(&book));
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
        assert!(!save(&book));
        assert_eq!(read(), None);
        assert_eq!(mode(&book), 0o600);

        // The owning group may read nothing, which the mode alone does not tell.
        let file = fs::File::open(&book).unwrap();
        sys::set(&file, c"system.posix_acl_access", &named(0)).unwrap();
        assert_eq!(mode(&book), 0o640);
        assert!(!save(&book));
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

    /// The Save goes on where a server refuses the list, and tells only of rights the file had of its own.
    #[test]
    fn a_refused_access_list_is_told_only_for_rights_of_the_file() {
        use crate::store::drill::{Forced, testing as hooks};
        for own in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let mut book = book(&dir);
            if own {
                icacls(&book, &["/deny", "*S-1-5-32-546:(R)"]);
            } else {
                // It brings the inherited rights of the folder it was made in.
                let other = tempfile::tempdir().unwrap();
                icacls(other.path(), &["/grant", "*S-1-1-0:(OI)(R)"]);
                let made = other.path().join("Moved.pdf");
                fs::write(&made, OLD).unwrap();
                book = book.with_file_name("Moved.pdf");
                fs::rename(&made, &book).unwrap();
            }
            let sibling = book.with_extension("other");
            fs::write(&sibling, OLD).unwrap();
            assert_ne!(list::read(&book).unwrap(), list::read(&sibling).unwrap());
            hooks::on("access-list", || Err(io::Error::other(Forced)));
            let lost = save(&book);
            hooks::clear();
            assert_eq!(lost, own);
        }
    }

    /// Without the old list nobody knows whether the file had rights of its own, so the reader is told. A
    /// volume that has no lists at all took none away.
    #[test]
    fn an_unreadable_access_list_is_told() {
        use crate::store::drill::testing as hooks;
        for (code, told) in [(5, true), (1, false), (50, false)] {
            let dir = tempfile::tempdir().unwrap();
            let book = book(&dir);
            icacls(&book, &["/deny", "*S-1-5-32-546:(R)"]);
            hooks::on("access-list-read", move || {
                Err(io::Error::from_raw_os_error(code))
            });
            let lost = save(&book);
            hooks::clear();
            assert_eq!(lost, told, "error {code}");
        }
    }

    /// Another program restricts the file while a Save runs.
    #[test]
    fn a_save_follows_an_access_list_changed_while_it_runs() {
        use crate::store::drill::testing as hooks;
        let dir = tempfile::tempdir().unwrap();
        let book = book(&dir);
        let racing = book.clone();
        hooks::on("s4-checked", move || {
            icacls(&racing, &["/deny", "*S-1-5-32-546:(R)"]);
            Ok(())
        });
        save(&book);
        hooks::clear();
        assert!(has_own_rights(&list::read(&book).unwrap()));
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
            assert!(!save(&book));
            assert_eq!(list::read(&book).unwrap(), before, "{case}");
        }
    }
}
