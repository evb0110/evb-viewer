use super::*;
use crate::store::drill::testing;
use std::collections::BTreeMap;
#[cfg(unix)]
use std::{cell::Cell, rc::Rc};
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
        self.prepare_as("one.png")
    }
    fn prepare_as(&self, first: &str) -> (OwnedScratch, Vec<Entry>) {
        let journal = OwnedScratch::create(&self.store.join("export-recovery")).unwrap();
        let mut files = Vec::new();
        let mut input = File::open(&self.output).unwrap();
        for (name, size) in [(first, 5), ("two.png", 6)] {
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

pub(crate) fn recover<'a>(roots: impl IntoIterator<Item = &'a Path>) -> Recovered {
    let (mut found, groups) = pending(roots);
    for records in groups.into_values() {
        found.extend(settle(records, ()));
    }
    found
}

impl Recovered {
    pub(crate) fn notices(&self, strings: &crate::shell::catalog::Strings) -> Vec<String> {
        self.messages(strings)
            .into_iter()
            .map(|(text, _)| text)
            .collect()
    }

    /// These file-level tests simulate dismissal of every notice.
    pub(crate) fn told(&self) {
        for (_, receipt) in self.messages(&crate::shell::catalog::Strings::default()) {
            if let Some(receipt) = receipt {
                let _ = receipt.acknowledge();
            }
        }
        self.told_problems();
    }
}

/// The originals kept while every record under `store` was settled.
fn settled(store: &Path) -> Vec<Kept> {
    let recovered = recover([store]);
    assert!(recovered.problems.is_empty(), "{:?}", recovered.problems);
    recovered.told();
    recovered.kept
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
fn partial_word_files_use_a_free_sibling_only_when_replacing() {
    for existing in [false, true] {
        let b = Batch::new();
        let target = b.path("book.docx");
        if existing {
            fs::write(&target, b"complete").unwrap();
        }
        let taken = b.path("book (incomplete).docx");
        fs::write(&taken, b"other").unwrap();
        let (_, saved) = b
            .select("book.docx")
            .write_document(&b.store, &|| Ok(()), |file| {
                file.write_all(b"partial")?;
                Ok(true)
            })
            .unwrap();
        if existing {
            assert_eq!(fs::read(&target).unwrap(), b"complete");
            assert_eq!(saved, b.path("book (incomplete)-1.docx"));
        } else {
            assert_eq!(saved, target);
        }
        assert_eq!(fs::read(saved).unwrap(), b"partial");
        assert_eq!(fs::read(taken).unwrap(), b"other");
    }
}

#[test]
fn a_late_writer_at_the_incomplete_name_is_never_replaced() {
    let b = Batch::new();
    fs::write(b.path("book.docx"), b"complete").unwrap();
    let sibling = b.path("book (incomplete).docx");
    testing::on("export-promote", move || fs::write(&sibling, b"late"));
    let result = b
        .select("book.docx")
        .write_document(&b.store, &|| Ok(()), |file| {
            file.write_all(b"partial")?;
            Ok(true)
        });
    assert!(result.is_err());
    assert_eq!(fs::read(b.path("book.docx")).unwrap(), b"complete");
    assert_eq!(fs::read(b.path("book (incomplete).docx")).unwrap(), b"late");
}

#[test]
fn a_partial_sibling_that_cannot_be_installed_keeps_the_original() {
    let b = Batch::new();
    fs::write(b.path("book.docx"), b"complete").unwrap();
    testing::on("export-promote", || Err(io::ErrorKind::StorageFull.into()));
    let result = b
        .select("book.docx")
        .write_document(&b.store, &|| Ok(()), |file| {
            file.write_all(b"partial")?;
            Ok(true)
        });
    assert!(result.is_err());
    assert_eq!(fs::read(b.path("book.docx")).unwrap(), b"complete");
    assert!(!b.path("book (incomplete).docx").exists());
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
fn a_cancelled_verification_stops_reading_and_cleans_the_stage() {
    let b = Batch::new();
    let path = b.path("report.pdf");
    let read = std::cell::Cell::new(0);
    testing::take_read();
    let size = 9 * 1024 * 1024;
    let result = b.select("report.pdf").write(
        &b.store,
        &|| {
            let seen = testing::take_read();
            if seen != 0 {
                read.set(seen);
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        },
        |out| {
            testing::take_read();
            out.set_len(size)
        },
    );
    assert!(matches!(result, Err(Failure::Failed(e)) if e.kind() == io::ErrorKind::Interrupted));
    assert!(
        read.get() > 0 && read.get() < size,
        "verified {} of {size} bytes",
        read.get()
    );
    assert!(!path.exists());
    assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 2);
    assert!(settled(&b.store).is_empty());
}

#[test]
fn stopping_during_staging_does_not_reread_the_original() {
    let b = Batch::new();
    let path = b.path("report.pdf");
    fs::write(&path, b"original").unwrap();
    let stop = crate::jobs::Stop::default();
    let result =
        b.select("report.pdf")
            .write(&b.store, &|| crate::output::snapshot::check(&stop), |out| {
                out.write_all(b"partial")?;
                testing::take_read();
                stop.stop();
                Ok(())
            });
    assert!(matches!(result, Err(Failure::Failed(e)) if e.kind() == io::ErrorKind::Interrupted));
    assert_eq!(testing::take_read(), 0);
    assert_eq!(fs::read(path).unwrap(), b"original");
    assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 3);
}

#[test]
fn stopping_after_a_failed_create_prevents_the_next_attempt() {
    let attempts = [
        #[cfg(windows)]
        "move-write-through",
        "move-hard-link",
        "move-exclusive-rename",
        "move-reserved",
    ];
    for (index, point) in attempts.into_iter().enumerate() {
        let b = Batch::new();
        let stop = crate::jobs::Stop::default();
        let unsupported = || Err(io::ErrorKind::Unsupported.into());
        for step in &attempts[..index] {
            testing::on(step, unsupported);
        }
        let cancel = stop.clone();
        testing::on(point, move || {
            cancel.stop();
            if point == "move-reserved" {
                Ok(())
            } else {
                unsupported()
            }
        });
        let result = b.select("report.pdf").write(
            &b.store,
            &|| crate::output::snapshot::check(&stop),
            |out| out.write_all(b"complete"),
        );
        assert!(stop.stopped(), "missed {point}");
        let path = b.path("report.pdf");
        if point == "move-reserved" {
            result.unwrap();
            assert_eq!(fs::read(path).unwrap(), b"complete");
        } else {
            assert!(
                matches!(result, Err(Failure::Failed(e)) if e.kind() == io::ErrorKind::Interrupted),
                "{point}"
            );
            assert!(!path.exists());
        }
    }
}

#[test]
fn a_stream_accepts_cancel_only_before_replacement_starts() {
    for (point, saved) in [
        ("export-promote", false),
        ("s4-checked", false),
        ("s4-displace", false),
        ("s4-displaced", true),
        ("export-installed", true),
        ("export-committed", true),
    ] {
        let b = Batch::new();
        let path = b.path("report.docx");
        fs::write(&path, b"before").unwrap();
        let stop = crate::jobs::Stop::default();
        let cancel = stop.clone();
        if matches!(point, "s4-displace" | "s4-displaced") {
            testing::on("s4-exchange", || Err(io::ErrorKind::Unsupported.into()));
        }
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
fn what_is_made_of_a_whiteboard_may_lie_beside_it_and_nowhere_else_in_the_profile() {
    let b = Batch::new();
    let profile = crate::application::profile_root().unwrap();
    let boards = profile.join(crate::whiteboard::WHITEBOARD_DIRECTORY_NAME);
    let allowed = |path: PathBuf| Destination::select(&path, &[], &b.store).is_ok();
    assert!(allowed(boards.join("drawing.png")));
    assert!(!allowed(boards.clone()));
    assert!(!allowed(boards.join("nested").join("drawing.png")));
    assert!(!allowed(boards.join("..").join("settings.png")));
    assert!(!allowed(profile.join("settings.png")));
    let store_in_boards = Destination::select(&boards.join("a.png"), &[], &boards);
    assert!(store_in_boards.is_err());
}

/// Board A can be open with strokes that are not saved. An export of board B onto it destroyed them.
#[test]
fn an_export_never_takes_the_place_of_a_whiteboard() {
    let b = Batch::new();
    let boards = crate::application::profile_root()
        .unwrap()
        .join(crate::whiteboard::WHITEBOARD_DIRECTORY_NAME);
    fs::create_dir_all(&boards).unwrap();
    let board = boards.join("Whiteboard 1999-01-02 03.04.pdf");
    fs::write(&board, b"%PDF-1.7 open with strokes").unwrap();
    let source = boards.join("Whiteboard 1999-01-02 03.05.pdf");
    let select = |path: &Path| Destination::select(path, &[&source], &b.store);
    let refused = |path: &Path| match select(path) {
        Ok(_) => false,
        Err(error) => {
            assert!(guard::is_whiteboard_refusal(&error), "{path:?}: {error}");
            let strings = crate::shell::catalog::Strings::default();
            assert!(
                Failure::Failed(error)
                    .notice(&strings)
                    .contains("whiteboard")
            );
            true
        }
    };
    assert!(refused(&board));
    assert!(refused(&boards.join("whiteboard 1999-01-02 03.04.PDF")));
    assert!(
        refused(&boards.join("Whiteboard 1999-01-02 03.04 (2).pdf")),
        "a free name"
    );
    // The same file under a name that is not the pattern's.
    let alias = boards.join("evb-test-alias.pdf");
    let _ = fs::remove_file(&alias);
    fs::hard_link(&board, &alias).unwrap();
    assert!(refused(&alias));
    fs::remove_file(&alias).unwrap();
    // What is made of a drawing keeps its place beside it, also a second time.
    fs::write(&alias, b"%PDF-1.7 exported before").unwrap();
    for name in [
        "evb-test-alias.pdf",
        "Whiteboard 1999-01-02 03.04.png",
        "Whiteboard 1999-01-02 03.04 copy.pdf",
    ] {
        assert!(select(&boards.join(name)).is_ok(), "{name}");
    }
    assert_eq!(fs::read(&board).unwrap(), b"%PDF-1.7 open with strokes");
    fs::remove_file(alias).unwrap();
    fs::remove_file(board).unwrap();
}

#[test]
fn an_interrupted_export_names_a_renumbered_partial_file_without_removing_it() {
    let b = Batch::new();
    let folder = b.store.join("export-recovery/evb-job-abandoned");
    fs::create_dir_all(&folder).unwrap();
    File::create_new(folder.join(scratch::OWNER_FILE)).unwrap();
    let mut entry = Entry::reserve(b.select("new.png")).unwrap();
    fs::write(&entry.temp, b"partial or unrelated").unwrap();
    // The plan was written for an empty file. FAT may renumber it on first write.
    entry.inode = witness::path_stat(&entry.temp)
        .unwrap()
        .unwrap()
        .ino
        .wrapping_add(1);
    record(&folder, std::slice::from_ref(&entry)).unwrap();
    let recovered = recover([b.store.as_path()]);
    let notices = recovered.notices(&crate::shell::catalog::Strings::default());
    assert_eq!(fs::read(&entry.temp).unwrap(), b"partial or unrelated");
    assert!(!entry.target.exists());
    let hidden = entry.temp.file_name().unwrap().to_string_lossy();
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains(hidden.as_ref())),
        "{notices:?}"
    );
}

#[test]
fn a_recovery_record_cannot_adopt_an_unrelated_staging_file_as_the_original() {
    let b = Batch::new();
    let (journal, files) = b.prepare();
    let replacement = b.path("other");
    fs::write(&replacement, b"unrelated bytes").unwrap();
    fs::rename(&replacement, &files[0].temp).unwrap();
    let mut kept = Vec::new();
    assert!(
        files[0]
            .settle(&Looks::default(), false, &mut kept, None)
            .is_err()
    );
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
    let refuses_any = |inputs: &[&Path], target: &str| {
        let chosen = Destination::select(&b.path(target), inputs, &b.store);
        chosen.is_err_and(|error| error.to_string() == "The output cannot replace its source")
    };
    let refuses = |input: &Path, target: &str| refuses_any(&[input], target);
    // `photo.png` has the bytes of the source now, and they alone decide without file ids.
    fs::write(&path, b"other bytes").unwrap();
    for has_ids in [true, false] {
        if !has_ids {
            testing::no_file_ids();
        }
        assert!(refuses(&b.output, "alias.png"));
        assert!(refuses(&path, "photo.png"));
        assert!(!refuses(&b.output, "photo.png") && !refuses(&b.output, "free.png"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let link = b.dir.path().join("link");
            let _ = fs::remove_file(&link);
            symlink(b.path("photo.png"), &link).unwrap();
            assert!(refuses(&link, "photo.png") && !refuses(&link, "alias.png"));
            let closed = b.path("closed.png");
            fs::write(&closed, b"other bytes").unwrap();
            fs::set_permissions(&closed, PermissionsExt::from_mode(0o000)).unwrap();
            if File::open(&closed).is_err() {
                assert!(Destination::select(&closed, &[&b.output], &b.store).is_err());
                // The original cannot be read any more, and the export is made from the working copy.
                let inputs = [closed.as_path(), &b.output];
                assert!(!refuses_any(&inputs, "free.png"));
                assert!(refuses_any(&inputs, "photo.png"));
            }
        }
        let _ = fs::remove_file(b.path("closed.png"));
    }
    testing::clear();
    assert!(Destination::select(&b.store.join("r1.pdf"), &[], &b.store).is_err());
}

/// The source comes to the chosen name right after the look at it.
#[test]
fn a_file_that_appears_while_the_name_is_chosen_is_not_approved() {
    let b = Batch::new();
    let source = fs::read(&b.output).unwrap();
    let path = b.path("photo.png");
    for was_there in [false, true] {
        if was_there {
            fs::write(&path, b"other bytes").unwrap();
        }
        let (from, to) = (b.output.clone(), path.clone());
        testing::on("export-chosen", move || {
            let _ = fs::remove_file(&to);
            fs::hard_link(&from, &to)
        });
        let chosen = Destination::select(&path, &[&b.output], &b.store);
        testing::clear();
        assert_eq!(chosen.is_err(), was_there);
        if let Ok(chosen) = chosen {
            assert!(!chosen.existed());
            let single = [Part {
                suffix: String::new(),
                offset: 0,
                length: 11,
            }];
            let published = chosen.publish(&b.store, &b.output, &single, &|| Ok(()));
            assert!(published.is_err());
        }
        assert_eq!(fs::read(&path).unwrap(), source);
        assert_eq!(fs::read(&b.output).unwrap(), source);
        fs::remove_file(&path).unwrap();
    }
}

#[test]
fn external_writer_gets_the_name_and_original_gets_a_visible_copy() {
    for has_ids in [true, false] {
        let b = Batch::new();
        if !has_ids {
            testing::no_file_ids();
        }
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
                receipt: None,
            }]
        );
        assert_eq!(fs::read(&kept[0].copy).unwrap(), b"old one.png");
        assert_eq!(fs::read(b.path("one.png")).unwrap(), b"third party");
        assert_eq!(fs::read(b.path("two.png")).unwrap(), b"old two.png");
    }
}

#[test]
fn an_export_on_a_volume_without_file_ids_leaves_only_its_files() {
    let b = Batch::new();
    testing::no_file_ids();
    let (journal, files) = b.prepare();
    let result = promote(
        &files,
        journal.path(),
        CancelUntil::CommitRecord,
        &|| Ok(()),
    );
    assert!(finish(&files, journal.path(), result).is_ok());
    let mut names = fsio::list(b.dir.path()).unwrap();
    names.sort();
    assert_eq!(names, ["one.png", "spool", "store", "two.png"]);
    assert_eq!(fs::read(b.path("one.png")).unwrap(), b"first");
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
    assert!(settled(&b.store).is_empty());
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
    assert!(settled(&b.store).is_empty());
    assert_eq!(fs::read(b.path("one.png")).unwrap(), b"old one.png");
    assert!(!files[0].backup.exists() && !abandoned.exists());
}

/// A batch whose owner died after it installed its first file.
fn abandoned() -> (Batch, Vec<Entry>, PathBuf) {
    abandoned_as("one.png")
}

fn abandoned_as(first: &str) -> (Batch, Vec<Entry>, PathBuf) {
    let batch = Batch::new();
    let (journal, files) = batch.prepare_as(first);
    files[0].install(&|| Ok(())).unwrap();
    assert_eq!(fs::read(batch.path(first)).unwrap(), b"first");
    let folder = journal.path().with_file_name("evb-job-abandoned");
    fs::create_dir(&folder).unwrap();
    File::create_new(folder.join(scratch::OWNER_FILE)).unwrap();
    fs::copy(journal.path().join(PLAN), folder.join(PLAN)).unwrap();
    (batch, files, folder)
}

#[test]
fn a_crash_after_both_installs_keeps_both_outputs_and_the_original() {
    let b = Batch::new();
    let cut = Cut::new(b.dir.path().to_owned(), &b.store, "export-installed#2");
    for _ in 0..2 {
        settled(&b.store);
        assert_eq!(cut.files(), cut.settled_without_contents());
    }
}

#[test]
fn a_crash_after_commit_keeps_no_extra_copy_of_an_approved_original() {
    let b = Batch::new();
    let cut = Cut::new(b.dir.path().to_owned(), &b.store, "export-committed");
    settled(&b.store);
    assert_eq!(cut.files(), cut.settled());
}

#[test]
fn a_later_successful_export_of_the_same_bytes_stays_in_place() {
    let (b, files, _) = abandoned();
    let target = &files[0].target;
    let other = b.dir.path().join("other-store");
    Destination::select(target, &[&b.output], &other)
        .unwrap()
        .write(&other, &|| Ok(()), |out| out.write_all(b"first"))
        .unwrap();
    let later = witness::path_fact(target).unwrap();
    assert_ne!(later, files[0].staged);
    settled(&b.store);
    assert_eq!(witness::path_fact(target).unwrap(), later);
    assert_eq!(
        fs::read(b.path("one (original).png")).unwrap(),
        b"old one.png"
    );
}

#[cfg(any(target_os = "linux", target_vendor = "apple"))]
#[test]
fn an_original_exchanged_for_identical_bytes_survives_a_later_writer() {
    let b = Batch::new();
    let target = b.path("one.png");
    fs::write(&target, b"same").unwrap();
    let original = witness::path_fact(&target).unwrap();
    let mut file = Entry::reserve(b.select("one.png")).unwrap();
    file.write(&|| Ok(()), |out| out.write_all(b"same"))
        .unwrap();
    let folder = b.store.join("export-recovery/evb-job-abandoned");
    fs::create_dir_all(&folder).unwrap();
    File::create_new(folder.join(scratch::OWNER_FILE)).unwrap();
    record(&folder, std::slice::from_ref(&file)).unwrap();
    assert!(matches!(
        replace::exchange(&file.temp, &target, &|| Ok(())),
        Ok(replace::Exchange::Swapped)
    ));
    assert_eq!(witness::path_fact(&file.temp).unwrap(), original);
    fs::write(b.path("later"), b"later").unwrap();
    fs::rename(b.path("later"), &target).unwrap();
    settled(&b.store);
    assert_eq!(fs::read(target).unwrap(), b"later");
    assert_eq!(
        witness::path_fact(&b.path("one (original).png")).unwrap(),
        original
    );
}

#[test]
fn bytes_added_to_an_empty_reservation_are_not_ours_to_delete() {
    let b = Batch::new();
    let folder = b.store.join("export-recovery/evb-job-abandoned");
    fs::create_dir_all(&folder).unwrap();
    File::create_new(folder.join(scratch::OWNER_FILE)).unwrap();
    let file = Entry::reserve(b.select("new.png")).unwrap();
    record(&folder, std::slice::from_ref(&file)).unwrap();
    fs::write(&file.temp, b"another writer").unwrap();
    let result = recover([b.store.as_path()]);
    assert_eq!(fs::read(&file.temp).unwrap(), b"another writer");
    let messages = result.notices(&crate::shell::catalog::Strings::default());
    assert!(messages[0].contains(&file.temp.display().to_string()));
}

#[test]
fn restoring_a_missing_target_cannot_replace_a_racing_writer() {
    let (b, files, folder) = abandoned();
    let target = &files[0].target;
    fs::remove_file(target).unwrap();
    testing::on("move-write-through", || {
        Err(io::ErrorKind::Unsupported.into())
    });
    testing::on("move-hard-link", || Err(io::ErrorKind::Unsupported.into()));
    testing::on("move-exclusive-rename", || {
        Err(io::ErrorKind::Unsupported.into())
    });
    let raced = target.clone();
    testing::on("move-plain-rename", move || fs::write(&raced, b"later"));
    let result = recover([b.store.as_path()]);
    testing::clear();
    if target.exists() {
        assert_eq!(fs::read(target).unwrap(), b"later");
    }
    assert!(folder.join(PLAN).exists() && !result.problems.is_empty());
    assert_eq!(fs::read(&files[0].backup).unwrap(), b"old one.png");
    fs::write(target, b"later").unwrap();
    let kept = settled(&b.store);
    assert_eq!(fs::read(target).unwrap(), b"later");
    assert_eq!(fs::read(&kept[0].copy).unwrap(), b"old one.png");
}

#[test]
fn restoring_over_a_link_does_not_unlink_a_later_writer() {
    let (b, files, folder) = abandoned();
    let original = &files[0];
    fs::remove_file(&original.target).unwrap();
    testing::on("move-write-through", || {
        Err(io::ErrorKind::Unsupported.into())
    });
    testing::on("move-exclusive-rename", || {
        Err(io::ErrorKind::Unsupported.into())
    });
    let backup = original.backup.clone();
    testing::on("move-linked", move || {
        fs::remove_file(&backup)?;
        fs::write(&backup, b"later")
    });
    let recovery = recover([b.store.as_path()]);
    testing::clear();
    assert_eq!(fs::read(&original.target).unwrap(), b"old one.png");
    assert_eq!(fs::read(&original.backup).unwrap(), b"later");
    assert!(folder.join(PLAN).exists() && !recovery.problems.is_empty());
}

#[test]
fn another_writer_can_take_the_proposed_name_before_recovery_moves() {
    let (batch, files, folder) = abandoned();
    let first = batch.path("one (original).png");
    let next = batch.path("one (original 2).png");
    testing::on("kept-listed", || Err(io::Error::other(drill::Forced)));
    assert_eq!(recover([batch.store.as_path()]).problems.len(), 1);
    testing::clear();
    assert!(!first.exists());
    fs::write(&first, b"other writer").unwrap();
    let start = recover([batch.store.as_path()]);
    assert!(start.problems.is_empty(), "{:?}", start.problems);
    assert_eq!(fs::read(&first).unwrap(), b"other writer");
    assert_eq!(fs::read(&next).unwrap(), b"old one.png");
    assert_eq!(fs::read(&files[0].target).unwrap(), b"first");
    let replay = settled(&batch.store);
    assert_eq!(replay.len(), 1);
    assert_eq!(replay[0].copy, next);
    assert!(!folder.exists());
}

#[test]
fn a_share_without_link_proof_never_gains_another_numbered_original() {
    for weak_before in [false, true] {
        let (batch, files, folder) = abandoned();
        let backup = &files[0].backup;
        let copy = batch.path("one (original).png");
        let unsupported = || Err(io::ErrorKind::Unsupported.into());
        testing::on("move-write-through", unsupported);
        testing::on("move-exclusive-rename", unsupported);
        if weak_before {
            testing::on("change-time", unsupported);
        } else {
            testing::on("one-file-found", unsupported);
        }
        for _ in 0..3 {
            let start = recover([batch.store.as_path()]);
            assert_eq!(start.problems.len(), 1);
            assert!(folder.join(PLAN).is_file());
            assert_eq!(fs::read(backup).unwrap(), b"old one.png");
            assert_eq!(copy.exists(), !weak_before);
            assert!(!batch.path("one (original 2).png").exists());
            if !weak_before {
                let messages = start.notices(&crate::shell::catalog::Strings::default());
                assert!(
                    messages.join(" ").contains("one (original).png"),
                    "{messages:?}"
                );
            }
        }
        testing::clear();
        settled(&batch.store);
        assert!(!backup.exists() && !folder.exists());
        assert_eq!(fs::read(copy).unwrap(), b"old one.png");
        assert_eq!(fs::read(&files[0].target).unwrap(), b"first");
    }
}

#[test]
fn a_beside_name_waits_for_an_exclusive_move() {
    let (b, files, folder) = abandoned();
    fs::write(&files[0].target, b"later").unwrap();
    testing::on("move-write-through", || {
        Err(io::ErrorKind::Unsupported.into())
    });
    testing::on("move-hard-link", || Err(io::ErrorKind::Unsupported.into()));
    testing::on("move-exclusive-rename", || {
        Err(io::ErrorKind::Unsupported.into())
    });
    let result = recover([b.store.as_path()]);
    testing::clear();
    assert_eq!(fs::read(&files[0].target).unwrap(), b"later");
    assert!(!b.path("one (original).png").exists());
    assert!(folder.join(PLAN).exists() && !result.problems.is_empty());
    assert_eq!(fs::read(&files[0].backup).unwrap(), b"old one.png");
    let kept = settled(&b.store);
    assert_eq!(fs::read(&kept[0].copy).unwrap(), b"old one.png");
}

/// A child that another thread forks shares the open files until its exec, and with them the lock.
#[cfg(target_os = "linux")]
#[test]
fn a_record_that_waits_is_free_while_a_forked_child_shares_its_lock() {
    use std::{
        cell::RefCell,
        os::fd::{BorrowedFd, OwnedFd},
        rc::Rc,
    };
    let (batch, _files, folder) = abandoned();
    let shared = Rc::new(RefCell::new(Vec::<OwnedFd>::new()));
    let (owner, child) = (folder.join(scratch::OWNER_FILE), shared.clone());
    testing::on("export-settle", move || {
        for entry in fs::read_dir("/proc/self/fd")? {
            let entry = entry?.path();
            if fs::read_link(&entry).is_ok_and(|path| path == owner) {
                let fd = entry.file_name().unwrap().to_str().unwrap();
                // SAFETY: the recovery that runs this hook keeps the file open.
                let fd = unsafe { BorrowedFd::borrow_raw(fd.parse().unwrap()) };
                child.borrow_mut().push(fd.try_clone_to_owned()?);
            }
        }
        Err(io::Error::other(drill::Forced))
    });
    assert_eq!(recover([batch.store.as_path()]).problems.len(), 1);
    testing::clear();
    assert!(!shared.borrow().is_empty());
    settled(&batch.store);
    assert!(!folder.exists());
}

// Frozen serialized fields from v0.2.1 (180e47d034), v0.2.2 (08e279c1f7)
// and next-v0.1.638-nightly.20261224.1. Use the actual filesystem witnesses.
fn old_record(at: &'static str, contents: bool) {
    let b = Batch::new();
    let cut = Cut::new(b.path("out"), &b.store, at);
    let plan = Cut::record(&b.store).unwrap();
    let entries: Vec<Entry> = serde_json::from_slice(&fs::read(&plan).unwrap()).unwrap();
    let records: Vec<_> = entries
        .iter()
        .map(|e| {
            let mut record = serde_json::json!({
                "target": e.target, "temp": e.temp, "backup": e.backup, "before": e.before,
                "device": e.device, "inode": e.inode, "staged": e.staged,
            });
            if contents {
                record["approved"] = serde_json::json!(e.approved);
                record["exported"] = serde_json::json!(e.exported);
            }
            record
        })
        .collect();
    fs::write(plan, serde_json::to_vec(&records).unwrap()).unwrap();
    let recovered = recover([b.store.as_path()]);
    assert!(recovered.problems.is_empty());
    assert_eq!(cut.files(), cut.settled_without_contents());
    assert_eq!(fs::read(&recovered.kept[0].copy).unwrap(), b"old");
    if at == "export-installed" {
        let messages = recovered.notices(&crate::shell::catalog::Strings::default());
        let [notice] = &messages[..] else {
            panic!("{messages:?}")
        };
        let (complete, missing) = notice.split_once("Missing or unverified: ").unwrap();
        assert!(complete.contains("old.tif") && !complete.contains("new.tif"));
        assert!(missing.contains("new.tif") && notice.contains("old (original).tif"));
    }
}

#[test]
fn v021_partial_export_names_complete_and_missing_files_together() {
    old_record("export-installed", true);
}

#[test]
fn v022_complete_outputs_survive_a_cut_before_the_mark() {
    old_record("export-installed#2", true);
}

#[test]
fn next_without_content_witnesses_cannot_discard_the_original() {
    old_record("export-committed", false);
}

#[test]
fn a_commit_only_retires_the_original_when_both_files_are_proven() {
    for change in ["target", "backup", "missing", "contents"] {
        let (b, files, folder) = abandoned();
        files[1].install(&|| Ok(())).unwrap();
        fs::write(folder.join(COMMIT), b"1").unwrap();
        let first = &files[0];
        match change {
            "missing" => fs::remove_file(&first.target).unwrap(),
            "contents" => change_unseen(&first.target, b"other").unwrap(),
            _ => {
                let path = if change == "target" {
                    &first.target
                } else {
                    &first.backup
                };
                let other = b.path("other");
                fs::copy(path, &other).unwrap();
                fs::rename(other, path).unwrap();
            }
        }
        let kept = settled(&b.store);
        if change == "missing" {
            assert!(kept.is_empty());
            assert_eq!(fs::read(&first.target).unwrap(), b"old one.png");
        } else {
            assert_eq!(kept.len(), 1, "{change}");
            assert_eq!(fs::read(&kept[0].copy).unwrap(), b"old one.png");
            assert_eq!(
                fs::read(&first.target).unwrap(),
                if change == "contents" {
                    b"other"
                } else {
                    b"first"
                }
            );
        }
    }
}

/// Makes the record one of 0.1.638, which knew no contents.
fn forget_contents(path: &Path) {
    let mut files: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    for file in files.as_array_mut().unwrap() {
        let file = file.as_object_mut().unwrap();
        assert_eq!(file.remove("keep_visible"), Some(serde_json::Value::Null));
        assert!(file.remove("exported").is_some());
        assert!(file.remove("approved").is_some());
        let names: Vec<_> = file.keys().map(String::as_str).collect();
        assert_eq!(
            names.into_iter().collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "target", "temp", "backup", "before", "device", "inode", "staged"
            ])
        );
    }
    fs::write(path, serde_json::to_vec(&files).unwrap()).unwrap();
}

/// A crash record at the fallback replacement's displaced-original point, with
/// the staged file still present. The caller owns the original and its draft.
pub(crate) fn displaced_original(store: &Path, target: &Path) -> (PathBuf, PathBuf) {
    let journal = OwnedScratch::create(&store.join("export-recovery")).unwrap();
    let mut entry = Entry::reserve(Destination::select(target, &[], store).unwrap()).unwrap();
    entry
        .write(&|| Ok(()), |file| file.write_all(b"not installed"))
        .unwrap();
    record(journal.path(), std::slice::from_ref(&entry)).unwrap();
    fs::rename(&entry.target, &entry.backup).unwrap();
    let abandoned = journal.path().with_file_name("evb-job-displaced-draft");
    fs::create_dir(&abandoned).unwrap();
    File::create_new(abandoned.join(scratch::OWNER_FILE)).unwrap();
    fs::copy(journal.path().join(PLAN), abandoned.join(PLAN)).unwrap();
    (entry.backup, entry.temp)
}

/// A startup fixture with a displaced original and an installed export.
pub(crate) struct Interrupted {
    pub root: PathBuf,
    pub target: PathBuf,
    pub record: PathBuf,
    _batch: Batch,
}

impl Interrupted {
    pub fn new() -> Self {
        Self::of("one.png")
    }

    /// The first file has this name; an image would open as a picture.
    pub fn of(first: &str) -> Self {
        let (batch, files, record) = abandoned_as(first);
        Self {
            root: batch.store.clone(),
            target: files[0].target.clone(),
            record,
            _batch: batch,
        }
    }

    pub fn settled(&self) -> bool {
        assert_eq!(fs::read(&self.target).unwrap(), b"first");
        let copy = self.target.with_file_name("one (original).png");
        assert_eq!(copy.exists(), !self.record.join(PLAN).exists());
        fs::read(copy).is_ok_and(|bytes| bytes == b"old one.png")
    }
}

/// A root whose records cannot be read.
fn unreadable() -> Batch {
    let batch = Batch::new();
    fs::create_dir_all(&batch.store).unwrap();
    fs::write(batch.store.join("export-recovery"), b"not a folder").unwrap();
    batch
}

/// A log saved without the store records its write in the profile. The original comes back at the
/// next start, whether the store opens then or not, and although the store's own records fail.
#[test]
fn a_record_outside_the_store_is_settled_whatever_the_store_does() {
    for (store, problems) in [(None, 0), (Some(Batch::new()), 0), (Some(unreadable()), 1)] {
        let (profile, files, folder) = abandoned();
        let store = store.as_ref().map(|batch| batch.store.as_path());
        let recovered = recover(store.into_iter().chain([profile.store.as_path()]));
        assert_eq!(recovered.problems.len(), problems);
        assert_eq!(fs::read(&recovered.kept[0].copy).unwrap(), b"old one.png");
        assert_eq!(fs::read(profile.path("one.png")).unwrap(), b"first");
        recovered.told();
        assert!(!files[0].backup.exists() && !folder.exists());
    }
}

/// A failure under this or another root must not suppress the kept name.
#[test]
fn a_kept_original_is_told_beside_a_failure_elsewhere() {
    let strings = crate::shell::catalog::Strings::default();
    for failure in ["root before", "root after", "record"] {
        let (batch, files, folder) = abandoned();
        let replacement = batch.path("other");
        fs::write(&replacement, b"third party").unwrap();
        fs::rename(replacement, &files[0].target).unwrap();
        let broken = unreadable();
        let (good, bad) = (batch.store.as_path(), broken.store.as_path());
        let recovered = match failure {
            "root before" => recover([bad, good]),
            "root after" => recover([good, bad]),
            _ => {
                let damaged = folder.with_file_name("evb-job-damaged");
                fs::create_dir(&damaged).unwrap();
                File::create_new(damaged.join(scratch::OWNER_FILE)).unwrap();
                fs::write(damaged.join(PLAN), b"damaged").unwrap();
                recover([good])
            }
        };
        assert!(folder.join(scratch::OWNER_FILE).is_file(), "{failure}");
        let copy = batch.path("one (original).png");
        assert_eq!(fs::read(&copy).unwrap(), b"old one.png");
        let notices = recovered.notices(&strings);
        assert_eq!(notices.len(), 2, "{failure}: {notices:?}");
        assert!(notices[0].contains(&copy.display().to_string()));
        assert_eq!(
            notices[1],
            strings.text("errors.export.restoredOnNextStart")
        );
        recovered.told();
        assert!(!folder.exists(), "{failure}");
    }
}

#[test]
fn recovery_keeps_installed_files_and_refuses_a_foreign_temp() {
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
            files[0].install(&|| Ok(())).unwrap();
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
        assert_eq!(recover([b.store.as_path()]).problems.len(), 1);
        assert_eq!(fs::read(b.path("one.png")).unwrap(), b"first");
        assert_eq!(fs::read(&b.output).unwrap(), b"firstsecond");
        fs::copy(journal.path().join(PLAN), abandoned.join(PLAN)).unwrap();
        drop(journal);
        settled(&b.store);
        settled(&b.store);
        assert_eq!(fs::read(b.path("one.png")).unwrap(), b"first");
        assert_eq!(
            fs::read(b.path("two.png")).unwrap(),
            if committed { "second" } else { "old two.png" }.as_bytes()
        );
        assert!(!abandoned.exists());
    }
}

#[test]
fn a_plan_that_cannot_be_removed_keeps_its_commit_mark() {
    let b = Batch::new();
    let (journal, _files) = b.prepare();
    let folder = journal.path().to_owned();
    fs::write(folder.join(COMMIT), b"1").unwrap();
    // Stands in for a plan that another program holds: a folder cannot be removed as a file.
    fs::remove_file(folder.join(PLAN)).unwrap();
    fs::create_dir(folder.join(PLAN)).unwrap();
    close(journal);
    assert!(folder.join(COMMIT).is_file() && folder.join(scratch::OWNER_FILE).is_file());

    let (journal, _files) = b.prepare();
    let folder = journal.path().to_owned();
    close(journal);
    assert!(!folder.exists());
}

/// A power cut can lose what was not brought to the disk, in any order.
#[cfg(unix)]
#[test]
fn the_commit_mark_goes_only_after_the_disk_has_lost_the_plan() {
    let b = Batch::new();
    let close_with = |answer: fn() -> io::Result<()>| {
        let (journal, _files) = b.prepare();
        let folder = journal.path().to_owned();
        fs::write(folder.join(COMMIT), b"1").unwrap();
        let synced = Rc::new(Cell::new(false));
        let (at, seen) = (folder.clone(), synced.clone());
        testing::on("full-sync", move || {
            seen.set(!at.join(PLAN).exists() && at.join(COMMIT).is_file());
            answer()
        });
        close(journal);
        testing::clear();
        assert!(synced.get(), "the folder is synced between the two");
        folder
    };
    assert!(!close_with(|| Ok(())).exists());
    let folder = close_with(|| Err(io::Error::from_raw_os_error(testing::EIO)));
    assert!(folder.join(COMMIT).is_file() && folder.join(scratch::OWNER_FILE).is_file());
}

const CHILD: &str = "EVB_TEST_EXPORT_BATCH";
const CHILD_STORE: &str = "EVB_TEST_EXPORT_STORE";

/// An export of two files whose process was killed. `old.tif` was there before, `new.tif` was not.
pub(crate) struct Cut {
    folder: PathBuf,
    at: &'static str,
}

impl Cut {
    pub const POINTS: [&str; 4] = [
        "s4-displaced",
        "export-installed",
        "export-installed#2",
        "export-committed",
    ];

    /// Exports to `folder` and kills the export at `at`. Its record stays under `store`.
    pub fn new(folder: PathBuf, store: &Path, at: &'static str) -> Self {
        use std::{
            process::Command,
            time::{Duration, Instant},
        };
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("old.tif"), b"old").unwrap();
        fs::write(folder.join("spool"), b"firstsecond").unwrap();
        fs::write(folder.join(".0123456789abcdef.tmp"), b"unrelated").unwrap();
        let marker = folder.join("paused");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "output::publication::tests::interrupted_batch"])
            .env(CHILD, folder.canonicalize().unwrap())
            .env(CHILD_STORE, store)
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
        fs::remove_file(marker).unwrap();
        let cut = Self { folder, at };
        assert_ne!(cut.files(), cut.settled(), "{at}");
        cut
    }

    /// Disconnects the drive of `folder`.
    pub fn unplug(&self) {
        fs::rename(&self.folder, self.folder.with_extension("away")).unwrap();
    }

    /// The drive is back.
    pub fn plug(&self) {
        fs::rename(self.folder.with_extension("away"), &self.folder).unwrap();
    }

    /// The drive of `folder` has another number now than the record under `store` knows.
    pub fn renumber(&self, store: &Path) {
        let path = Self::record(store).unwrap();
        let mut files: Vec<Entry> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for file in &mut files {
            let own = format!(":{}:", file.device);
            file.device += 1;
            let other = format!(":{}:", file.device);
            for fact in [&mut file.staged, &mut file.before] {
                *fact = fact.as_ref().map(|fact| fact.replace(&own, &other));
            }
        }
        fs::write(path, serde_json::to_vec(&files).unwrap()).unwrap();
    }

    /// Makes the record one of 0.1.638, which knew no contents.
    pub fn forget_contents(&self, store: &Path) {
        forget_contents(&Self::record(store).unwrap());
    }

    /// `settled` for such a record. What is under a visible name stays there, and the replaced file beside it.
    pub fn settled_without_contents(&self) -> BTreeMap<String, String> {
        let mut files = self.settled();
        let mut add = |name: &str, text: &str| files.insert(name.to_owned(), text.to_owned());
        if self.at != "s4-displaced" {
            add("old.tif", "first");
            add("old (original).tif", "old");
        }
        if self.at == "export-installed#2" {
            add("new.tif", "second");
        }
        files
    }

    fn check_after_remount(&self, store: &Path, keep: bool) {
        let recovered = recover([store]);
        assert!(recovered.problems.is_empty(), "{:?}", recovered.problems);
        let mut files = self.files();
        for path in recovered
            .batches
            .iter()
            .flat_map(|(_, batch)| &batch.paths[2])
        {
            let name = Path::new(path).file_name().unwrap().to_str().unwrap();
            assert!(matches!(
                files.remove(name).as_deref(),
                Some("first" | "second")
            ));
        }
        let expected = if keep {
            self.settled_without_contents()
        } else {
            self.settled()
        };
        assert_eq!(files, expected, "{}", self.at);
        recovered.told();
    }

    /// The record of the only unsettled export under `store`.
    pub fn record(store: &Path) -> Option<PathBuf> {
        let mut folders = fs::read_dir(store.join("export-recovery")).unwrap();
        let folder = folders.next()?.unwrap().path();
        assert!(folders.next().is_none());
        Some(folder.join(PLAN))
    }

    pub fn files(&self) -> BTreeMap<String, String> {
        fs::read_dir(&self.folder)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_type().unwrap().is_file())
            .map(|entry| {
                let text = fs::read_to_string(entry.path()).unwrap();
                (entry.file_name().into_string().unwrap(), text)
            })
            .collect()
    }

    /// The text of the file that the only notice in `notices` names beside its folder and its name.
    pub fn named(&self, notices: &[String]) -> String {
        let [notice] = notices else {
            panic!("{notices:?}")
        };
        assert!(notice.contains("old.tif → .") && !notice.contains("new.tif"));
        let folder = self.folder.canonicalize().unwrap();
        let folder = fsio::resolve_destination(&folder.join("old.tif")).unwrap();
        let folder = folder.parent().unwrap().display().to_string();
        assert!(notice.contains(&folder), "{notice}");
        let files = self.files();
        let mut named = files
            .iter()
            .filter(|(name, _)| name.ends_with(".tmp") && notice.contains(name.as_str()));
        let text = named.next().unwrap().1.clone();
        assert!(named.next().is_none());
        text
    }

    /// FAT keeps every second second, and in local time: with another time zone all times move by hours.
    pub fn round_times(&self, hours: i64) {
        use std::time::{Duration, UNIX_EPOCH};
        for name in self.files().keys() {
            let file = OpenOptions::new()
                .write(true)
                .open(self.folder.join(name))
                .unwrap();
            let modified = file.metadata().unwrap().modified().unwrap();
            let seconds = modified.duration_since(UNIX_EPOCH).unwrap().as_secs();
            let seconds = (seconds / 2 * 2).checked_add_signed(hours * 3600).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
                .unwrap();
        }
    }

    /// Each installed output stays. Only a verified commit retires the original.
    pub fn settled(&self) -> BTreeMap<String, String> {
        let is_committed = self.at == "export-committed";
        let old = if self.at == "s4-displaced" {
            "old"
        } else {
            "first"
        };
        let mut files = vec![
            ("old.tif", old),
            ("spool", "firstsecond"),
            (".0123456789abcdef.tmp", "unrelated"),
        ];
        files.extend(
            (is_committed || self.at == "export-installed#2").then_some(("new.tif", "second")),
        );
        files.extend(
            self.at
                .starts_with("export-installed")
                .then_some(("old (original).tif", "old")),
        );
        files
            .into_iter()
            .map(|(name, text)| (name.to_owned(), text.to_owned()))
            .collect()
    }
}

// The same admission and journal as a real batch. The test parent terminates the
// process while it owns the journal lock, with no Rust destructors running.
#[test]
fn interrupted_batch() {
    use std::env;
    if let Some(folder) = env::var_os(CHILD).map(PathBuf::from) {
        let store = PathBuf::from(env::var_os(CHILD_STORE).unwrap());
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
    for at in Cut::POINTS {
        let b = Batch::new();
        let cut = Cut::new(b.dir.path().to_owned(), &b.store, at);
        for launch in 0..2 {
            assert_eq!(
                settled(&b.store).len(),
                usize::from(launch == 0 && at.starts_with("export-installed"))
            );
            assert_eq!(cut.files(), cut.settled(), "{at}");
            assert_eq!(Cut::record(&b.store), None);
        }
    }
}

/// The folder of an export is on a drive that is not connected at this start.
#[test]
fn a_record_waits_for_the_drive_of_its_files() {
    for at in Cut::POINTS {
        let b = Batch::new();
        let cut = Cut::new(b.path("out"), &b.store, at);
        cut.unplug();
        // Some systems leave the empty folder in which the drive is connected.
        for is_mount_point_there in [false, true] {
            if is_mount_point_there {
                fs::create_dir(b.path("out")).unwrap();
            }
            let recovered = recover([b.store.as_path()]);
            assert_eq!(recovered.problems.len(), 1, "{at}");
            assert!(recovered.kept.is_empty());
            assert!(Cut::record(&b.store).unwrap().is_file(), "{at}");
        }
        fs::remove_dir(b.path("out")).unwrap();
        cut.plug();
        assert_eq!(
            settled(&b.store).len(),
            usize::from(at.starts_with("export-installed"))
        );
        assert_eq!(cut.files(), cut.settled(), "{at}");
        assert_eq!(Cut::record(&b.store), None);
    }
}

/// The reader is told once that an export waits, and again when its reason changes or it is settled.
#[test]
fn a_waiting_export_is_told_once_for_each_reason() {
    let strings = crate::shell::catalog::Strings::default();
    let b = Batch::new();
    let start = || recover([b.store.as_path()]);
    let cut = Cut::new(b.path("out"), &b.store, "s4-displaced");
    cut.unplug();
    let waits = [strings.text("errors.export.restoredOnNextStart")];
    // A start that ended before its window opened told nothing.
    for _ in 0..2 {
        assert_eq!(start().notices(&strings), waits);
    }
    start().told();
    for _ in 0..2 {
        let recovered = start();
        assert!(recovered.notices(&strings).is_empty());
        // The log names it at every start.
        assert!(recovered.problems[0].record.as_ref().unwrap().is_dir());
        recovered.told();
    }
    cut.plug();
    testing::on("export-restore", || Err(io::Error::other(drill::Forced)));
    // The replaced file is there, but only under its hidden name.
    for _ in 0..3 {
        let recovered = start();
        assert_eq!(cut.named(&recovered.notices(&strings)), "old");
        recovered.told();
    }
    testing::clear();
    assert_eq!(
        start().notices(&strings),
        [strings.text("errors.export.settledOnStart")]
    );
    assert_eq!(cut.files(), cut.settled());
    assert_eq!(Cut::record(&b.store), None);
    assert!(start().notices(&strings).is_empty());
}

/// The record of an older version tells an export only by size, time and number. That is enough for its hidden
/// staging file, and no proof for removing a file the reader can see.
#[test]
fn a_record_without_contents_is_settled_and_removes_no_visible_file() {
    for at in Cut::POINTS {
        let b = Batch::new();
        let cut = Cut::new(b.path("out"), &b.store, at);
        cut.forget_contents(&b.store);
        let kept = settled(&b.store);
        assert_eq!(cut.files(), cut.settled_without_contents(), "{at}");
        assert_eq!(kept.len(), usize::from(at != "s4-displaced"), "{at}");
        let is_committed = at == "export-committed";
        assert!(kept.iter().all(|kept| kept.exported == is_committed));
        assert_eq!(Cut::record(&b.store), None);
        assert!(settled(&b.store).is_empty());
        assert_eq!(cut.files(), cut.settled_without_contents(), "{at}");
    }
}

/// Another program writes into an installed export and puts its size and time back.
#[test]
fn a_changed_export_of_a_record_without_contents_stays() {
    for at in ["export-installed", "export-installed#2", "export-committed"] {
        let b = Batch::new();
        let cut = Cut::new(b.path("out"), &b.store, at);
        cut.forget_contents(&b.store);
        change_unseen(&b.path("out").join("old.tif"), b"other").unwrap();
        settled(&b.store);
        let mut files = cut.settled_without_contents();
        files.insert("old.tif".into(), "other".into());
        assert_eq!(cut.files(), files, "{at}");
    }
}

/// The drive is away, and another one is connected under its name, with files of the same names. It can have
/// the number of the first one. Its files are not touched, and the record waits for the first one.
#[test]
fn a_record_waits_while_another_drive_has_the_name_of_its_own() {
    for at in Cut::POINTS {
        for (is_renumbered, is_older) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let b = Batch::new();
            let cut = Cut::new(b.path("out"), &b.store, at);
            if is_older {
                cut.forget_contents(&b.store);
            }
            if is_renumbered {
                cut.renumber(&b.store);
            }
            let record = fs::read(Cut::record(&b.store).unwrap()).unwrap();
            cut.unplug();
            // Other files, then copies of the replaced file and of the exports.
            for (old, new) in [("other", None), ("old", None), ("first", Some("second"))] {
                fs::create_dir(b.path("out")).unwrap();
                fs::write(b.path("out").join("old.tif"), old).unwrap();
                if let Some(new) = new {
                    fs::write(b.path("out").join("new.tif"), new).unwrap();
                }
                let there = cut.files();
                for _ in 0..2 {
                    let recovered = recover([b.store.as_path()]);
                    assert_eq!(recovered.problems.len(), 1, "{at}: {old}");
                    assert!(recovered.kept.is_empty());
                    assert_eq!(cut.files(), there, "{at}");
                    let path = Cut::record(&b.store).unwrap();
                    assert_eq!(fs::read(path).unwrap(), record, "{at}");
                }
                fs::remove_dir_all(b.path("out")).unwrap();
            }
            cut.plug();
            if is_renumbered && is_older {
                continue; // The next test.
            }
            cut.check_after_remount(&b.store, is_older || is_renumbered);
            assert_eq!(Cut::record(&b.store), None);
        }
    }
}

/// The same drive is connected again: it can have another number, FAT rounds the times, and with another time
/// zone or in summer they move by hours. The contents tell the files then. A record of an older version that
/// cannot be settled without them waits, and every start names the replaced file.
#[test]
fn a_drive_with_another_number_or_other_times_is_known_by_its_files() {
    let strings = crate::shell::catalog::Strings::default();
    for at in Cut::POINTS {
        for (is_renumbered, hours) in [
            (true, None),
            (false, Some(0)),
            (false, Some(1)),
            (true, Some(-9)),
        ] {
            for is_older in [false, true] {
                let b = Batch::new();
                let cut = Cut::new(b.path("out"), &b.store, at);
                if is_renumbered {
                    cut.renumber(&b.store);
                }
                if let Some(hours) = hours {
                    cut.round_times(hours);
                }
                if !is_older {
                    cut.check_after_remount(&b.store, true);
                    assert_eq!(Cut::record(&b.store), None);
                    continue;
                }
                cut.forget_contents(&b.store);
                for _ in 0..3 {
                    let recovered = recover([b.store.as_path()]);
                    let notices = recovered.notices(&strings);
                    recovered.told();
                    let files = cut.files();
                    let is_visible =
                        |(name, text): (&String, &String)| !name.ends_with(".tmp") && text == "old";
                    if !files.iter().any(is_visible) {
                        assert!(Cut::record(&b.store).is_some(), "{at} {hours:?}");
                        assert_eq!(cut.named(&notices), "old", "{at} {hours:?}");
                    }
                }
            }
        }
    }
}

/// The reader takes the replaced file back by the name in the notice. Then no start names it any more.
#[test]
fn a_hidden_file_that_the_reader_took_back_is_named_no_more() {
    let strings = crate::shell::catalog::Strings::default();
    let b = Batch::new();
    let cut = Cut::new(b.path("out"), &b.store, "s4-displaced");
    cut.renumber(&b.store);
    cut.forget_contents(&b.store);
    let recovered = recover([b.store.as_path()]);
    recovered.told();
    assert_eq!(cut.named(&recovered.notices(&strings)), "old");
    let (target, hidden) = &recovered.problems[0].hidden[0];
    fs::rename(hidden, target).unwrap();
    for _ in 0..2 {
        let recovered = recover([b.store.as_path()]);
        recovered.told();
        assert!(recovered.notices(&strings).is_empty());
        assert_eq!(cut.files()["old.tif"], "old");
    }
}

/// The process ended after the swap, which leaves the replaced file under the name of the staged one. Another
/// program wrote to both files since then, so nothing proves whose they are and both stay.
#[test]
fn a_hidden_file_that_was_changed_is_named_at_every_start() {
    let strings = crate::shell::catalog::Strings::default();
    for bytes in [b"third party".as_slice(), b"another length"] {
        for is_older in [false, true] {
            let (batch, files, folder) = abandoned();
            let file = &files[0];
            fs::rename(&file.backup, &file.temp).unwrap();
            fs::write(&file.temp, bytes).unwrap();
            fs::write(&file.target, b"new work").unwrap();
            if is_older {
                forget_contents(&folder.join(PLAN));
            }
            for _ in 0..3 {
                let recovered = recover([batch.store.as_path()]);
                recovered.told();
                let notices = recovered.notices(&strings);
                let hidden = file.temp.file_name().unwrap().to_str().unwrap();
                assert_eq!(notices.len(), 1, "{is_older}");
                assert!(notices[0].contains(&format!("one.png → {hidden}")));
                assert_eq!(fs::read(&file.temp).unwrap(), bytes);
                assert_eq!(fs::read(&file.target).unwrap(), b"new work");
            }
        }
    }
}

/// The staged export is ours, also for a record without contents whose drive has another number now. It is not
/// named, whatever became of the file it was to replace.
#[test]
fn a_staged_export_is_not_named_as_a_replaced_file() {
    let b = Batch::new();
    let (_journal, mut files) = b.prepare();
    let file = &mut files[0];
    fs::write(&file.target, b"new work").unwrap();
    assert_eq!(file.hidden_original(), None);
    file.exported = None;
    assert_eq!(file.hidden_original(), None);
    let fact = file.staged.take().unwrap();
    let device = format!(":{}:", file.device);
    file.staged = Some(fact.replace(&device, &format!(":{}:", file.device + 1)));
    assert_eq!(file.hidden_original(), None);
}

/// The drive goes away after the first of its files is settled. Nothing is there for the next one, which looks
/// settled then.
#[test]
fn a_drive_that_goes_away_while_its_record_is_settled_keeps_the_record() {
    for at in Cut::POINTS {
        for is_older in [false, true] {
            let b = Batch::new();
            let cut = Cut::new(b.path("out"), &b.store, at);
            if is_older {
                cut.forget_contents(&b.store);
            }
            let (folder, away) = (b.path("out"), b.path("out").with_extension("away"));
            let mut seen = 0;
            testing::on("export-settle", move || {
                seen += 1;
                if seen == 2 {
                    fs::rename(&folder, &away)?;
                }
                Ok(())
            });
            let recovered = recover([b.store.as_path()]);
            testing::clear();
            assert_eq!(recovered.problems.len(), 1, "{at}");
            assert!(recovered.problems[0].hidden.is_empty());
            assert!(recovered.kept.is_empty());
            assert!(Cut::record(&b.store).unwrap().is_file(), "{at}");
            cut.plug();
            settled(&b.store);
            let expected = if is_older {
                cut.settled_without_contents()
            } else {
                cut.settled()
            };
            assert_eq!(cut.files(), expected, "{at}");
            assert_eq!(Cut::record(&b.store), None);
        }
    }
}

/// Nothing tells a deleted folder from a drive that is away, so the record stays and is told once.
#[test]
fn a_record_whose_folder_was_deleted_waits_in_silence() {
    let strings = crate::shell::catalog::Strings::default();
    let b = Batch::new();
    let folder = b.path("out");
    Cut::new(folder.clone(), &b.store, "export-installed");
    fs::remove_dir_all(folder).unwrap();
    for told in [1, 0, 0] {
        let recovered = recover([b.store.as_path()]);
        assert_eq!(recovered.notices(&strings).len(), told);
        recovered.told();
        assert!(Cut::record(&b.store).is_some());
    }
}

/// An export of new files only, whose files show other times: nothing proves the drive. The record waits, but
/// no earlier file does, so only the log says it. A record that cannot be read could name one.
#[test]
fn a_waiting_export_of_new_files_only_is_not_told() {
    let strings = crate::shell::catalog::Strings::default();
    let b = Batch::new();
    let journal = OwnedScratch::create(&b.store.join("export-recovery")).unwrap();
    let mut input = File::open(&b.output).unwrap();
    let mut files = Vec::new();
    for (name, size) in [("one.png", 5), ("two.png", 6)] {
        let mut entry = Entry::reserve(b.select(name)).unwrap();
        entry
            .stage(&mut input, size, &mut [0; 3], &|| Ok(()))
            .unwrap();
        entry.install(&|| Ok(())).unwrap();
        files.push(entry);
    }
    record(journal.path(), &files).unwrap();
    let abandoned = journal.path().with_file_name("evb-job-abandoned");
    fs::create_dir(&abandoned).unwrap();
    File::create_new(abandoned.join(scratch::OWNER_FILE)).unwrap();
    fs::copy(journal.path().join(PLAN), abandoned.join(PLAN)).unwrap();
    drop(journal);
    for file in &files {
        let file = OpenOptions::new().write(true).open(&file.target).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        file.set_modified(modified + std::time::Duration::from_secs(3600))
            .unwrap();
    }
    for _ in 0..2 {
        let recovered = recover([b.store.as_path()]);
        assert_eq!(recovered.problems.len(), 1);
        assert!(recovered.notices(&strings).is_empty());
        recovered.told();
        assert!(abandoned.join(PLAN).is_file() && !abandoned.join(TOLD).exists());
        assert_eq!(fs::read(b.path("one.png")).unwrap(), b"first");
        assert_eq!(fs::read(b.path("two.png")).unwrap(), b"second");
    }
    let mut unread = serde_json::to_value(&files).unwrap();
    unread[1]["later"] = serde_json::json!("a field of a later version");
    fs::write(abandoned.join(PLAN), serde_json::to_vec(&unread).unwrap()).unwrap();
    assert_eq!(
        recover([b.store.as_path()]).notices(&strings),
        [strings.text("errors.export.restoredOnNextStart")]
    );
}

/// The drive goes away while the export is made, and another one can have its name at once.
#[test]
fn an_export_whose_drive_goes_away_keeps_its_record() {
    // The drive that takes the name can hold another file there, or the same export from before.
    let others = [None, Some(b"other's!".as_slice()), Some(b"complete")];
    for (point, replaces) in [
        ("export-installed", true),
        ("export-installed", false),
        ("export-committed", true),
    ] {
        for other in others {
            let case = format!("{point} {replaces} {other:?}");
            let b = Batch::new();
            let (folder, away) = (b.path("out"), b.path("away"));
            fs::create_dir(&folder).unwrap();
            let path = folder.join("book.docx");
            if replaces {
                fs::write(&path, b"approved").unwrap();
            }
            let target = Destination::select(&path, &[&b.output], &b.store).unwrap();
            let is_committed = point == "export-committed";
            let (from, to) = (folder.clone(), away.clone());
            testing::on(point, move || {
                fs::rename(&from, &to)?;
                if let Some(other) = other {
                    fs::create_dir(&from)?;
                    fs::write(from.join("book.docx"), other)?;
                }
                if is_committed {
                    return Ok(());
                }
                Err(io::ErrorKind::NotFound.into())
            });
            let result = target.write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
            testing::clear();
            // Beside another file, only the number of the volume tells of a new one. Here it is the same.
            if !replaces && other == Some(b"other's!") {
                assert!(matches!(result, Err(Failure::Failed(_))), "{case}");
                assert_eq!(fs::read(&path).unwrap(), b"other's!", "{case}");
                continue;
            }
            let Err(Failure::Recovery(_, pending)) = result else {
                panic!("the record is lost: {case}")
            };
            assert_eq!(pending, std::slice::from_ref(&path), "{case}");
            // This process holds the record until it ends. The next one finds it like this.
            let kept = Cut::record(&b.store).unwrap();
            let next = b.path("next");
            let record = next.join("export-recovery").join("evb-job-abandoned");
            fs::create_dir_all(&record).unwrap();
            File::create_new(record.join(scratch::OWNER_FILE)).unwrap();
            for name in [PLAN, COMMIT] {
                if kept.with_file_name(name).exists() {
                    fs::copy(kept.with_file_name(name), record.join(name)).unwrap();
                }
            }
            assert_eq!(record.join(COMMIT).exists(), is_committed, "{case}");
            // A start with the other drive settles nothing.
            assert_eq!(recover([next.as_path()]).problems.len(), 1, "{case}");
            assert!(record.join(PLAN).is_file(), "{case}");
            if let Some(other) = other {
                assert_eq!(fs::read(&path).unwrap(), other, "{case}");
                fs::remove_dir_all(&folder).unwrap();
            }
            // The drive is back.
            fs::rename(&away, &folder).unwrap();
            assert_eq!(
                settled(&next).len(),
                usize::from(!is_committed && replaces),
                "{case}"
            );
            assert!(!record.exists(), "{case}");
            let mut left: Vec<_> = fs::read_dir(&folder)
                .unwrap()
                .map(|entry| fs::read(entry.unwrap().path()).unwrap())
                .collect();
            left.sort();
            let expected: &[&[u8]] = if !is_committed && replaces {
                &[b"approved", b"complete"]
            } else {
                &[b"complete"]
            };
            assert_eq!(left, expected, "{case}");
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
            files[0]
                .write(&|| Ok(()), |file| file.write_all(b"complete"))
                .unwrap();
            record(journal.path(), &files).unwrap();
            change().unwrap();
            promote(&files, journal.path(), CancelUntil::Replacement, &|| Ok(())).unwrap();
            let read: Vec<Entry> =
                serde_json::from_slice(&fs::read(journal.path().join(PLAN)).unwrap()).unwrap();
            let mut kept = Vec::new();
            read[0]
                .settle(&Looks::default(), true, &mut kept, None)
                .unwrap();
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
        let copy = b.path("book (original).docx");
        if changes {
            // Where the volume moves the time too, the change shows before the export is in its place.
            let other = if matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported) {
                assert_eq!(fs::read(&path).unwrap(), b"complete");
                &copy
            } else {
                assert!(result.is_err());
                assert!(!copy.exists());
                &path
            };
            assert_eq!(fs::read(other).unwrap(), b"other's!");
        } else {
            assert_eq!(fs::read(&path).unwrap(), b"complete");
            result.unwrap();
            assert!(!copy.exists());
        }
    }
}

/// The volume shows the time of the move for both files. Their bytes decide.
#[test]
fn a_move_that_shows_another_time_is_no_change_of_the_file() {
    for changes in [None, Some("target"), Some("replaced")] {
        let b = Batch::new();
        let path = b.path("book.docx");
        fs::write(&path, b"approved").unwrap();
        let folder = path.parent().unwrap().to_owned();
        testing::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
        testing::on("s4-displaced", move || {
            for entry in fs::read_dir(&folder)? {
                let hidden = entry?.path();
                if hidden.extension().is_none_or(|kind| kind != "tmp") {
                    continue;
                }
                let is_replaced = fs::read(&hidden)? == b"approved";
                let mut file = OpenOptions::new().write(true).open(&hidden)?;
                let modified = file.metadata()?.modified()?;
                if changes == Some(if is_replaced { "replaced" } else { "target" }) {
                    file.write_all(b"other's!")?;
                }
                file.set_modified(modified + std::time::Duration::from_secs(6))?;
            }
            Ok(())
        });
        let result = b
            .select("book.docx")
            .write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
        testing::clear();
        assert_eq!(result.is_ok(), changes.is_none(), "{changes:?}");
        let beside: Vec<Vec<u8>> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name() != b.output.file_name())
            .filter_map(|path| fs::read(path).ok())
            .collect();
        if changes.is_none() {
            assert_eq!(beside, [b"complete"]);
        } else {
            assert!(beside.contains(&b"other's!".to_vec()), "{changes:?}");
        }
        if changes == Some("target") {
            assert!(beside.contains(&b"approved".to_vec()));
        }
    }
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
        files[0]
            .write(&|| Ok(()), |file| file.write_all(b"complete"))
            .unwrap();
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
        let kept = settled(&b.store);
        assert!(!abandoned.exists());
        assert_eq!(fs::read(&path).unwrap(), b"complete", "{stop}");
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read(&kept[0].copy).unwrap(), b"approved");
        assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 4, "{stop}");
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

type Change = fn(&Path) -> io::Result<()>;

/// Another program writes into the replaced file while its bytes are checked, at each check of the export.
#[test]
fn a_replaced_file_written_during_its_check_is_kept() {
    let told = || {};
    let not_told = || testing::on("change-time", || Err(io::Error::other(drill::Forced)));
    // Longer, as long with another time, and as long with the old time: only the last change tells that one,
    // also where the clock is still in the step of the rename.
    let changes: [(Change, fn()); 6] = [
        (|path| fs::write(path, b"other's, longer"), told),
        (|path| fs::write(path, b"other's, longer"), not_told),
        (|path| fs::write(path, b"other's!"), told),
        (|path| fs::write(path, b"other's!"), not_told),
        (|path| change_unseen(path, b"other's!"), told),
        (|path| change_unseen(path, b"other's!"), testing::slow_clock),
    ];
    for (number, (change, change_time)) in changes.into_iter().enumerate() {
        let mut changed_at = 0;
        for at in 1..=8 {
            let b = Batch::new();
            let path = b.path("book.docx");
            fs::write(&path, b"approved").unwrap();
            let old = OpenOptions::new().write(true).open(&path).unwrap();
            let hour = std::time::Duration::from_secs(3600);
            old.set_modified(std::time::SystemTime::now() - hour)
                .unwrap();
            drop(old);
            change_time();
            let chosen = b.select("book.docx");
            std::thread::sleep(std::time::Duration::from_millis(20));
            let folder = path.parent().unwrap().to_owned();
            let bytes = std::rc::Rc::new(std::cell::RefCell::new(None));
            let (seen, mut checks) = (bytes.clone(), 0);
            testing::on("content-read", move || {
                checks += 1;
                for entry in fs::read_dir(&folder)? {
                    let hidden = entry?.path();
                    let is_hidden = hidden.extension().is_some_and(|kind| kind == "tmp");
                    if checks == at && is_hidden && fs::read(&hidden)? == b"approved" {
                        change(&hidden)?;
                        *seen.borrow_mut() = Some(fs::read(&hidden)?);
                    }
                }
                Ok(())
            });
            let result = chosen.write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
            testing::clear();
            assert_eq!(fs::read(&path).unwrap(), b"complete");
            let Some(bytes) = bytes.take() else {
                result.unwrap();
                continue;
            };
            changed_at += 1;
            assert!(
                matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported),
                "change {number} at check {at}: {result:?}"
            );
            assert_eq!(fs::read(b.path("book (original).docx")).unwrap(), bytes);
        }
        assert!(changed_at > 0);
    }
}

#[test]
fn successful_promotion_survives_an_unreadable_marker() {
    let b = Batch::new();
    let journal = OwnedScratch::create(&b.store.join("export-recovery")).unwrap();
    fs::write(b.path("old.png"), b"original").unwrap();
    let files = ["new.png", "old.png"].map(|name| {
        let mut entry = Entry::reserve(b.select(name)).unwrap();
        entry
            .write(&|| Ok(()), |file| file.write_all(b"export"))
            .unwrap();
        entry
    });
    record(journal.path(), &files).unwrap();
    let promoted = promote(
        &files,
        journal.path(),
        CancelUntil::CommitRecord,
        &|| Ok(()),
    );
    assert!(promoted.is_ok());
    // Make the marker unreadable even when tests run as root.
    let marker = journal.path().join(COMMIT);
    fs::rename(&marker, journal.path().join("offline")).unwrap();
    fs::create_dir(&marker).unwrap();
    let paths = finish(&files, journal.path(), promoted).unwrap();
    assert_eq!(paths, [b.path("new.png"), b.path("old.png")]);
    assert_eq!(
        paths.iter().map(|p| fs::read(p).ok()).collect::<Vec<_>>(),
        [Some(b"export".to_vec()), Some(b"export".to_vec())]
    );
}

#[test]
fn an_uncertain_export_with_an_invalid_marker_waits_for_recovery() {
    let b = Batch::new();
    let (journal, files) = b.prepare();
    files[0].install(&|| Ok(())).unwrap();
    fs::write(journal.path().join(COMMIT), b"?").unwrap();
    let result = finish(
        &files,
        journal.path(),
        Err(io::Error::other("lost acknowledgement").into()),
    );
    assert!(matches!(result, Err(Failure::Recovery(..))));
    assert_eq!(fs::read(&files[0].target).unwrap(), b"first");
    assert_eq!(fs::read(&files[0].backup).unwrap(), b"old one.png");
}

/// The files of one export wait for the clock together.
#[test]
fn an_export_of_many_files_waits_once_for_the_clock() {
    let b = Batch::new();
    let journal = OwnedScratch::create(&b.store.join("export-recovery")).unwrap();
    let mut files = Vec::new();
    for number in 0..100 {
        let name = format!("page-{number}.png");
        fs::write(b.path(&name), b"approved").unwrap();
        let mut entry = Entry::reserve(b.select(&name)).unwrap();
        entry
            .write(&|| Ok(()), |file| file.write_all(b"complete"))
            .unwrap();
        files.push(entry);
    }
    record(journal.path(), &files).unwrap();
    promote(
        &files,
        journal.path(),
        CancelUntil::CommitRecord,
        &|| Ok(()),
    )
    .unwrap();
    // One file is written after the first look at it. The others are not disturbed.
    let hidden = files[0].backup.clone();
    let mut reads = 0;
    let seen = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = seen.clone();
    let waits = std::rc::Rc::new(std::cell::Cell::new(0));
    let waited = waits.clone();
    testing::slow_clock();
    testing::on("clock-wait", move || {
        waited.set(waited.get() + 1);
        Ok(())
    });
    testing::on("content-read", move || {
        reads += 1;
        count.set(reads);
        if reads == 201 {
            change_unseen(&hidden, b"other's!")?;
        }
        Ok(())
    });
    let result = finish(&files, journal.path(), Ok(()));
    testing::clear();
    let Err(Failure::Kept(_, kept)) = result else {
        panic!("{result:?}");
    };
    assert_eq!(kept.len(), 1);
    assert_eq!(fs::read(&kept[0].copy).unwrap(), b"other's!");
    // The wait after the first looks, and one for the changed file.
    assert!(waits.get() <= 2, "{}", waits.get());
    // Two reads of each file, and those that the change repeats.
    assert!((400..=404).contains(&seen.get()), "{}", seen.get());
    for file in &files {
        assert_eq!(fs::read(&file.target).unwrap(), b"complete");
        assert!(!file.backup.exists());
    }
}

/// The same where the volume tells no last change, and its clock did not move: a second read finds the write.
#[test]
fn a_write_no_time_tells_during_a_check_is_found_by_the_second_read() {
    let b = Batch::new();
    let path = b.path("book.docx");
    fs::write(&path, b"approved").unwrap();
    let content = witness::content_of_path(&path, 8).unwrap();
    testing::on("change-time", || Err(io::Error::other(drill::Forced)));
    assert!(holds(&path, Some(&content)));
    let (target, mut is_written) = (path.clone(), false);
    testing::on("content-read", move || {
        if std::mem::replace(&mut is_written, true) {
            return Ok(());
        }
        change_unseen(&target, b"other's!")
    });
    assert!(!holds(&path, Some(&content)));
    testing::clear();
    assert_eq!(fs::read(&path).unwrap(), b"other's!");
}

/// Another program writes into the staged export while its bytes are checked.
#[test]
fn a_staged_export_written_during_its_check_is_not_removed() {
    let b = Batch::new();
    let (_journal, files) = b.prepare();
    let temp = files[0].temp.clone();
    testing::on("content-read", move || fs::write(&temp, b"another length"));
    assert!(
        files[0]
            .settle(&Looks::default(), false, &mut Vec::new(), None)
            .is_err()
    );
    testing::clear();
    assert_eq!(fs::read(&files[0].temp).unwrap(), b"another length");
    assert_eq!(fs::read(&files[0].target).unwrap(), b"old one.png");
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

/// An OS mark or extended attribute after the save dialog moves only the change time;
/// the chosen file's content is untouched and must be replaced cleanly without keeping an original.
#[test]
fn a_chosen_file_whose_change_time_alone_moved_is_replaced() {
    testing::let_time_pass();
    let b = Batch::new();
    let path = b.path("book.pdf");
    fs::write(&path, b"approved").unwrap();
    let before = witness::approval(&path).unwrap();
    let has_ctime = before
        .as_deref()
        .is_some_and(|v| witness::proves_unchanged(v, v));
    let has_lasting = witness::Seen::at_path(&path)
        .unwrap()
        .and_then(witness::Seen::lasting)
        .is_some();
    if has_ctime && !has_lasting {
        testing::clear();
        return;
    }
    let chosen = b.select("book.pdf");
    // Controlled clock hook moves only the reported change time without depending on drive xattrs.
    testing::stop_clock();
    if has_ctime {
        assert_ne!(witness::approval(&path).unwrap(), before);
    }
    let result = chosen.write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
    testing::clear();
    assert!(result.is_ok(), "unexpected failure: {result:?}");
    assert_eq!(fs::read(&path).unwrap(), b"complete");
    assert!(!b.path("book (original).pdf").exists());
}

/// S1: Another program rewrites the chosen export target in place with restored mtime and length
/// during the source lookup after the initial approval and before the steady read. Export must not
/// bind the rewritten bytes and must preserve the displaced file as a backup.
#[test]
fn an_export_keeps_backup_when_rewritten_during_lookup_before_read() {
    let b = Batch::new();
    let path = b.path("book.docx");
    fs::write(&path, b"approved").unwrap();
    let target = path.clone();
    testing::on("export-chosen", move || {
        change_unseen(&target, b"other's!")?;
        testing::sync_file(witness::path_stat(&target)?.unwrap());
        Ok(())
    });
    let chosen = b.select("book.docx");
    let result = chosen.write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
    testing::clear();
    assert!(
        matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported),
        "expected Kept, got {result:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), b"complete");
    assert_eq!(
        fs::read(b.path("book (original).docx")).unwrap(),
        b"other's!"
    );
}

/// R1: A block rewritten during the first read with size and mtime restored must not be approved;
/// Export keeps the rewritten file as a backup beside the export.
#[test]
fn an_export_keeps_backup_when_block_rewritten_during_first_read_with_restored_mtime() {
    testing::let_time_pass();
    let b = Batch::new();
    let path = b.path("book.docx");
    fs::write(&path, b"approved").unwrap();
    let has_ctime = witness::approval(&path)
        .unwrap()
        .as_deref()
        .is_some_and(|v| witness::proves_unchanged(v, v));
    if !has_ctime {
        testing::clear();
        return;
    }
    let target = path.clone();
    let mut done = false;
    testing::on("whole-read", move || {
        if !std::mem::replace(&mut done, true) {
            change_unseen(&target, b"other's!")?;
            testing::sync_file(witness::path_stat(&target)?.unwrap());
        }
        Ok(())
    });
    let chosen = b.select("book.docx");
    let result = chosen.write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
    testing::clear();
    assert!(
        matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported),
        "expected Kept, got {result:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), b"complete");
    assert_eq!(
        fs::read(b.path("book (original).docx")).unwrap(),
        b"other's!"
    );
}

/// R3: A transient read failure at choice falls back to metadata approval; a later good read in
/// Entry::reserve still completes Export cleanly without keeping a backup.
#[test]
fn an_export_succeeds_after_failed_first_read_when_later_read_succeeds() {
    testing::let_time_pass();
    let b = Batch::new();
    let path = b.path("book.docx");
    fs::write(&path, b"approved").unwrap();
    let has_ctime = witness::approval(&path)
        .unwrap()
        .as_deref()
        .is_some_and(|v| witness::proves_unchanged(v, v));
    let has_lasting = witness::Seen::at_path(&path)
        .unwrap()
        .and_then(witness::Seen::lasting)
        .is_some();
    let mut failed = false;
    testing::on("whole-read", move || {
        if !std::mem::replace(&mut failed, true) {
            return Err(io::Error::other(drill::Forced));
        }
        Ok(())
    });
    let selected = Destination::select(&path, &[], &b.store);
    if !has_ctime {
        testing::clear();
        assert!(selected.is_err());
        return;
    }
    if !has_lasting {
        testing::clear();
        return;
    }
    let chosen = selected.unwrap();
    let result = chosen.write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
    testing::clear();
    assert!(result.is_ok(), "unexpected failure: {result:?}");
    assert_eq!(fs::read(&path).unwrap(), b"complete");
    assert!(!b.path("book (original).docx").exists());
}

/// R2: Selecting an export target that equals its source refuses without reading the target bytes.
#[test]
fn selecting_source_as_export_target_reads_zero_bytes() {
    testing::let_time_pass();
    let b = Batch::new();
    let path = b.path("book.pdf");
    fs::write(&path, b"approved").unwrap();
    let has_ctime = witness::approval(&path)
        .unwrap()
        .as_deref()
        .is_some_and(|v| witness::proves_unchanged(v, v));
    testing::take_read();
    let Err(err) = Destination::select(&path, &[path.as_path()], &b.store) else {
        testing::clear();
        panic!("expected InvalidInput refusal");
    };
    let read = testing::take_read();
    testing::clear();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(
        read,
        if has_ctime {
            0
        } else {
            b"approved".len() as u64
        }
    );
}

/// U1: When an export target's change time is in the current clock tick, a rewrite of its last
/// block during the read with restored mtime hides behind that tick; once the change time later
/// moves, Export must keep the rewritten file as a backup.
#[test]
fn an_export_keeps_backup_when_block_rewritten_in_current_clock_tick_then_change_time_moves() {
    let b = Batch::new();
    let path = b.path("book.docx");
    fs::write(&path, b"approved").unwrap();
    let now_ns = i128::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    )
    .unwrap();
    testing::hold_clock(now_ns);
    let has_ctime = witness::approval(&path)
        .unwrap()
        .as_deref()
        .is_some_and(|v| witness::proves_unchanged(v, v));
    if !has_ctime {
        testing::clear();
        return;
    }

    let rewrote = std::rc::Rc::new(std::cell::Cell::new(false));
    let rewrote_hook = rewrote.clone();
    let target = path.clone();
    testing::on("whole-read", move || {
        if !rewrote_hook.replace(true) {
            change_unseen(&target, b"other's!")?;
        }
        Ok(())
    });
    let chosen = b.select("book.docx");
    if !rewrote.replace(true) {
        change_unseen(&path, b"other's!").unwrap();
    }
    testing::hold_clock(now_ns + 1);
    let result = chosen.write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
    testing::clear();

    assert!(
        matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported),
        "U1: expected Kept after non-lasting tick rewrite and ctime move, got {result:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), b"complete");
    assert_eq!(
        fs::read(b.path("book (original).docx")).unwrap(),
        b"other's!"
    );
}

/// U2: On a volume without file IDs, replacing the chosen export target with a separately prepared
/// copy holding identical bytes and mtime (different change time) keeps the backup as on main.
#[test]
fn an_export_keeps_backup_on_volume_without_file_ids_when_replaced_with_same_bytes() {
    testing::let_time_pass();
    testing::no_file_ids();
    let b = Batch::new();
    let path = b.path("book.docx");
    fs::write(&path, b"approved").unwrap();
    let has_ctime = witness::approval(&path)
        .unwrap()
        .as_deref()
        .is_some_and(|v| witness::proves_unchanged(v, v));
    if !has_ctime {
        testing::clear();
        return;
    }

    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    let chosen = b.select("book.docx");
    let replacement = b.path("book.new.docx");
    fs::write(&replacement, b"approved").unwrap();
    OpenOptions::new()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    fs::rename(&replacement, &path).unwrap();
    testing::stop_clock();

    let result = chosen.write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
    testing::clear();

    assert!(
        matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported),
        "U2: expected Kept on no-file-id replacement, got {result:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), b"complete");
    assert_eq!(
        fs::read(b.path("book (original).docx")).unwrap(),
        b"approved"
    );
}

/// F1: When an export or conversion target had a recent change time at choice, another writer
/// rewrites it in place within the same clock tick during `export-chosen` (restoring length and
/// mtime) and perceived time advances past 2 s before the read, then only the change time moves
/// before reservation. Export/conversion must keep the rewritten file as a backup.
#[test]
fn an_export_keeps_backup_when_recent_choice_ages_after_same_tick_rewrite() {
    let b = Batch::new();
    let path = b.path("book.pdf");
    fs::write(&path, b"approved").unwrap();
    let now_ns = i128::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    )
    .unwrap();
    testing::hold_clock(now_ns);
    let has_ctime = witness::approval(&path)
        .unwrap()
        .as_deref()
        .is_some_and(|v| witness::proves_unchanged(v, v));
    if !has_ctime {
        testing::clear();
        return;
    }

    let target = path.clone();
    testing::on("export-chosen", move || {
        change_unseen(&target, b"other's!")?;
        testing::let_time_pass();
        Ok(())
    });
    let chosen = b.select("book.pdf");
    testing::hold_clock(now_ns + 1);
    let result = chosen.write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
    testing::clear();

    assert!(
        matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported),
        "F1: recent choice that aged before steady_content must keep backup, got {result:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), b"complete");
    assert_eq!(
        fs::read(b.path("book (original).pdf")).unwrap(),
        b"other's!"
    );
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

/// A crash left the export under two names. Only the target that is the export goes with the rollback, not a file
/// of another program with the same bytes.
#[test]
fn a_file_with_the_bytes_of_the_export_that_took_its_place_stays() {
    for replaced in [false, true] {
        let b = Batch::new();
        let target = b.path("new.png");
        let mut entry = Entry::reserve(b.select("new.png")).unwrap();
        entry
            .stage(&mut File::open(&b.output).unwrap(), 5, &mut [0; 3], &|| {
                Ok(())
            })
            .unwrap();
        // The second link is still counted when the target is another file already.
        let second = if replaced {
            b.path("second")
        } else {
            target.clone()
        };
        if fs::hard_link(&entry.temp, second).is_err() {
            return;
        }
        if replaced {
            fs::write(&target, b"first").unwrap();
        }
        let installed = entry
            .settle(&Looks::default(), false, &mut Vec::new(), None)
            .unwrap();
        assert_eq!(installed, !replaced);
        assert!(!entry.temp.exists());
        assert_eq!(target.exists(), replaced);
    }
}

/// Another program writes into the staged export, and puts its size and time back.
#[test]
fn a_staged_export_changed_without_a_trace_is_not_removed() {
    let b = Batch::new();
    let (_journal, files) = b.prepare();
    change_unseen(&files[0].temp, b"other").unwrap();
    assert!(
        files[0]
            .settle(&Looks::default(), false, &mut Vec::new(), None)
            .is_err()
    );
    assert_eq!(fs::read(&files[0].temp).unwrap(), b"other");
    assert_eq!(fs::read(&files[0].target).unwrap(), b"old one.png");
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

/// Without the locks of the names it takes the common one. Without that nobody can tell who else writes.
#[test]
fn an_export_needs_the_common_lock_and_not_those_of_the_names() {
    use crate::store::name_locks::{self, COMMON, FOLDER};
    let b = Batch::new();
    let state = b.dir.path().join("state");
    fs::create_dir(&state).unwrap();
    name_locks::begin(&state);
    fs::create_dir(state.join(COMMON)).unwrap();
    let Err(Failure::Failed(refused)) = b.publish(&|| Ok(())) else {
        panic!("an export went on without a lock");
    };
    assert_eq!(name_locks::unknown(&refused), Some(&*state));
    assert!(!b.path("out-001.png").exists() && !b.path("out-002.png").exists());
    fs::remove_dir(state.join(COMMON)).unwrap();

    fs::write(state.join(FOLDER), b"in the way").unwrap();
    let outputs = b.publish(&|| Ok(())).unwrap();
    assert_eq!(fs::read(&outputs[0]).unwrap(), b"first");
    assert_eq!(fs::read(&outputs[1]).unwrap(), b"second");
    assert_eq!(fs::read(state.join(FOLDER)).unwrap(), b"in the way");
}

#[cfg(unix)]
#[test]
fn publication_flush_failure_aborts_export_before_commit() {
    for replace in [false, true] {
        let b = Batch::new();
        let target = b.path("out.png");
        if replace {
            fs::write(&target, b"old").unwrap();
        }
        testing::on("parent-dir-sync", || {
            Err(io::Error::from_raw_os_error(libc::EIO))
        });
        assert!(
            b.select("out.png")
                .write(&b.store, &|| Ok(()), |file| file.write_all(b"new"))
                .is_err()
        );
        testing::clear();
        if replace {
            assert_eq!(fs::read(&target).unwrap(), b"old");
        } else {
            assert!(!target.exists());
        }
    }
}

#[test]
fn publication_flush_recovery_locks_every_destination() {
    let (batch, files, _) = abandoned();
    let paths = files
        .iter()
        .map(|file| file.target.clone())
        .collect::<Vec<_>>();
    let store = batch.store.clone();
    testing::on("export-settle", move || {
        assert!(
            paths
                .iter()
                .all(|path| Destination::select(path, &[], &store).is_err())
        );
        Ok(())
    });
    let kept = settled(&batch.store);
    assert_eq!(fs::read(&files[0].target).unwrap(), b"first");
    assert_eq!(fs::read(&kept[0].copy).unwrap(), b"old one.png");
}

#[cfg(unix)]
#[test]
fn publication_flush_of_the_removed_plan_protects_the_commit_on_restart() {
    for cut in ["full-sync", "export-plan-flushed", "export-mark-removed"] {
        let (batch, files, folder) = abandoned();
        files[1].install(&|| Ok(())).unwrap();
        fs::write(folder.join(COMMIT), b"1").unwrap();
        let plan = folder.join(PLAN);
        let before = fs::read(&plan).unwrap();
        testing::on(cut, move || {
            if plan.exists() {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(libc::EIO))
            }
        });
        let recovered = recover([batch.store.as_path()]);
        testing::clear();
        assert_eq!(recovered.problems.len(), 1, "{cut}");
        assert_eq!(folder.join(COMMIT).exists(), cut != "export-mark-removed");
        // Only a deletion whose flush failed can be undone by a power cut.
        if cut == "full-sync" {
            fs::write(folder.join(PLAN), before).unwrap();
        }
        settled(&batch.store);
        assert_eq!(fs::read(&files[0].target).unwrap(), b"first");
        assert_eq!(fs::read(&files[1].target).unwrap(), b"second");
    }
}

#[test]
fn an_export_marker_that_did_not_sync_waits_before_retiring_any_original() {
    for replace in [false, true] {
        for case in ["normal", "failed retirement", "lost marker"] {
            let b = Batch::new();
            let target = b.path("out.png");
            if replace {
                fs::write(&target, b"old").unwrap();
            }
            let root = b.store.join("export-recovery");
            let watch = root.clone();
            testing::on("atomic-directory-sync", move || {
                if fs::read_dir(&watch)?
                    .any(|entry| entry.is_ok_and(|entry| entry.path().join(COMMIT).is_file()))
                {
                    return Err(io::Error::other(drill::Forced));
                }
                Ok(())
            });
            let result = b
                .select("out.png")
                .write(&b.store, &|| Ok(()), |file| file.write_all(b"new"));
            testing::clear();
            let failure = result.unwrap_err();
            assert!(
                matches!(&failure, Failure::Unconfirmed(_, paths) if paths.len() == 1 && paths[0] == target)
            );
            let strings = crate::shell::catalog::Strings::default();
            assert!(
                failure
                    .notice(&strings)
                    .contains(strings.text("errors.export.completionUnconfirmed"))
            );

            let folder = fs::read_dir(root).unwrap().next().unwrap().unwrap().path();
            let plan = fs::read(folder.join(PLAN)).unwrap();
            let files: Vec<Entry> = serde_json::from_slice(&plan).unwrap();
            let file = &files[0];
            let mark = folder.join(COMMIT);
            assert_eq!(fs::read(&mark).unwrap(), b"1");
            assert_eq!(fs::read(&target).unwrap(), b"new");
            assert_eq!(file.backup.exists(), replace);
            if replace {
                assert_eq!(fs::read(&file.backup).unwrap(), b"old");
            }

            // The process that exported ends, and with it its lock on the record.
            let owner = folder.join(scratch::OWNER_FILE);
            fs::remove_file(&owner).unwrap();
            fs::write(&owner, b"").unwrap();
            // Even a later start must not settle a visible marker until its directory syncs.
            testing::on("export-commit-sync", || {
                Err(io::Error::other(drill::Forced))
            });
            let waiting = recover([b.store.as_path()]);
            testing::clear();
            assert_eq!(waiting.problems.len(), 1);
            assert!(waiting.notices(&strings).iter().any(|notice| {
                notice.contains(strings.text("errors.export.completionUnconfirmed"))
            }));
            assert!(mark.is_file() && folder.join(PLAN).is_file());
            assert_eq!(file.backup.exists(), replace);
            assert_eq!(fs::read(&target).unwrap(), b"new");

            if case == "lost marker" {
                // Power loss can undo the unsynced rename. The previous bytes are still available.
                fs::remove_file(&mark).unwrap();
            } else if case == "failed retirement" {
                testing::on("export-plan-removed", || {
                    Err(io::Error::other(drill::Forced))
                });
                let waiting = recover([b.store.as_path()]);
                testing::clear();
                assert_eq!(waiting.problems.len(), 1);
                assert!(mark.is_file());
                assert_eq!(fs::read(&target).unwrap(), b"new");
                // A plan deletion that has not been synced can come back, but its confirmed marker stays.
                fs::write(folder.join(PLAN), &plan).unwrap();
            }
            // A visible export stays after a restart; without its marker the replaced file comes back beside it.
            let kept = settled(&b.store);
            assert!(!folder.exists());
            assert_eq!(fs::read(&target).unwrap(), b"new");
            let restored = usize::from(replace && case == "lost marker");
            assert_eq!(kept.len(), restored);
            for kept in &kept {
                assert_eq!(fs::read(&kept.copy).unwrap(), b"old");
            }
            assert!(!file.backup.exists());
        }
    }
}

#[test]
fn publication_flush_stalled_second_file_cannot_race_a_new_export() {
    use crate::store::reach::drills;
    use std::{sync::mpsc, thread, time::Duration};
    let (batch, files, folder) = abandoned();
    let later = files[1].target.clone();
    let store = batch.store.clone();
    let (answer, waiting) = mpsc::channel();
    let (block, blocked_read) = mpsc::channel();
    let worker = thread::spawn(move || {
        block.send(drills::Dead::in_reads(&later)).unwrap();
        let result = recover([store.as_path()]);
        let _ = answer.send(result);
        drills::next_start(&later);
    });
    let drive = blocked_read.recv_timeout(Duration::from_secs(10)).unwrap();
    let result = waiting.recv_timeout(Duration::from_secs(8));
    let refused = Destination::select(&files[0].target, &[], &batch.store).is_err();
    let blocked = lease::is_free(&files[1].target).is_err();
    let independent = batch
        .select("elsewhere.png")
        .write(&batch.store, &|| Ok(()), |out| out.write_all(b"other"));
    drive.answer();
    worker.join().unwrap();
    assert_eq!(result.unwrap().problems.len(), 1);
    assert!(refused && blocked && independent.is_ok());
    let deadline = Instant::now() + Duration::from_secs(10);
    while scratch::lock_owner(&folder).unwrap().is_none() {
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    assert!(folder.join(PLAN).exists());
    assert_eq!(fs::read(&files[0].target).unwrap(), b"first");
    assert!(files[1].temp.exists());
    let kept = settled(&batch.store);
    assert_eq!(fs::read(&files[0].target).unwrap(), b"first");
    assert_eq!(fs::read(&kept[0].copy).unwrap(), b"old one.png");
}

#[test]
fn a_late_export_rename_is_reported_once_after_restart() {
    use std::time::Duration;
    let (batch, files, folder) = abandoned();
    // Only the displaced original can still identify this volume.
    record(&folder, &files[..1]).unwrap();
    let target = &files[0].target;
    let copy = batch.path("one (original).png");
    let other = batch.path("another.png");
    fs::write(&other, b"another writer").unwrap();
    fs::rename(other, target).unwrap();
    let drive = reach::drills::Dead::in_rename(&copy);
    let (_, groups) = pending([batch.store.as_path()]);
    let owner = std::sync::Arc::new(());
    let claim = std::sync::Arc::downgrade(&owner);
    let first = settle(groups.into_values().next().unwrap(), owner);
    assert!(lease::restoring(target) && claim.upgrade().is_some());
    assert_eq!(first.problems.len(), 1);
    assert!(first.kept.is_empty() && files[0].backup.exists() && !copy.exists());
    first.told();
    drive.answer();
    reach::drills::next_start(&copy);
    let deadline = Instant::now() + Duration::from_secs(10);
    while scratch::lock_owner(&folder).unwrap().is_none()
        || lease::restoring(target)
        || claim.upgrade().is_some()
    {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(fs::read(&copy).unwrap(), b"old one.png");
    assert!(!files[0].backup.exists());
    let strings = crate::shell::catalog::Strings::default();
    let shown = |start: &Recovered| {
        start
            .notices(&strings)
            .into_iter()
            .filter(|text| text.contains(&copy.display().to_string()))
            .count()
    };
    let next = recover([batch.store.as_path()]);
    assert_eq!(shown(&next), 1);
    next.told();
    assert_eq!(shown(&recover([batch.store.as_path()])), 0);
    assert_eq!(fs::read(target).unwrap(), b"another writer");
    assert_eq!(fs::read(&files[1].target).unwrap(), b"old two.png");
}

#[cfg(unix)]
#[test]
fn a_failed_export_restore_flush_keeps_the_plan_until_confirmed() {
    for code in [libc::EIO, libc::ENOSPC, libc::EDQUOT, libc::EROFS] {
        let (batch, files, folder) = abandoned();
        fs::remove_file(&files[0].target).unwrap();
        testing::on("parent-dir-sync", move || {
            Err(io::Error::from_raw_os_error(code))
        });
        for _ in 0..2 {
            let start = recover([batch.store.as_path()]);
            assert_eq!(fs::read(&files[0].target).unwrap(), b"old one.png");
            assert_eq!(start.problems.len(), 1, "errno {code}");
            assert!(folder.join(PLAN).is_file());
        }
        testing::clear();
        settled(&batch.store);
        assert!(!folder.exists());
        assert_eq!(fs::read(&files[0].target).unwrap(), b"old one.png");
    }
}

#[cfg(unix)]
#[test]
fn only_a_durably_absent_export_plan_allows_marker_cleanup() {
    let (batch, files, folder) = abandoned();
    let mark = folder.join(COMMIT);
    fs::write(&mark, b"1").unwrap();
    let plan = folder.join(PLAN);
    fs::write(&plan, b"invalid").unwrap();
    assert_eq!(recover([batch.store.as_path()]).problems.len(), 1);
    assert!(mark.exists() && plan.exists());
    fs::remove_file(&plan).unwrap();
    testing::full_sync_answers(testing::EIO);
    let _ = recover([batch.store.as_path()]);
    testing::clear();
    assert!(mark.exists());
    settled(&batch.store);
    assert!(!folder.exists());
    assert_eq!(fs::read(&files[0].target).unwrap(), b"first");
    assert_eq!(fs::read(&files[0].backup).unwrap(), b"old one.png");
}

#[test]
fn the_displaced_export_waits_for_its_durable_kept_name() {
    for point in [
        "manifest-temp-written",
        "atomic-directory-sync",
        "kept-synced",
        "kept-listed",
    ] {
        let (batch, files, folder) = abandoned();
        let file = &files[0];
        let other = batch.path("third.png");
        fs::write(&other, b"another writer").unwrap();
        fs::rename(other, &file.target).unwrap();
        let copy = batch.path("one (original).png");
        testing::on(point, || Err(io::Error::other(drill::Forced)));
        let interrupted = recover([batch.store.as_path()]);
        testing::clear();
        assert_eq!(interrupted.problems.len(), 1, "{point}");
        assert!(folder.join(PLAN).exists() && !copy.exists(), "{point}");
        assert_eq!(fs::read(&file.backup).unwrap(), b"old one.png");
        let resumed = recover([batch.store.as_path()]);
        assert!(
            resumed.problems.is_empty(),
            "{point}: {:?}",
            resumed.problems
        );
        assert_eq!(resumed.kept.len(), 1, "{point}");
        assert_eq!(resumed.kept[0].copy, copy);
        assert_eq!(fs::read(&copy).unwrap(), b"old one.png");
        assert_eq!(fs::read(&file.target).unwrap(), b"another writer");
        resumed.told();
        assert!(settled(&batch.store).is_empty());
    }
}

#[test]
fn dismissing_a_kept_copy_before_retirement_preserves_the_new_batch_notice() {
    let (batch, files, folder) = abandoned();
    let journal = folder.clone();
    testing::on("atomic-directory-sync", move || {
        if !kept_notices::batch(&journal)?.paths[0].is_empty() {
            return Err(io::Error::other(drill::Forced));
        }
        Ok(())
    });
    let start = || recover([batch.store.as_path()]);
    let first = start();
    testing::clear();
    assert_eq!(first.kept.len(), 1);
    assert!(first.batches.is_empty() && folder.join(PLAN).is_file());
    first.told();
    let resumed = start();
    assert!(resumed.problems.is_empty() && resumed.kept.is_empty());
    assert_eq!(resumed.batches.len(), 1);
    assert_eq!(fs::read(&first.kept[0].copy).unwrap(), b"old one.png");
    assert_eq!(fs::read(&files[0].target).unwrap(), b"first");
    let lock = scratch::lock_owner(&folder).unwrap().unwrap();
    resumed.told();
    let mut replacement = kept_notices::ExportBatch {
        paths: [vec!["later.png".to_owned()], vec![], vec![]],
        ..Default::default()
    };
    kept_notices::record_batch(&folder, &mut replacement).unwrap();
    scratch::release(lock);
    let replay = start();
    assert_eq!(replay.batches, [(folder.clone(), replacement)]);
    replay.told();
    assert!(!folder.exists());
}

#[test]
fn a_kept_export_names_the_full_path_and_dismissal_after_retirement_is_a_noop() {
    let (batch, _, folder) = abandoned();
    let recovered = recover([batch.store.as_path()]);
    let mut kept = Kept {
        target: recovered.kept[0].target.clone(),
        copy: recovered.kept[0].copy.clone(),
        exported: true,
        receipt: None,
    };
    let strings = crate::shell::catalog::Strings::default();
    assert!(
        kept.notice(&strings)
            .contains(&kept.copy.display().to_string())
    );
    kept.exported = false;
    assert!(
        kept.notice(&strings)
            .contains(&kept.copy.display().to_string())
    );
    let receipt = recovered
        .messages(&strings)
        .into_iter()
        .find_map(|(_, receipt)| receipt)
        .unwrap();
    receipt.acknowledge().unwrap();
    assert!(!folder.exists());
    receipt.acknowledge().unwrap();
    assert!(!folder.exists());
    // A late callback wrote a marker just as the retired owner disappeared.
    fs::create_dir(&folder).unwrap();
    kept_notices::dismiss_export(&folder, receipt.batch.as_deref(), &receipt.copies).unwrap();
    assert!(recover([batch.store.as_path()]).problems.is_empty());
    assert!(!folder.exists());
    let mut problems = Vec::new();
    report(
        &mut problems,
        folder,
        io::Error::from(io::ErrorKind::TimedOut).into(),
    );
    assert!(problems.is_empty());
}

#[test]
fn a_stale_batch_dismissal_does_not_clear_a_later_identical_outcome() {
    let (batch, _, folder) = abandoned();
    let start = || recover([batch.store.as_path()]);
    let shown = start();
    assert_eq!(shown.batches.len(), 1);
    let lock = scratch::lock_owner(&folder).unwrap().unwrap();
    let mut outcome = kept_notices::batch(&folder).unwrap();
    let old_id = outcome.receipt.clone();
    kept_notices::record_batch(&folder, &mut outcome).unwrap();
    assert_ne!(outcome.receipt, old_id);
    scratch::release(lock);
    shown.told();
    let later = start();
    assert_eq!(later.batches.len(), 1);
    later.told();
    assert!(!folder.exists());
}

#[test]
fn a_retry_that_finds_the_whole_batch_clears_the_old_partial_notice() {
    let (batch, files, folder) = abandoned();
    let journal = folder.clone();
    testing::on("atomic-directory-sync", move || {
        if !kept_notices::batch(&journal)?.paths[0].is_empty() {
            return Err(io::Error::other(drill::Forced));
        }
        Ok(())
    });
    let start = || recover([batch.store.as_path()]);
    assert_eq!(start().problems.len(), 1);
    testing::clear();
    assert!(
        folder.join(PLAN).is_file() && !kept_notices::batch(&folder).unwrap().paths[0].is_empty()
    );
    fs::write(&files[1].target, b"second").unwrap();
    assert!(start().problems.is_empty());
    assert!(!folder.join(PLAN).exists());
    let replay = start();
    let messages = replay.notices(&crate::shell::catalog::Strings::default());
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("one (original).png") && !messages[0].contains("two.png"));
    replay.told();
    assert!(!folder.exists());
}

#[test]
fn a_second_crash_still_names_the_partial_batch_and_the_renumbered_stage() {
    let (b, files, folder) = abandoned();
    let stage = &files[1].temp;
    let other = b.path("remounted");
    fs::copy(stage, &other).unwrap();
    fs::rename(other, stage).unwrap();
    testing::on("export-plan-removed", || {
        Err(io::Error::other(drill::Forced))
    });
    let start = || recover([b.store.as_path()]);
    assert_eq!(start().problems.len(), 1);
    testing::clear();
    assert!(!folder.join(PLAN).exists());
    let strings = crate::shell::catalog::Strings::default();
    for _ in 0..2 {
        let notices = start().notices(&strings);
        assert_eq!(notices.len(), 1, "{notices:?}");
        let (done, missing) = notices[0].split_once("Missing or unverified: ").unwrap();
        assert!(done.contains("one.png") && missing.contains("two.png"));
        assert!(
            missing.contains(&stage.display().to_string())
                && missing.contains("one (original).png")
        );
    }
    start().told();
    assert!(start().notices(&strings).is_empty() && !folder.exists());
    assert_eq!(fs::read(stage).unwrap(), b"second");
}

#[test]
fn kept_export_receipts_outlive_the_plan_until_the_reader_is_told() {
    const STORE: &str = "EVB_TEST_RECEIPT_STORE";
    const CUT: &str = "EVB_TEST_RECEIPT_CUT";
    if let Some(store) = std::env::var_os(STORE) {
        if std::env::var_os(CUT).is_some() {
            testing::on("export-plan-removed", || std::process::exit(73));
        }
        let first = recover([Path::new(&store)]);
        assert!(first.problems.is_empty() && first.kept.len() == 1);
        std::process::exit(74); // Startup has its notices, but no window has shown them.
    }
    for (cut, removed) in [(false, false), (true, false), (false, true)] {
        let (batch, files, folder) = abandoned();
        let target = &files[0].target;
        let other = batch.path("another.png");
        fs::write(&other, b"other program").unwrap();
        fs::rename(other, target).unwrap();
        let copy = batch.path("one (original).png");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "output::publication::tests::kept_export_receipts_outlive_the_plan_until_the_reader_is_told"]).env(STORE, &batch.store);
        if cut {
            child.env(CUT, "1");
        }
        assert_eq!(
            child.status().unwrap().code(),
            Some(if cut { 73 } else { 74 })
        );
        let start = || recover([batch.store.as_path()]);
        assert!(!folder.join(PLAN).exists());
        assert!(folder.join(scratch::OWNER_FILE).is_file());
        assert_eq!(fs::read(&copy).unwrap(), b"old one.png");
        if removed {
            fs::remove_file(&copy).unwrap();
        }
        for _ in 0..2 {
            let next = start();
            assert!(next.problems.is_empty(), "{:?}", next.problems);
            let messages = next.notices(&crate::shell::catalog::Strings::default());
            assert_eq!(messages.len(), 1);
            assert!(messages[0].contains("one.png") && messages[0].contains("two.png"));
            if removed {
                assert!(next.kept.is_empty() && !messages[0].contains("one (original).png"));
                continue;
            }
            assert_eq!(next.kept.len(), 1);
            assert_eq!(next.kept[0].copy, copy);
            assert!(
                next.notices(&crate::shell::catalog::Strings::default())[0]
                    .contains(&copy.display().to_string())
            );
            assert!(folder.join(scratch::OWNER_FILE).is_file());
        }
        start().told();
        assert!(start().kept.is_empty());
        assert!(!folder.exists());
        assert_eq!(fs::read(target).unwrap(), b"other program");
    }
}

#[test]
fn an_unverified_kept_export_survives_acknowledging_its_verified_sibling() {
    let (batch, files, folder) = abandoned();
    files[1].install(&|| Ok(())).unwrap();
    for file in &files {
        let other = batch.path("third.png");
        fs::write(&other, b"another program").unwrap();
        fs::rename(other, &file.target).unwrap();
    }
    let start = || recover([batch.store.as_path()]);
    assert_eq!(start().kept.len(), 2);
    let list = kept_notices::path(&folder);
    let entries: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(&list).unwrap()).unwrap();
    let aged: BTreeMap<_, _> = entries
        .into_iter()
        .map(|(key, path)| {
            let Some((owner, record)) = key.split_once('\n') else {
                return (key, path);
            };
            if owner.is_empty() {
                return (key, path);
            }
            let (record, kept) = record.split_once('\n').unwrap();
            let value: serde_json::Value = serde_json::from_str(record).unwrap();
            let old = record.replace(&format!("\"seen\":{}", value["seen"]), "\"seen\":1");
            assert_ne!(old, record);
            (format!("{owner}\n{old}\n{kept}"), path)
        })
        .collect();
    fs::write(&list, serde_json::to_vec(&aged).unwrap()).unwrap();
    assert_eq!(start().kept.len(), 2); // Exit before presentation after a long absence.
    let changed = batch.path("two (original).png");
    fs::write(&changed, b"edited by another program").unwrap();
    let both = start();
    assert_eq!(both.kept.len(), 2);
    let lock = scratch::lock_owner(&folder).unwrap().unwrap();
    both.told();
    scratch::release(lock);
    // The verified receipt was dismissed while the owner was still working.
    let next = start();
    assert_eq!(next.kept.len(), 1);
    assert_eq!(next.kept[0].copy, changed);
    let strings = crate::shell::catalog::Strings::default();
    let expected = KeptOriginal::new(&files[1].target, changed.clone(), KeptCause::Unverified);
    assert_eq!(
        next.notices(&strings),
        [kept_notices::format_notice(&expected, &strings)]
    );
    next.told();
    assert_eq!(start().kept.len(), 1);
    assert_eq!(fs::read(&changed).unwrap(), b"edited by another program");
    fs::remove_file(changed).unwrap();
    assert!(start().kept.is_empty() && !folder.exists());
    assert_eq!(
        fs::read(batch.path("one (original).png")).unwrap(),
        b"old one.png"
    );
}
