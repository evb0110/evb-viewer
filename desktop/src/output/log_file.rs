//! The saved log, published through the shared output destination.
use super::publication::{Destination, Failure};
use crate::{
    app_log,
    shell::catalog::Strings,
    store::{Store, fsio, guard},
};
use std::{
    io::{self, Write as _},
    path::{Path, PathBuf},
};

pub(super) fn named(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
}

/// An approved destination for the log.
pub struct LogFile {
    destination: Destination,
    path: PathBuf,
    /// Where an interrupted write leaves its record. Start-up settles both places.
    records: PathBuf,
}

impl LogFile {
    /// Approves `path` with the file that is there now. Call it when the chooser closes. A name
    /// without `.txt` gets it, but then never replaces a file.
    pub fn choose(
        mut path: PathBuf,
        store: Option<&Store>,
        strings: &Strings,
    ) -> Result<Self, String> {
        let chosen = named(&path);
        if !chosen {
            path.as_mut_os_string().push(".txt");
        }
        (|| -> io::Result<Self> {
            // The log must be savable without the store too, which may be what failed.
            let records = match store {
                Some(store) => store.root().to_path_buf(),
                None => crate::application::profile_root()?,
            };
            let resolved = fsio::resolve_destination(&path)?;
            if guard::reserved_for_output(&resolved, &app_log::log_dir()?)? {
                return Err(io::Error::other("cannot save in application state"));
            }
            let destination = Destination::select(&path, &[], &records)?;
            if !chosen && destination.existed() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            Ok(Self {
                destination,
                path,
                records,
            })
        })()
        .map_err(|error| Failure::from(error).report(strings).diagnostic_text())
    }

    /// Writes the log as it is now, unless another file has taken the place since.
    pub fn save(
        self,
        language: &str,
        graphics: &str,
        strings: &Strings,
    ) -> Result<PathBuf, String> {
        let report = |failure: Failure| failure.report(strings).diagnostic_text();
        let text =
            app_log::take_snapshot(language, graphics).map_err(|error| report(error.into()))?;
        self.destination
            .write(&self.records, &|| Ok(()), |file| {
                file.write_all(text.as_bytes())
            })
            .map_err(report)?;
        Ok(self.path)
    }
}
