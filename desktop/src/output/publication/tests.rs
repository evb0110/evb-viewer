use super::*;
use crate::store::drill::testing;
use std::collections::BTreeMap;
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

/// The originals kept while every record under `store` was settled.
fn settled(store: &Path) -> Vec<Kept> {
    let recovered = recover([store]);
    assert!(recovered.problems.is_empty(), "{:?}", recovered.problems);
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
            copy: b.path("one (original).png")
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
    let batch = Batch::new();
    let (journal, files) = batch.prepare();
    files[0].install().unwrap();
    assert_eq!(fs::read(batch.path("one.png")).unwrap(), b"first");
    let folder = journal.path().with_file_name("evb-job-abandoned");
    fs::create_dir(&folder).unwrap();
    File::create_new(folder.join(scratch::OWNER_FILE)).unwrap();
    fs::copy(journal.path().join(PLAN), folder.join(PLAN)).unwrap();
    (batch, files, folder)
}

/// An interrupted write under `root`, for the tests of start-up. Settling it gives `target` its
/// old bytes and removes `record`.
pub(crate) struct Interrupted {
    pub root: PathBuf,
    pub target: PathBuf,
    pub record: PathBuf,
    _batch: Batch,
}

impl Interrupted {
    pub fn new() -> Self {
        let (batch, files, record) = abandoned();
        Self {
            root: batch.store.clone(),
            target: files[0].target.clone(),
            record,
            _batch: batch,
        }
    }

    pub fn settled(&self) -> bool {
        let old = fs::read(&self.target).unwrap() == b"old one.png";
        assert_eq!(old, !self.record.exists());
        old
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
        assert!(recovered.kept.is_empty());
        assert_eq!(fs::read(profile.path("one.png")).unwrap(), b"old one.png");
        assert!(!files[0].backup.exists() && !folder.exists());
    }
}

/// The record of a kept original is gone after this start. So the reader is told where it is now,
/// also when another root or another record under the same root fails.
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
        assert!(!folder.exists(), "{failure}");
        let copy = batch.path("one (original).png");
        assert_eq!(fs::read(&copy).unwrap(), b"old one.png");
        let notices = recovered.notices(&strings);
        assert_eq!(notices.len(), 2, "{failure}: {notices:?}");
        assert!(notices[0].contains(&copy.display().to_string()));
        assert_eq!(
            notices[1],
            strings.text("errors.export.restoredOnNextStart")
        );
    }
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
        assert_eq!(recover([b.store.as_path()]).problems.len(), 1);
        assert_eq!(fs::read(b.path("one.png")).unwrap(), b"first");
        assert_eq!(fs::read(&b.output).unwrap(), b"firstsecond");
        fs::copy(journal.path().join(PLAN), abandoned.join(PLAN)).unwrap();
        drop(journal);
        settled(&b.store);
        settled(&b.store);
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

    /// Disconnects the drive of `folder`: the files are gone and the record under `store` names another
    /// volume than the one their place is on now. Answers the record as it was, for `plug`.
    pub fn unplug(&self, store: &Path) -> Vec<u8> {
        fs::rename(&self.folder, self.folder.with_extension("away")).unwrap();
        let path = Self::record(store).unwrap();
        let record = fs::read(&path).unwrap();
        let mut files: Vec<Entry> = serde_json::from_slice(&record).unwrap();
        for file in &mut files {
            let own = format!(":{}:{}", file.device, file.inode);
            file.device += 1;
            let other = format!(":{}:{}", file.device, file.inode);
            file.staged = file.staged.as_ref().map(|fact| fact.replace(&own, &other));
        }
        fs::write(path, serde_json::to_vec(&files).unwrap()).unwrap();
        record
    }

    /// The drive is back.
    pub fn plug(&self, store: &Path, record: &[u8]) {
        fs::rename(self.folder.with_extension("away"), &self.folder).unwrap();
        fs::write(Self::record(store).unwrap(), record).unwrap();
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

    /// The files once the record is settled: both exports after the commit, none before it.
    pub fn settled(&self) -> BTreeMap<String, String> {
        let is_committed = self.at == "export-committed";
        let old = if is_committed { "first" } else { "old" };
        let mut files = vec![
            ("old.tif", old),
            ("spool", "firstsecond"),
            (".0123456789abcdef.tmp", "unrelated"),
        ];
        files.extend(is_committed.then_some(("new.tif", "second")));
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
        for _ in 0..2 {
            assert!(settled(&b.store).is_empty());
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
        let record = cut.unplug(&b.store);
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
        cut.plug(&b.store, &record);
        assert!(settled(&b.store).is_empty());
        assert_eq!(cut.files(), cut.settled(), "{at}");
        assert_eq!(Cut::record(&b.store), None);
    }
}

/// The reader deleted the folder. Nothing is left to settle, so the record goes.
#[test]
fn a_record_whose_folder_was_deleted_is_done() {
    let b = Batch::new();
    let folder = b.path("out");
    Cut::new(folder.clone(), &b.store, "export-installed");
    fs::remove_dir_all(folder).unwrap();
    assert!(settled(&b.store).is_empty());
    assert_eq!(Cut::record(&b.store), None);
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
