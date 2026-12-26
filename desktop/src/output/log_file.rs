//! The saved log, published through the shared output destination.
use super::{
    annotations::Form,
    publication::{Destination, Failure},
};
use crate::{
    app_log,
    shell::catalog::Strings,
    store::{fsio, guard},
};
use std::{
    io::{self, Write as _},
    path::PathBuf,
    time::SystemTime,
};

/// An approved destination for the log.
pub struct LogFile {
    destination: Destination,
    path: PathBuf,
    /// The folder where an interrupted write leaves its record.
    records: PathBuf,
}

impl LogFile {
    /// As `choose`, for a worker that begins after the chooser `closed`.
    pub fn choose_since(
        closed: SystemTime,
        path: PathBuf,
        records: PathBuf,
        strings: &Strings,
    ) -> Result<Self, String> {
        let file = Self::choose(path, records, strings)?;
        super::in_time(&file.path, closed, strings).map_err(|notice| notice.diagnostic_text())?;
        Ok(file)
    }

    /// Approves `path` with the file that is there now. Call it when the chooser closes. A name
    /// without `.txt` gets it, but then never replaces a file. `records` is a folder of the app.
    pub fn choose(mut path: PathBuf, records: PathBuf, strings: &Strings) -> Result<Self, String> {
        let chosen = Form::Text.names(&path);
        if !chosen {
            path.as_mut_os_string().push(".txt");
        }
        (|| -> io::Result<Self> {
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
