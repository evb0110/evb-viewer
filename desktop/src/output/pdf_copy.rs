//! A new PDF beside the document (Extract, Optimize), published through the shared output destination.
use super::{
    publication::{Destination, Failure},
    snapshot::check,
};
use crate::{engine::Error, jobs::Stop, shell::catalog::Strings};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

/// An approved destination for a new PDF.
pub struct PdfCopy {
    destination: Destination,
    store: PathBuf,
}

impl PdfCopy {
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
        let destination = Destination::select(&path, inputs, store)
            .map_err(|error| Error::new("destination", Failure::from(error).notice(strings)))?;
        // Appending a suffix cannot grant permission to overwrite the resulting name.
        if !chosen && destination.existed() {
            return Err(Error::new(
                "destination",
                strings.text("errors.export.writeFailed"),
            ));
        }
        Ok(Self {
            destination,
            store: store.to_path_buf(),
        })
    }

    /// Streams `output` into the guarded staging file and promotes it only if the
    /// captured target state still holds. Returns the place it was written to, which a folder
    /// link pointed to at the choice.
    pub fn write(self, output: &Path, strings: &Strings) -> Result<PathBuf, Error> {
        self.write_unless(&Stop::default(), output, strings)
    }

    /// As `write`. A stop before the promotion leaves the destination as it was.
    pub(super) fn write_unless(
        self,
        stop: &Stop,
        output: &Path,
        strings: &Strings,
    ) -> Result<PathBuf, Error> {
        let Self { destination, store } = self;
        destination
            .write(&store, &|| check(stop), |file| {
                io::copy(&mut File::open(output)?, file)?;
                Ok(())
            })
            .map_err(|failure| Error::new("destination", failure.notice(strings)))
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

    /// Where a file chosen as `path` is written: a temporary folder can lie behind a link.
    fn written(path: &Path) -> PathBuf {
        crate::store::fsio::resolve_destination(path).unwrap()
    }

    struct ClearHooks;

    impl Drop for ClearHooks {
        fn drop(&mut self) {
            testing::clear();
        }
    }

    /// A stopped extraction leaves the destination whole: the old file, or none.
    #[test]
    fn a_stop_before_the_promotion_leaves_the_destination_as_it_was() {
        let _clear = ClearHooks;
        let strings = Strings::default();
        for existed in [false, true] {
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
            testing::on("export-promote", move || {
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
            assert_eq!(
                retried.write(&candidate, &strings).unwrap(),
                written(&retry)
            );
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

    /// The app opens the returned path, so it must not lead to a file of the same name elsewhere.
    #[cfg(unix)]
    #[test]
    fn a_folder_link_moved_meanwhile_does_not_change_the_returned_file() {
        let _clear = ClearHooks;
        let strings = Strings::default();
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let source = dir.path().join("source.pdf");
        let candidate = dir.path().join("candidate.pdf");
        let (chosen, other) = (dir.path().join("chosen"), dir.path().join("other"));
        let link = dir.path().join("link");
        fs::write(&source, b"source-bytes").unwrap();
        fs::write(&candidate, b"optimized-bytes").unwrap();
        fs::create_dir(&chosen).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(other.join("copy.pdf"), b"another-file").unwrap();
        std::os::unix::fs::symlink(&chosen, &link).unwrap();

        let copy =
            PdfCopy::select(link.join("copy.pdf"), &[source.as_path()], &store, &strings).unwrap();
        testing::on("export-promote", move || {
            fs::remove_file(&link)?;
            std::os::unix::fs::symlink(&other, &link)
        });
        let returned = copy.write(&candidate, &strings).unwrap();
        testing::clear();
        assert_eq!(returned, written(&chosen.join("copy.pdf")));
        assert_eq!(fs::read(&returned).unwrap(), b"optimized-bytes");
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
        assert_eq!(
            approved.write(&candidate, &strings).unwrap(),
            written(&target)
        );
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

        testing::on("move-hard-link", || {
            let cross_device = if cfg!(windows) { 17 } else { 18 };
            Err(io::Error::from_raw_os_error(cross_device))
        });
        testing::on("move-exclusive-rename", || {
            let unsupported = if cfg!(windows) { 50 } else { 22 };
            Err(io::Error::from_raw_os_error(unsupported))
        });

        let copy = PdfCopy::select(target.clone(), &[source.as_path()], &store, &strings).unwrap();
        assert_eq!(copy.write(&candidate, &strings).unwrap(), written(&target));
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
