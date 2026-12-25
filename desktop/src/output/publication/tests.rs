use super::*;
use crate::store::drill::testing;
use tempfile::TempDir;

struct Batch {
    dir: TempDir,
    store: PathBuf,
    output: PathBuf,
}
impl Batch {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let output = dir.path().join("spool");
        fs::write(&output, b"firstsecond").unwrap();
        Self { dir, store, output }
    }
    fn path(&self, name: &str) -> PathBuf {
        fsio::resolve_destination(&self.dir.path().join(name)).unwrap()
    }
    fn select(&self, name: &str) -> Destination {
        Destination::select(&self.path(name), &[&self.output], &self.store).unwrap()
    }
    fn publish(&self, check: &dyn Fn() -> io::Result<()>) -> Result<Vec<PathBuf>, Failure> {
        self.select("out.png").publish(
            &self.store,
            &self.output,
            &[
                Part {
                    suffix: "-001".into(),
                    offset: 0,
                    length: 5,
                },
                Part {
                    suffix: "-002".into(),
                    offset: 5,
                    length: 6,
                },
            ],
            check,
        )
    }
    fn prepare(&self) -> (OwnedScratch, Vec<Entry>) {
        let journal = OwnedScratch::create(&self.store.join("export-recovery")).unwrap();
        let mut files = Vec::new();
        let mut input = File::open(&self.output).unwrap();
        for (name, size) in [("one.png", 5), ("two.png", 6)] {
            fs::write(self.path(name), format!("old {name}")).unwrap();
            let mut entry = Entry::reserve(self.select(name)).unwrap();
            entry
                .stage(&mut input, size, &mut [0; 3], &|| Ok(()))
                .unwrap();
            files.push(entry);
        }
        record(journal.path(), &files).unwrap();
        (journal, files)
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        testing::clear();
    }
}

fn fail_second() {
    let mut seen = 0;
    testing::on("export-promote", move || {
        seen += 1;
        if seen == 2 {
            return Err(io::Error::other("second promotion"));
        }
        Ok(())
    });
}

#[test]
fn a_stream_cannot_overwrite_a_later_writer_or_leave_an_incomplete_package() {
    for existing in [true, false] {
        let b = Batch::new();
        let path = b.path("book.DOCX");
        if existing {
            fs::write(&path, b"approved").unwrap();
        }
        let result = b.select("book.DOCX").write(&b.store, &|| Ok(()), |out| {
            out.write_all(b"first batch")?;
            fs::write(&path, b"independent writer")?;
            out.write_all(b"second batch")
        });
        assert!(matches!(result, Err(Failure::Failed(e)) if replace::is_changed(&e)));
        assert_eq!(fs::read(&path).unwrap(), b"independent writer");
        let failed = b.select("book.DOCX").write(&b.store, &|| Ok(()), |out| {
            out.write_all(b"partial")?;
            Err(io::ErrorKind::StorageFull.into())
        });
        assert!(
            matches!(failed, Err(Failure::Failed(e)) if e.kind() == io::ErrorKind::StorageFull)
        );
        assert_eq!(fs::read(&path).unwrap(), b"independent writer");
        assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 3);
    }
}

#[test]
fn a_stream_accepts_cancel_only_before_replacement_starts() {
    for (point, saved) in [
        ("export-promote", false),
        ("s4-checked", true),
        ("export-installed", true),
        ("export-committed", true),
    ] {
        let b = Batch::new();
        let path = b.path("report.docx");
        fs::write(&path, b"before").unwrap();
        let stop = crate::jobs::Stop::default();
        let cancel = stop.clone();
        testing::on(point, move || {
            cancel.stop();
            Ok(())
        });
        let result = b.select("report.docx").write(
            &b.store,
            &|| crate::output::snapshot::check(&stop),
            |out| out.write_all(b"complete"),
        );
        assert!(stop.stopped(), "missed {point}");
        assert_eq!(result.is_ok(), saved, "{point}");
        if !saved {
            assert!(
                matches!(result, Err(Failure::Failed(e)) if e.kind() == io::ErrorKind::Interrupted)
            );
        }
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            if saved { "complete" } else { "before" }
        );
        assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 3);
    }
}

#[test]
fn skip_taken_names_and_keep_page_suffixes_even_on_long_unicode_stems() {
    let b = Batch::new();
    fs::write(b.path("out-001.png"), b"mine").unwrap();
    let outputs = b.publish(&|| Ok(())).unwrap();
    assert_eq!(outputs, [b.path("out-001-1.png"), b.path("out-002.png")]);
    assert_eq!(fs::read(&outputs[0]).unwrap(), b"first");
    assert_eq!(fs::read(&outputs[1]).unwrap(), b"second");
    assert_eq!(fs::read(b.path("out-001.png")).unwrap(), b"mine");
    let dest = b.select(&format!("{}.tif", "ט".repeat(125)));
    let mut reserved = BTreeSet::new();
    for suffix in ["-part-001", "-part-002"] {
        let first = dest.resolve(suffix, &mut reserved).unwrap();
        let next = dest.resolve(suffix, &mut reserved).unwrap();
        assert!(
            first
                .path
                .to_str()
                .unwrap()
                .ends_with(&format!("{suffix}.tif"))
        );
        assert!(
            next.path
                .to_str()
                .unwrap()
                .ends_with(&format!("{suffix}-1.tif"))
        );
        assert!(next.path.file_name().unwrap().to_str().unwrap().len() <= 255);
    }
}

#[test]
fn later_failure_and_cancellation_leave_no_new_file() {
    let b = Batch::new();
    fail_second();
    let Err(Failure::Failed(error)) = b.publish(&|| Ok(())) else {
        panic!("unexpected export result")
    };
    assert_eq!(error.to_string(), "second promotion");
    testing::clear();
    let first = b.path("out-001.png");
    let cancel = || {
        if first.exists() {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    };
    assert!(
        matches!(b.publish(&cancel),Err(Failure::Failed(e)) if e.kind()==io::ErrorKind::Interrupted)
    );
    assert!(!first.exists() && !b.path("out-002.png").exists());
    assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 2);
}

#[test]
fn cancellation_after_the_last_promotion_before_commit_removes_both_files() {
    let b = Batch::new();
    let last = b.path("out-002.png");
    let result = b.publish(&|| {
        if last.exists() {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    });
    assert!(matches!(result,Err(Failure::Failed(e)) if e.kind()==io::ErrorKind::Interrupted));
    assert!(!last.exists() && !b.path("out-001.png").exists());
}

#[test]
fn cancellation_on_either_side_of_commit_reports_the_bytes_left_on_disk() {
    for (point, committed) in [("export-installed", false), ("export-committed", true)] {
        let b = Batch::new();
        let path = b.path("replace.tiff");
        fs::write(&path, b"original").unwrap();
        let target = b.select("replace.tiff");
        let stop = crate::jobs::Stop::default();
        let request = stop.clone();
        testing::on(point, move || {
            request.stop();
            Ok(())
        });
        let result = target.publish(
            &b.store,
            &b.output,
            &[Part {
                suffix: String::new(),
                offset: 0,
                length: 11,
            }],
            &|| crate::output::snapshot::check(&stop),
        );
        assert!(stop.stopped(), "missed {point}");
        if committed {
            assert_eq!(result.unwrap(), std::slice::from_ref(&path));
            assert_eq!(fs::read(&path).unwrap(), b"firstsecond");
        } else {
            assert!(
                matches!(result, Err(Failure::Failed(e)) if e.kind() == io::ErrorKind::Interrupted)
            );
            assert_eq!(fs::read(&path).unwrap(), b"original");
        }
        assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 3);
        assert_eq!(
            fs::read_dir(b.store.join("export-recovery"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[test]
fn destinations_exclude_the_application_profile_even_with_a_custom_store() {
    let b = Batch::new();
    let profile = crate::application::profile_root().unwrap();
    let name = profile.join("nested").join("output.png");
    assert!(Destination::select(&name, &[], &b.store).is_err());
    assert!(Destination::select(&b.dir.path().join("output.png"), &[], &b.store).is_ok());
}

#[test]
fn a_recovery_record_cannot_adopt_an_unrelated_staging_file_as_the_original() {
    let b = Batch::new();
    let (journal, files) = b.prepare();
    let replacement = b.path("other");
    fs::write(&replacement, b"unrelated bytes").unwrap();
    fs::rename(&replacement, &files[0].temp).unwrap();
    let mut kept = Vec::new();
    assert!(files[0].settle(false, &mut kept).is_err());
    assert!(kept.is_empty());
    assert_eq!(fs::read(&files[0].temp).unwrap(), b"unrelated bytes");
    assert_eq!(fs::read(&files[0].target).unwrap(), b"old one.png");
    assert!(!files[0].backup.exists());
    drop(journal);
}

#[test]
fn a_change_after_chooser_acceptance_or_an_alias_of_the_source_is_never_overwritten() {
    let b = Batch::new();
    let single = [Part {
        suffix: String::new(),
        offset: 0,
        length: 11,
    }];
    let path = b.path("photo.png");
    let chosen = b.select("photo.png");
    fs::write(&path, b"appeared").unwrap();
    let publish = |chosen: Destination| chosen.publish(&b.store, &b.output, &single, &|| Ok(()));
    assert!(publish(chosen).is_err());
    let approved = b.select("photo.png");
    fs::write(&path, b"external update").unwrap();
    assert!(publish(approved).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"external update");
    assert_eq!(
        publish(b.select("photo.png")).unwrap(),
        std::slice::from_ref(&path)
    );
    assert_eq!(fs::read(&path).unwrap(), b"firstsecond");
    fs::hard_link(&b.output, b.path("alias.png")).unwrap();
    assert!(Destination::select(&b.path("alias.png"), &[&b.output], &b.store).is_err());
    assert!(Destination::select(&b.store.join("r1.pdf"), &[], &b.store).is_err());
}

#[test]
fn external_writer_gets_the_name_and_original_gets_a_visible_copy() {
    let b = Batch::new();
    let (journal, files) = b.prepare();
    fail_second();
    let target = files[0].target.clone();
    testing::on("export-installed", move || {
        let replacement = target.with_extension("other");
        fs::write(&replacement, b"third party")?;
        fs::rename(replacement, &target)
    });
    let result = promote(
        &files,
        journal.path(),
        CancelUntil::CommitRecord,
        &|| Ok(()),
    );
    let Err(Failure::Kept(error, kept)) = finish(&files, journal.path(), result) else {
        panic!("expected kept original")
    };
    assert_eq!(error.to_string(), "second promotion");
    assert_eq!(
        kept,
        [Kept {
            target: b.path("one.png"),
            copy: b.path("one (original).png"),
            exported: false,
        }]
    );
    assert_eq!(fs::read(&kept[0].copy).unwrap(), b"old one.png");
    assert_eq!(fs::read(b.path("one.png")).unwrap(), b"third party");
    assert_eq!(fs::read(b.path("two.png")).unwrap(), b"old two.png");
}

#[test]
fn a_failed_restore_keeps_the_old_bytes_until_the_next_owner_can_recover() {
    let b = Batch::new();
    let (journal, files) = b.prepare();
    fail_second();
    testing::on("export-restore", || {
        Err(io::Error::other("restore refused"))
    });
    let result = promote(
        &files,
        journal.path(),
        CancelUntil::CommitRecord,
        &|| Ok(()),
    );
    let Err(Failure::Recovery(error, pending)) = finish(&files, journal.path(), result) else {
        panic!("expected next start")
    };
    assert_eq!(error.to_string(), "second promotion");
    assert_eq!(pending, [b.path("one.png")]);
    assert_eq!(fs::read(&files[0].backup).unwrap(), b"old one.png");
    testing::clear();
    assert!(recover(&b.store).unwrap().is_empty());
    assert!(
        files[0].backup.exists(),
        "a live owner's batch is untouched"
    );
    // Recreate a dead owner's directory without retaining this process's owner lock.
    let abandoned = journal.path().with_file_name("evb-job-abandoned");
    fs::create_dir(&abandoned).unwrap();
    File::create_new(abandoned.join(scratch::OWNER_FILE)).unwrap();
    fs::copy(journal.path().join(PLAN), abandoned.join(PLAN)).unwrap();
    drop(journal);
    assert!(recover(&b.store).unwrap().is_empty());
    assert_eq!(fs::read(b.path("one.png")).unwrap(), b"old one.png");
    assert!(!files[0].backup.exists() && !abandoned.exists());
}

#[test]
fn recovery_undoes_only_uncommitted_batches_and_refuses_a_foreign_temp() {
    for committed in [false, true] {
        let b = Batch::new();
        let (journal, files) = b.prepare();
        if committed {
            promote(
                &files,
                journal.path(),
                CancelUntil::CommitRecord,
                &|| Ok(()),
            )
            .unwrap();
        } else {
            files[0].install().unwrap();
        }
        let abandoned = journal.path().with_file_name("evb-job-abandoned");
        fs::create_dir(&abandoned).unwrap();
        File::create_new(abandoned.join(scratch::OWNER_FILE)).unwrap();
        if committed {
            fs::write(abandoned.join(COMMIT), b"1").unwrap();
        }
        let mut bad = serde_json::to_value(&files).unwrap();
        bad[1]["temp"] = serde_json::json!(b.output);
        fs::write(abandoned.join(PLAN), serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(recover(&b.store).is_err());
        assert_eq!(fs::read(b.path("one.png")).unwrap(), b"first");
        assert_eq!(fs::read(&b.output).unwrap(), b"firstsecond");
        fs::copy(journal.path().join(PLAN), abandoned.join(PLAN)).unwrap();
        drop(journal);
        recover(&b.store).unwrap();
        recover(&b.store).unwrap();
        assert_eq!(
            fs::read(b.path("one.png")).unwrap(),
            if committed { "first" } else { "old one.png" }.as_bytes()
        );
        assert_eq!(
            fs::read(b.path("two.png")).unwrap(),
            if committed { "second" } else { "old two.png" }.as_bytes()
        );
        assert!(!abandoned.exists());
    }
}

// The same admission and journal as a real batch. The test parent terminates the
// process while it owns the journal lock, with no Rust destructors running.
#[test]
fn interrupted_batch() {
    use std::{
        env,
        process::Command,
        time::{Duration, Instant},
    };
    const CHILD: &str = "EVB_TEST_EXPORT_BATCH";
    if let Some(folder) = env::var_os(CHILD).map(PathBuf::from) {
        let store = folder.join("store");
        let target = folder.join("old.tif");
        let input = folder.join("spool");
        let old = Destination::select(&target, &[&input], &store).unwrap();
        let mut files = [
            Entry::reserve(old).unwrap(),
            Entry::reserve(
                Destination::select(&folder.join("new.tif"), &[&input], &store).unwrap(),
            )
            .unwrap(),
        ];
        let journal = OwnedScratch::create(&store.join("export-recovery")).unwrap();
        record(journal.path(), &files).unwrap();
        let mut input = File::open(input).unwrap();
        for (entry, len) in files.iter_mut().zip([5, 6]) {
            entry
                .stage(&mut input, len, &mut [0; 10], &|| Ok(()))
                .unwrap();
        }
        record(journal.path(), &files).unwrap();
        testing::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
        promote(
            &files,
            journal.path(),
            CancelUntil::CommitRecord,
            &|| Ok(()),
        )
        .unwrap();
        panic!("missed export interruption");
    }
    for at in [
        "s4-displaced",
        "export-installed",
        "export-installed#2",
        "export-committed",
    ] {
        let b = Batch::new();
        let marker = b.path("paused");
        fs::write(b.path("old.tif"), b"old").unwrap();
        fs::write(b.path(".0123456789abcdef.tmp"), b"unrelated").unwrap();
        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "output::publication::tests::interrupted_batch"])
            .env(CHILD, b.dir.path().canonicalize().unwrap())
            .env(testing::PAUSE_ENV, at)
            .env(testing::MARKER_ENV, &marker)
            .spawn()
            .unwrap();
        let end = Instant::now() + Duration::from_secs(30);
        while !marker.exists() && Instant::now() < end {
            assert!(
                child.try_wait().unwrap().is_none(),
                "child exited before {at}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(marker.exists(), "did not reach {at}");
        let installed = at == "export-committed";
        for _ in 0..2 {
            assert!(recover(&b.store).unwrap().is_empty());
            assert_eq!(
                fs::read(b.path("old.tif")).unwrap(),
                if installed {
                    b"first".as_slice()
                } else {
                    b"old"
                }
            );
            if installed {
                assert_eq!(fs::read(b.path("new.tif")).unwrap(), b"second");
            } else {
                assert!(!b.path("new.tif").exists());
            }
            assert_eq!(
                fs::read(b.path(".0123456789abcdef.tmp")).unwrap(),
                b"unrelated"
            );
            assert_eq!(
                fs::read_dir(b.path("store/export-recovery"))
                    .unwrap()
                    .count(),
                0
            );
            assert_eq!(
                fs::read_dir(b.dir.path()).unwrap().count(),
                5 + usize::from(installed)
            );
        }
    }
}

/// Another program changes the approved file while the export is made, and puts its size and time back.
#[test]
fn an_approved_file_changed_without_a_trace_is_kept_and_named() {
    for (crash, has_change_time) in [(false, true), (true, true), (false, false), (true, false)] {
        let b = Batch::new();
        let path = b.path("book.docx");
        fs::write(&path, b"approved").unwrap();
        if !has_change_time {
            testing::on("change-time", || Err(io::Error::other(drill::Forced)));
        }
        let chosen = b.select("book.docx");
        let change = || {
            // The system's clock for the last change moves in steps of some milliseconds.
            std::thread::sleep(std::time::Duration::from_millis(50));
            change_unseen(&path, b"other's!")
        };
        let copy = b.path("book (original).docx");
        if crash {
            // The commit record is written, and the process ends before the cleanup.
            let journal = OwnedScratch::create(&b.store.join("export-recovery")).unwrap();
            let mut files = [Entry::reserve(chosen).unwrap()];
            files[0].write(|file| file.write_all(b"complete")).unwrap();
            record(journal.path(), &files).unwrap();
            change().unwrap();
            promote(&files, journal.path(), CancelUntil::Replacement, &|| Ok(())).unwrap();
            let read: Vec<Entry> =
                serde_json::from_slice(&fs::read(journal.path().join(PLAN)).unwrap()).unwrap();
            let mut kept = Vec::new();
            read[0].settle(true, &mut kept).unwrap();
            assert_eq!(kept[0].copy, copy);
        } else {
            let result = chosen.write(&b.store, &|| Ok(()), |out| {
                change()?;
                out.write_all(b"complete")
            });
            let Err(failure) = result else {
                panic!("the reader was not told")
            };
            assert!(matches!(&failure, Failure::Kept(_, kept) if kept[0].copy == copy));
            let line = failure
                .report(&crate::shell::catalog::Strings::default())
                .line;
            assert!(
                line.starts_with("Saved.") && line.contains("book (original).docx"),
                "{line}"
            );
        }
        testing::clear();
        assert_eq!(fs::read(&path).unwrap(), b"complete");
        assert_eq!(fs::read(&copy).unwrap(), b"other's!");
    }
}

/// Writes over the file at `path` and puts its size and time back.
fn change_unseen(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let fact = witness::path_fact(path)?;
    let mut file = OpenOptions::new().write(true).open(path)?;
    let modified = file.metadata()?.modified()?;
    file.write_all(bytes)?;
    file.set_modified(modified)?;
    drop(file);
    assert_eq!(witness::path_fact(path)?, fact);
    Ok(())
}

/// The replacement gives both files another id. With `changes`, the replaced one also gets other bytes.
fn renumber_on_replace(folder: &Path, changes: bool) {
    testing::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
    let folder = folder.to_owned();
    testing::on("s4-displaced", move || {
        for entry in fs::read_dir(&folder)? {
            let hidden = entry?.path();
            if hidden.extension().is_none_or(|kind| kind != "tmp") {
                continue;
            }
            let modified = fs::metadata(&hidden)?.modified()?;
            let mut bytes = fs::read(&hidden)?;
            if changes && bytes == b"approved" {
                bytes = b"other's!".into();
            }
            let next = hidden.with_extension("next");
            fs::write(&next, bytes)?;
            let file = OpenOptions::new().write(true).open(&next)?;
            file.set_modified(modified)?;
            drop(file);
            fs::rename(next, hidden)?;
        }
        Ok(())
    });
}

/// On FAT under Windows and on some shares a move gives a file another id. The content decides then.
#[test]
fn a_move_that_gives_another_id_is_no_change_of_the_file() {
    for (has_change_time, renumbers, changes) in [
        (false, false, false),
        (false, true, false),
        (false, true, true),
        (true, true, false),
        (true, true, true),
    ] {
        let b = Batch::new();
        let path = b.path("book.docx");
        fs::write(&path, b"approved").unwrap();
        if !has_change_time {
            testing::on("change-time", || Err(io::Error::other(drill::Forced)));
        }
        if renumbers {
            renumber_on_replace(path.parent().unwrap(), changes);
        }
        let result = b
            .select("book.docx")
            .write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
        testing::clear();
        assert_eq!(fs::read(&path).unwrap(), b"complete");
        let copy = b.path("book (original).docx");
        if changes {
            assert!(matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported));
            assert_eq!(fs::read(&copy).unwrap(), b"other's!");
        } else {
            result.unwrap();
            assert!(!copy.exists());
        }
    }
}

/// Writes over the file as `change_unseen` does, but puts every time back that Windows lets it set, the last change too.
#[cfg(windows)]
fn change_and_restore_all_times(path: &Path) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx, SetFileInformationByHandle,
    };
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let size = size_of::<FILE_BASIC_INFO>() as u32;
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    let at = std::ptr::from_mut(&mut info).cast();
    if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileBasicInfo, at, size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    file.write_all(b"other's!")?;
    let at = std::ptr::from_ref(&info).cast();
    if unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileBasicInfo, at, size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// What the time of the last change does on each volume: `EVB_REVIEW_VOLUMES` is `name=folder` pairs, `;` between.
/// Only the first, the system's own volume, must show every change.
#[test]
fn review_change_time_on_volumes() {
    let own = tempfile::tempdir().unwrap();
    let mut volumes = vec![("own".to_owned(), own.path().to_owned())];
    if let Ok(more) = std::env::var("EVB_REVIEW_VOLUMES") {
        volumes.extend(more.split(';').filter_map(|pair| {
            let (name, path) = pair.split_once('=')?;
            Some((name.to_owned(), PathBuf::from(path)))
        }));
    }
    let store = tempfile::tempdir().unwrap();
    let wait = || std::thread::sleep(std::time::Duration::from_millis(50));
    let mut bad = 0;
    for (volume, dir) in volumes {
        let path = dir.join("book.docx");
        let approval = || witness::approval(&path).unwrap().unwrap();
        fs::write(&path, b"approved").unwrap();
        let first = approval();
        eprintln!("CHANGE {volume}: approval {first}");
        // Nobody touches the file: neither a reader nor a scanner may change the answer.
        let mut quiet = true;
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(250));
            fs::read(&path).unwrap();
            quiet &= approval() == first;
        }
        let seen = |what: &str, change: &dyn Fn() -> io::Result<()>| {
            fs::write(&path, b"approved").unwrap();
            let (before, fact) = (approval(), witness::path_fact(&path).unwrap());
            wait();
            let done = change();
            let (after, same) = (approval(), witness::path_fact(&path).unwrap() == fact);
            eprintln!(
                "CHANGE {volume}: {what}: done={done:?} metadata_same={same} seen={}",
                after != before
            );
            after != before
        };
        let write = seen("write, modification time put back", &|| {
            change_unseen(&path, b"other's!")
        });
        // The program still has the file open when the export looks.
        fs::write(&path, b"approved").unwrap();
        let before = approval();
        wait();
        let mut open = OpenOptions::new().write(true).open(&path).unwrap();
        let modified = open.metadata().unwrap().modified().unwrap();
        open.write_all(b"other's!").unwrap();
        open.set_modified(modified).unwrap();
        let while_open = approval() != before;
        drop(open);
        eprintln!(
            "CHANGE {volume}: write, file still open: seen={while_open}, after close: seen={}",
            approval() != before
        );
        seen("read-only flag only", &|| {
            let mut rights = fs::metadata(&path)?.permissions();
            rights.set_readonly(true);
            fs::set_permissions(&path, rights.clone())?;
            #[allow(clippy::permissions_set_readonly_false)]
            rights.set_readonly(false);
            fs::set_permissions(&path, rights)
        });
        #[cfg(windows)]
        seen("write, every time put back", &|| {
            change_and_restore_all_times(&path)
        });
        let mut kept = Vec::new();
        for changed in [false, true] {
            fs::write(&path, b"approved").unwrap();
            let chosen = Destination::select(
                &fsio::resolve_destination(&path).unwrap(),
                &[],
                store.path(),
            )
            .unwrap();
            wait();
            let result = chosen.write(store.path(), &|| Ok(()), |out| {
                if changed {
                    change_unseen(&path, b"other's!")?;
                }
                out.write_all(b"complete")
            });
            let told = match &result {
                Ok(()) => "saved".to_owned(),
                Err(Failure::Kept(_, kept)) => format!("kept {:?}", kept[0].copy.file_name()),
                Err(other) => format!("{other:?}"),
            };
            let copies: Vec<_> = fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|other| {
                    !other
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("._")
                })
                .filter(|other| *other != path && other.is_file())
                .collect();
            eprintln!(
                "CHANGE {volume}: export, changed={changed}: {told}, file={:?}, beside={copies:?}",
                String::from_utf8_lossy(&fs::read(&path).unwrap())
            );
            kept.push(copies.len());
            for copy in copies {
                fs::remove_file(copy).unwrap();
            }
        }
        eprintln!("CHANGE {volume}: untouched stays the same={quiet}");
        assert!(quiet, "an untouched file looked changed");
        assert!(write || first.ends_with("unknown"), "{volume}");
        bad += usize::from(kept != [0, 1]);
    }
    assert_eq!(bad, 0, "exports that kept nothing or a copy too many");
}

/// The process ends at each point of an export that gave its files another id. The next start settles it.
#[test]
fn an_interrupted_export_with_another_id_is_settled_at_the_next_start() {
    for (stop, is_remounted) in [
        ("export-installed", false),
        ("export-committed", false),
        ("export-installed", true),
        ("export-committed", true),
    ] {
        let b = Batch::new();
        let path = b.path("book.docx");
        fs::write(&path, b"approved").unwrap();
        let journal = OwnedScratch::create(&b.store.join("export-recovery")).unwrap();
        let mut files = [Entry::reserve(b.select("book.docx")).unwrap()];
        files[0].write(|file| file.write_all(b"complete")).unwrap();
        record(journal.path(), &files).unwrap();
        renumber_on_replace(path.parent().unwrap(), false);
        testing::on(stop, || Err(io::Error::other("the end")));
        let until = CancelUntil::Replacement;
        assert!(promote(&files, journal.path(), until, &|| Ok(())).is_err());
        testing::clear();
        let abandoned = journal.path().with_file_name("evb-job-abandoned");
        fs::create_dir(&abandoned).unwrap();
        File::create_new(abandoned.join(scratch::OWNER_FILE)).unwrap();
        for name in [PLAN, COMMIT] {
            if journal.path().join(name).exists() {
                fs::copy(journal.path().join(name), abandoned.join(name)).unwrap();
            }
        }
        drop(journal);
        if is_remounted {
            // The volume had another number when the record was written.
            let device = files[0].device;
            let plan = fs::read_to_string(abandoned.join(PLAN)).unwrap();
            let plan = plan
                .replace(&format!(":{device}:"), ":77:")
                .replace(&format!("\"device\":{device},"), "\"device\":77,");
            assert!(plan.contains("\"device\":77,") && plan.contains(":77:"));
            fs::write(abandoned.join(PLAN), plan).unwrap();
        }
        assert!(recover(&b.store).unwrap().is_empty(), "{stop}");
        assert!(!abandoned.exists());
        let expected: &[u8] = if stop == "export-committed" {
            b"complete"
        } else {
            b"approved"
        };
        assert_eq!(fs::read(&path).unwrap(), expected, "{stop}");
        // The file, the store and the spool.
        assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 3, "{stop}");
    }
}

/// Another program writes over the first export before the batch fails, and puts its size and time back.
#[test]
fn an_export_changed_without_a_trace_survives_the_rollback() {
    for has_change_time in [true, false] {
        let b = Batch::new();
        let (journal, files) = b.prepare();
        if !has_change_time {
            testing::on("change-time", || Err(io::Error::other(drill::Forced)));
        }
        fail_second();
        let target = files[0].target.clone();
        testing::on("export-installed", move || change_unseen(&target, b"other"));
        let until = CancelUntil::CommitRecord;
        let result = promote(&files, journal.path(), until, &|| Ok(()));
        let Err(Failure::Kept(_, kept)) = finish(&files, journal.path(), result) else {
            panic!("the reader was not told")
        };
        assert_eq!(fs::read(b.path("one.png")).unwrap(), b"other");
        assert_eq!(kept[0].copy, b.path("one (original).png"));
        assert_eq!(fs::read(&kept[0].copy).unwrap(), b"old one.png");
        assert_eq!(fs::read(b.path("two.png")).unwrap(), b"old two.png");
    }
}

/// Another program writes into the replaced file before it is removed.
#[test]
fn a_replaced_file_changed_before_its_removal_is_kept() {
    let b = Batch::new();
    let path = b.path("book.docx");
    fs::write(&path, b"approved").unwrap();
    let folder = path.parent().unwrap().to_owned();
    testing::on("export-committed", move || {
        for entry in fs::read_dir(&folder)? {
            let hidden = entry?.path();
            if hidden.extension().is_some_and(|kind| kind == "tmp") {
                change_unseen(&hidden, b"other's!")?;
            }
        }
        Ok(())
    });
    let result = b
        .select("book.docx")
        .write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
    assert!(matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported));
    assert_eq!(fs::read(&path).unwrap(), b"complete");
    assert_eq!(
        fs::read(b.path("book (original).docx")).unwrap(),
        b"other's!"
    );
}

#[cfg(unix)]
#[test]
fn a_share_without_a_full_sync_takes_an_export_and_a_disk_error_stops_it() {
    let batch = Batch::new();
    let first = batch.path("out-001.png");
    fs::write(&first, b"old").unwrap();
    testing::full_sync_answers(testing::EIO);
    assert!(batch.publish(&|| Ok(())).is_err());
    assert_eq!(fs::read(&first).unwrap(), b"old");
    assert!(!batch.path("out-002.png").exists());
    fs::remove_file(&first).unwrap();

    testing::full_sync_answers(testing::ENOTSUP);
    let written = batch.publish(&|| Ok(())).unwrap();
    assert_eq!(fs::read(&written[0]).unwrap(), b"first");
    assert_eq!(fs::read(&written[1]).unwrap(), b"second");
}

/// The volume answers a swap with success, but renames over the replaced file. A batch that fails later then
/// leaves this export where it is: without it the reader has neither version.
#[cfg(unix)]
#[test]
fn an_export_whose_swap_lost_the_replaced_file_stays() {
    for fails in [false, true] {
        let b = Batch::new();
        let path = b.path("book.docx");
        fs::write(&path, b"approved").unwrap();
        testing::swap_renames_over(&path);
        if fails {
            testing::on("export-installed", || Err(io::Error::other("full")));
        }
        let result = b
            .select("book.docx")
            .write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
        testing::clear();
        assert_eq!(result.is_err(), fails);
        assert_eq!(fs::read(&path).unwrap(), b"complete");
        // The file, the store and the spool.
        assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 3);
    }
}

/// Another program changes the file between the reader's choice and the export, and puts its size and time back.
#[test]
fn a_chosen_file_changed_without_a_trace_before_the_export_is_kept() {
    for has_change_time in [true, false] {
        let b = Batch::new();
        let path = b.path("book.docx");
        fs::write(&path, b"approved").unwrap();
        if !has_change_time {
            testing::on("change-time", || Err(io::Error::other(drill::Forced)));
        }
        let chosen = b.select("book.docx");
        std::thread::sleep(std::time::Duration::from_millis(50));
        change_unseen(&path, b"other's!").unwrap();
        let result = chosen.write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
        testing::clear();
        assert!(matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported));
        assert_eq!(fs::read(&path).unwrap(), b"complete");
        assert_eq!(
            fs::read(b.path("book (original).docx")).unwrap(),
            b"other's!"
        );
    }
}

/// Another program writes to the new name before the export is done: that is no success, and its file stays.
#[test]
fn an_export_replaced_before_it_is_done_is_no_success() {
    for (point, bytes) in [
        ("export-installed", b"other's!".as_slice()),
        ("export-committed", b"other's!"),
        ("export-committed", b"another length"),
    ] {
        let b = Batch::new();
        let path = b.path("book.docx");
        let target = path.clone();
        testing::on(point, move || fs::write(&target, bytes));
        let result = b
            .select("book.docx")
            .write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
        testing::clear();
        assert!(matches!(result, Err(Failure::Failed(error)) if replace::is_changed(&error)));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        // The file, the store and the spool.
        assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 3);
    }
}

/// Another program writes into the staged export, and puts its size and time back.
#[test]
fn a_staged_export_changed_without_a_trace_is_not_removed() {
    let b = Batch::new();
    let (_journal, files) = b.prepare();
    change_unseen(&files[0].temp, b"other").unwrap();
    assert!(files[0].settle(false, &mut Vec::new()).is_err());
    assert_eq!(fs::read(&files[0].temp).unwrap(), b"other");
    assert_eq!(fs::read(&files[0].target).unwrap(), b"old one.png");
}
