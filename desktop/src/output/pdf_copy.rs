//! A new PDF beside the document (Extract, Optimize), published through the shared output destination.
use super::{
    publication::{Destination, Failure},
    snapshot::check,
};
use crate::{
    engine::{Error, UserReason},
    jobs::Stop,
    shell::catalog::Strings,
};
#[cfg(test)]
use std::io;
use std::{
    fs::File,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// An approved destination for a new PDF.
pub struct PdfCopy {
    destination: Destination,
    path: PathBuf,
    store: PathBuf,
}

/// A PDF this app wrote, by which it is known again.
#[derive(Clone, Debug)]
pub struct Written {
    pub losses: Vec<crate::pilot_edit::combine::FileLoss>,
    pub signature_warning: bool,
    pub lost_rights: bool,
    pub path: PathBuf,
    /// The `content-v2` fact of its bytes.
    pub content: String,
}

impl PdfCopy {
    /// As `select`, for a worker that begins after the chooser `closed`.
    pub fn select_since(
        closed: SystemTime,
        path: PathBuf,
        source: &super::Source,
        strings: &Strings,
    ) -> Result<Self, Error> {
        let copy = Self::select(path, &source.protected(), source.store.root(), strings)?;
        copy.destination.check_originals(source).map_err(|error| {
            Error::new(
                "destination",
                super::OutputNotice::selection_failure(&copy.path, error, strings).line,
            )
        })?;
        super::in_time(&copy.path, closed, strings)
            .map_err(|notice| Error::new("destination", notice.line))?;
        Ok(copy)
    }

    /// Captures the destination's state. A name without `.pdf` gets it, but never replaces a file.
    pub fn select(
        mut path: PathBuf,
        inputs: &[&Path],
        store: &Path,
        strings: &Strings,
    ) -> Result<Self, Error> {
        let chosen = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
        if !chosen {
            path.as_mut_os_string().push(".pdf");
        }
        let destination = Destination::select(&path, inputs, store).map_err(|error| {
            Error::new(
                "destination",
                super::OutputNotice::selection_failure(&path, error, strings).line,
            )
        })?;
        // Appending a suffix cannot grant permission to overwrite the resulting name.
        if !chosen && destination.existed() {
            return Err(
                Error::new("destination", strings.text("errors.export.nameTaken"))
                    .with_reason(UserReason::OutputNameTaken),
            );
        }
        Ok(Self {
            destination,
            path,
            store: store.to_path_buf(),
        })
    }

    /// Streams `output` into the guarded staging file and promotes it only if the
    /// captured target state still holds.
    pub fn write(self, output: &Path, strings: &Strings) -> Result<Written, Error> {
        self.write_unless(&Stop::default(), output, strings)
    }

    /// As `write`. A stop before the promotion leaves the destination as it was.
    pub(super) fn write_unless(
        self,
        stop: &Stop,
        output: &Path,
        strings: &Strings,
    ) -> Result<Written, Error> {
        self.publish(stop, output).map_err(|failure| {
            if failure.cancelled(stop) {
                return Error::new("cancelled", "Job stopped");
            }
            let uncertain = !matches!(failure, Failure::Failed(_));
            let report = failure.report(strings);
            if let Some(detail) = report.detail {
                crate::app_log::error(&format!("output publication failed: {detail}"));
            }
            let error = Error::new("destination", report.line);
            if uncertain {
                error.with_reason(UserReason::PublicationUncertain)
            } else {
                error
            }
        })
    }

    pub(super) fn publish(self, stop: &Stop, output: &Path) -> Result<Written, Failure> {
        let Self {
            destination,
            path,
            store,
        } = self;
        let (content, lost_rights) = destination.write(&store, &|| check(stop), |file| {
            let mut input = File::open(output)?;
            let length = input.metadata()?.len();
            super::publication::copy_blocks(
                file,
                &mut input,
                length,
                &mut vec![0; super::publication::COPY_BLOCK],
                &|| check(stop),
            )
        })?;
        Ok(Written {
            path,
            content,
            lost_rights,
            signature_warning: false,
            losses: Vec::new(),
        })
    }
}

/// The next write over a file in `folder` ends with that file kept beside the new one, or still under its
/// hidden name.
#[cfg(test)]
pub(crate) fn disturb_next_write(folder: &Path, is_kept: bool) {
    use crate::store::drill::testing::on;
    if is_kept {
        let folder = folder.to_owned();
        on("export-committed", move || {
            for entry in std::fs::read_dir(&folder)? {
                let hidden = entry?.path();
                if hidden.extension().is_some_and(|kind| kind == "tmp") {
                    std::fs::write(&hidden, b"written by another program")?;
                }
            }
            Ok(())
        });
    } else {
        on("export-installed", || {
            Err(io::Error::other("the disk went away"))
        });
        on("export-restore", || {
            Err(io::Error::other("the disk went away"))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::drill::testing;
    use std::fs;

    fn assert_no_stage_files(dir: &Path) {
        let leftovers: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "unexpected leftover stage files in {}: {leftovers:?}",
            dir.display()
        );
    }

    struct ClearHooks;

    impl Drop for ClearHooks {
        fn drop(&mut self) {
            testing::clear();
        }
    }

    #[test]
    fn cancelled_pdf_staging_does_not_copy_and_verify_a_whole_book() {
        // At reservation and again one block into a multi-block copy.
        for point in ["atomic-directory-sync", "export-block-written"] {
            let _clear = ClearHooks;
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("copy.pdf");
            let candidate = dir.path().join("book.pdf");
            fs::write(&target, b"original").unwrap();
            let book = vec![7; 2 * 1024 * 1024];
            fs::write(&candidate, &book).unwrap();
            let strings = Strings::default();
            let copy =
                PdfCopy::select(target.clone(), &[], &dir.path().join("store"), &strings).unwrap();
            let stop = Stop::default();
            let stopping = stop.clone();
            testing::on(point, move || {
                if point == "export-block-written" {
                    assert!(
                        !stopping.stopped(),
                        "another block was written after cancellation"
                    );
                }
                stopping.stop();
                Ok(())
            });
            testing::take_read();
            assert!(copy.write_unless(&stop, &candidate, &strings).is_err());
            assert!(stop.stopped());
            assert!(
                testing::take_read() < book.len() as u64,
                "read the whole staged PDF after Cancel"
            );
            assert_eq!(fs::read(target).unwrap(), b"original");
            assert_no_stage_files(dir.path());
        }
    }

    #[test]
    fn cancelling_during_the_staged_pdf_flush_skips_verification() {
        let _clear = ClearHooks;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("copy.pdf");
        let candidate = dir.path().join("book.pdf");
        fs::write(&candidate, b"book").unwrap();
        let strings = Strings::default();
        let copy =
            PdfCopy::select(target.clone(), &[], &dir.path().join("store"), &strings).unwrap();
        let stop = Stop::default();
        let stopping = stop.clone();
        testing::on("export-block-written", move || {
            let stopping = stopping.clone();
            testing::on("full-sync", move || {
                stopping.stop();
                Ok(())
            });
            Ok(())
        });
        testing::take_read();
        assert_eq!(
            copy.write_unless(&stop, &candidate, &strings)
                .unwrap_err()
                .code,
            "cancelled"
        );
        assert_eq!(testing::take_read(), 0);
        assert!(!target.exists());
        assert_no_stage_files(dir.path());
    }

    /// A stopped extraction leaves the destination whole: the old file, or none.
    #[test]
    fn a_stop_before_the_promotion_leaves_the_destination_as_it_was() {
        let _clear = ClearHooks;
        let strings = Strings::default();
        for (existed, point) in [
            (false, "export-promote"),
            (true, "export-promote"),
            (false, "export-create"),
            (true, "s4-checked"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = dir.path().join("store");
            let source = dir.path().join("source.pdf");
            let candidate = dir.path().join("candidate.pdf");
            let target = dir.path().join("copy.pdf");
            fs::write(&source, b"source-bytes").unwrap();
            fs::write(&candidate, b"new-bytes").unwrap();
            if existed {
                fs::write(&target, b"old-bytes").unwrap();
            }
            let copy =
                PdfCopy::select(target.clone(), &[source.as_path()], &store, &strings).unwrap();
            let stop = Stop::default();
            let stopping = stop.clone();
            testing::on(point, move || {
                stopping.stop();
                Ok(())
            });
            assert!(copy.write_unless(&stop, &candidate, &strings).is_err());
            testing::clear();
            assert!(stop.stopped());
            let left = fs::read(&target).ok();
            assert_eq!(left.as_deref(), existed.then_some(b"old-bytes".as_slice()));
            assert_no_stage_files(dir.path());
        }
    }

    /// The wait for a write can end before the write does. Until then nobody may choose its name.
    #[test]
    fn a_name_is_refused_until_its_last_writer_is_done() {
        let _clear = ClearHooks;
        let strings = Strings::default();
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let candidate = dir.path().join("candidate.pdf");
        let target = dir.path().join("copy.pdf");
        fs::write(&candidate, b"new-bytes").unwrap();
        let select = {
            let (target, store) = (target.clone(), store.clone());
            move || PdfCopy::select(target.clone(), &[], &store, &Strings::default())
        };
        let copy = select().unwrap();
        let stop = Stop::default();
        let (stopping, again) = (stop.clone(), select.clone());
        let asked = std::rc::Rc::new(std::cell::Cell::new(0));
        for point in ["export-promote", "export-committed"] {
            let (stopping, again, asked) = (stopping.clone(), again.clone(), asked.clone());
            let told = strings.text("errors.export.alreadyRunning").to_owned();
            testing::on(point, move || {
                let error = again().err().expect("the name was given to another write");
                assert!(error.message.contains(&told), "{error}");
                asked.set(asked.get() + 1);
                if point == "export-committed" {
                    stopping.stop();
                }
                Ok(())
            });
        }
        copy.write_unless(&stop, &candidate, &strings).unwrap();
        testing::clear();
        assert_eq!(asked.get(), 2);
        assert!(select().is_ok());
    }

    /// A volume without a step that replaces nothing first gets an empty file, which can stay. The next write to
    /// that name replaces it.
    #[test]
    fn an_empty_file_that_a_write_left_refuses_no_other_write() {
        let _clear = ClearHooks;
        let strings = Strings::default();
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let candidate = dir.path().join("candidate.pdf");
        let target = dir.path().join("copy.pdf");
        fs::write(&candidate, b"new-bytes").unwrap();
        let cut = || Err(io::Error::other("the process ends"));
        for point in [
            "move-write-through",
            "move-hard-link",
            "move-exclusive-rename",
        ] {
            testing::on(point, cut);
        }
        testing::on("move-reserved", cut);
        let select = || PdfCopy::select(target.clone(), &[], &store, &strings).unwrap();
        select().write(&candidate, &strings).unwrap_err();
        testing::clear();
        assert_eq!(fs::read(&target).unwrap(), b"");
        select().write(&candidate, &strings).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new-bytes");
        let names = fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(names, 2 + usize::from(store.exists()));
    }

    /// The new file is there, or the replaced one is not back yet: the write did not simply fail.
    #[test]
    fn a_write_that_left_another_file_behind_is_uncertain_and_names_it() {
        let _clear = ClearHooks;
        let strings = Strings::default();
        for (is_kept, named) in [(true, "copy (original).pdf"), (false, "copy.pdf")] {
            let dir = tempfile::tempdir().unwrap();
            let store = dir.path().join("store");
            let candidate = dir.path().join("candidate.pdf");
            let target = dir.path().join("copy.pdf");
            fs::write(&candidate, b"new-bytes").unwrap();
            fs::write(&target, b"old-bytes").unwrap();
            let copy = PdfCopy::select(target.clone(), &[], &store, &strings).unwrap();
            disturb_next_write(dir.path(), is_kept);
            let error = copy.write(&candidate, &strings).unwrap_err();
            testing::clear();
            assert_eq!(error.user_reason, Some(UserReason::PublicationUncertain));
            assert!(error.message.contains(named), "{error}");
        }
    }

    #[test]
    fn late_stop_preserves_both_publication_notices() {
        let _clear = ClearHooks;
        let strings = Strings::default();
        for (kept, named) in [(true, "copy (original).pdf"), (false, "copy.pdf")] {
            let dir = tempfile::tempdir().unwrap();
            let candidate = dir.path().join("candidate.pdf");
            let target = dir.path().join("copy.pdf");
            fs::write(&candidate, b"new").unwrap();
            fs::write(&target, b"old").unwrap();
            let copy = PdfCopy::select(target, &[], &dir.path().join("store"), &strings).unwrap();
            disturb_next_write(dir.path(), kept);
            let stop = Stop::default();
            let result = copy
                .publish(&stop, &candidate)
                .map(|file| (vec![file.path], file.lost_rights));
            testing::clear();
            stop.stop();
            let super::super::Outcome::Warning(notice) =
                super::super::ConversionReport::default().published(result, &stop, &strings)
            else {
                panic!("late stop hid the publication result")
            };
            assert!(notice.line.contains(named), "{}", notice.line);
        }
    }

    /// Another program took the name while the file was put in place, and then the stop came. The answer
    /// still says where the replaced file is.
    #[test]
    fn a_stop_does_not_hide_where_the_replaced_file_was_kept() {
        let _clear = ClearHooks;
        let strings = Strings::default();
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let candidate = dir.path().join("candidate.pdf");
        let target = dir.path().join("copy.pdf");
        fs::write(&candidate, b"new-bytes").unwrap();
        fs::write(&target, b"old-bytes").unwrap();
        let copy = PdfCopy::select(target.clone(), &[], &store, &strings).unwrap();
        let stop = Stop::default();
        let (stopping, name) = (stop.clone(), target.clone());
        testing::on("export-installed", move || {
            fs::remove_file(&name)?;
            fs::write(&name, b"another program")?;
            stopping.stop();
            Err(io::ErrorKind::Interrupted.into())
        });
        let error = copy.write_unless(&stop, &candidate, &strings).unwrap_err();
        assert_eq!(error.code, "destination");
        assert_eq!(error.user_reason, Some(UserReason::PublicationUncertain));
        let kept = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| fs::read(path).is_ok_and(|bytes| bytes == b"old-bytes"))
            .expect("the replaced file is kept");
        let kept = kept.file_name().unwrap().to_string_lossy();
        assert!(error.message.contains(&*kept), "{}", error.message);
        assert_eq!(fs::read(&target).unwrap(), b"another program");
    }

    #[test]
    fn absent_target_created_before_or_during_staging_is_never_overwritten() {
        let _clear = ClearHooks;
        let strings = Strings::default();
        for during_staging in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let store = dir.path().join("store");
            let source = dir.path().join("source.pdf");
            let candidate = dir.path().join("candidate.pdf");
            let target = dir.path().join("copy.pdf");
            fs::write(&source, b"source-bytes").unwrap();
            fs::write(&candidate, b"optimized-bytes").unwrap();

            let copy =
                PdfCopy::select(target.clone(), &[source.as_path()], &store, &strings).unwrap();
            if during_staging {
                let target = target.clone();
                testing::on("export-promote", move || {
                    fs::write(&target, b"created-during-staging")
                });
            } else {
                fs::write(&target, b"created-after-choice").unwrap();
            }

            let error = copy.write(&candidate, &strings).unwrap_err();
            testing::clear();
            assert_eq!(error.code, "destination");
            assert_eq!(
                fs::read(&target).unwrap(),
                if during_staging {
                    b"created-during-staging".as_slice()
                } else {
                    b"created-after-choice".as_slice()
                }
            );
            assert_no_stage_files(dir.path());
            assert_eq!(fs::read(&candidate).unwrap(), b"optimized-bytes");

            let retry = dir.path().join("retry.pdf");
            let retried =
                PdfCopy::select(retry.clone(), &[source.as_path()], &store, &strings).unwrap();
            assert_eq!(retried.write(&candidate, &strings).unwrap().path, retry);
            assert_eq!(fs::read(&retry).unwrap(), b"optimized-bytes");
            assert_no_stage_files(dir.path());
        }
    }

    #[test]
    fn existing_target_replaced_before_or_during_staging_is_never_overwritten() {
        let _clear = ClearHooks;
        let strings = Strings::default();
        for during_staging in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let store = dir.path().join("store");
            let source = dir.path().join("source.pdf");
            let candidate = dir.path().join("candidate.pdf");
            let target = dir.path().join("copy.pdf");
            fs::write(&source, b"source-bytes").unwrap();
            fs::write(&candidate, b"optimized-bytes").unwrap();
            fs::write(&target, b"approved-original").unwrap();

            let copy =
                PdfCopy::select(target.clone(), &[source.as_path()], &store, &strings).unwrap();
            let replace_target = {
                let dir_path = dir.path().to_path_buf();
                let target = target.clone();
                move |bytes: &'static [u8]| {
                    let temp = dir_path.join("other-writer.pdf");
                    fs::write(&temp, bytes)?;
                    fs::rename(&temp, &target)
                }
            };
            if during_staging {
                testing::on("export-promote", move || {
                    replace_target(b"replaced-during-staging!")
                });
            } else {
                replace_target(b"replaced-after-choice!").unwrap();
            }

            let error = copy.write(&candidate, &strings).unwrap_err();
            testing::clear();
            assert_eq!(error.code, "destination");
            assert_eq!(
                fs::read(&target).unwrap(),
                if during_staging {
                    b"replaced-during-staging!".as_slice()
                } else {
                    b"replaced-after-choice!".as_slice()
                }
            );
            assert_no_stage_files(dir.path());
            assert_eq!(fs::read(&candidate).unwrap(), b"optimized-bytes");
        }
    }

    #[test]
    fn source_or_alias_chosen_as_target_is_refused() {
        let strings = Strings::default();
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let source = dir.path().join("source.pdf");
        let hardlink = dir.path().join("alias.pdf");
        fs::write(&source, b"source-bytes").unwrap();
        fs::hard_link(&source, &hardlink).unwrap();

        for chosen in [&source, &hardlink] {
            let error = PdfCopy::select(chosen.clone(), &[source.as_path()], &store, &strings)
                .err()
                .expect("source or alias must be refused");
            assert_eq!(error.code, "destination");
        }
        assert_eq!(fs::read(&source).unwrap(), b"source-bytes");
        assert_no_stage_files(dir.path());
    }

    /// The reader typed "taken" and never saw that "taken.pdf" is there.
    #[test]
    fn a_name_completed_to_that_of_a_file_asks_for_another_name() {
        let strings = Strings::default();
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let taken = dir.path().join("taken.pdf");
        fs::write(&taken, b"taken-bytes").unwrap();
        let error = PdfCopy::select(dir.path().join("taken"), &[], &store, &strings)
            .err()
            .expect("the file was never chosen");
        assert_eq!(error.message, strings.text("errors.export.nameTaken"));
        assert_eq!(fs::read(&taken).unwrap(), b"taken-bytes");
    }

    #[cfg(unix)]
    #[test]
    fn unchanged_approved_target_succeeds_with_its_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let strings = Strings::default();
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let source = dir.path().join("source.pdf");
        let candidate = dir.path().join("candidate.pdf");
        let target = dir.path().join("copy.pdf");
        fs::write(&source, b"source-bytes").unwrap();
        fs::write(&candidate, b"optimized-bytes").unwrap();

        let fresh = PdfCopy::select(target.clone(), &[source.as_path()], &store, &strings).unwrap();
        fresh.write(&candidate, &strings).unwrap();
        let new_mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        let old_mode = if new_mode == 0o600 { 0o640 } else { 0o600 };
        fs::set_permissions(&target, fs::Permissions::from_mode(old_mode)).unwrap();

        let fresh_path = dir.path().join("fresh.pdf");
        PdfCopy::select(fresh_path.clone(), &[source.as_path()], &store, &strings)
            .unwrap()
            .write(&candidate, &strings)
            .unwrap();
        assert_eq!(
            fs::metadata(&fresh_path).unwrap().permissions().mode() & 0o777,
            new_mode
        );

        let approved =
            PdfCopy::select(target.clone(), &[source.as_path()], &store, &strings).unwrap();
        assert_eq!(approved.write(&candidate, &strings).unwrap().path, target);
        assert_eq!(fs::read(&target).unwrap(), b"optimized-bytes");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            old_mode
        );
        assert_no_stage_files(dir.path());
    }

    #[cfg(unix)]
    #[test]
    fn read_only_folder_refuses_write_without_leaving_stage_files() {
        use std::os::unix::fs::PermissionsExt;

        let strings = Strings::default();
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let source = dir.path().join("source.pdf");
        let candidate = dir.path().join("candidate.pdf");
        fs::write(&source, b"source-bytes").unwrap();
        fs::write(&candidate, b"optimized-bytes").unwrap();

        let ro_dir = dir.path().join("readonly");
        fs::create_dir_all(&ro_dir).unwrap();
        let existing = ro_dir.join("existing.pdf");
        fs::write(&existing, b"existing-bytes").unwrap();
        let absent = ro_dir.join("absent.pdf");
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();

        let absent_err = PdfCopy::select(absent.clone(), &[source.as_path()], &store, &strings)
            .unwrap()
            .write(&candidate, &strings)
            .unwrap_err();
        assert_eq!(absent_err.code, "destination");
        assert!(!absent.exists());

        let existing_err = PdfCopy::select(existing.clone(), &[source.as_path()], &store, &strings)
            .unwrap()
            .write(&candidate, &strings)
            .unwrap_err();
        assert_eq!(existing_err.code, "destination");
        assert_eq!(fs::read(&existing).unwrap(), b"existing-bytes");
        assert_no_stage_files(&ro_dir);

        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn works_without_hard_links_or_exclusive_rename_and_still_refuses_intervening_writer() {
        let _clear = ClearHooks;
        let strings = Strings::default();
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let source = dir.path().join("source.pdf");
        let candidate = dir.path().join("candidate.pdf");
        let target = dir.path().join("copy.pdf");
        fs::write(&source, b"source-bytes").unwrap();
        fs::write(&candidate, b"optimized-bytes").unwrap();

        for step in ["move-write-through", "move-hard-link"] {
            testing::on(step, || {
                let cross_device = if cfg!(windows) { 17 } else { 18 };
                Err(io::Error::from_raw_os_error(cross_device))
            });
        }
        testing::on("move-exclusive-rename", || {
            let unsupported = if cfg!(windows) { 50 } else { 22 };
            Err(io::Error::from_raw_os_error(unsupported))
        });

        let copy = PdfCopy::select(target.clone(), &[source.as_path()], &store, &strings).unwrap();
        assert_eq!(copy.write(&candidate, &strings).unwrap().path, target);
        assert_eq!(fs::read(&target).unwrap(), b"optimized-bytes");
        assert_no_stage_files(dir.path());

        let raced = dir.path().join("raced.pdf");
        let copy = PdfCopy::select(raced.clone(), &[source.as_path()], &store, &strings).unwrap();
        fs::write(&raced, b"other-writer").unwrap();
        assert!(copy.write(&candidate, &strings).is_err());
        assert_eq!(fs::read(&raced).unwrap(), b"other-writer");
        assert_no_stage_files(dir.path());
    }
}
