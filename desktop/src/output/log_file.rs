//! The saved log, published through the shared output destination.
use super::{
    OutputNotice,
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
    pub fn choose(
        mut path: PathBuf,
        records: PathBuf,
        strings: &Strings,
    ) -> Result<Self, OutputNotice> {
        let chosen = Form::Text.names(&path);
        if !chosen {
            path.as_mut_os_string().push(".txt");
        }
        let destination = (|| -> io::Result<Destination> {
            let resolved = fsio::resolve_destination(&path)?;
            if guard::reserved_for_output(&resolved, &app_log::log_dir()?)? {
                return Err(io::Error::other("cannot save in application state"));
            }
            Destination::select(&path, &[], &records)
        })()
        .map_err(|error| Failure::from(error).report(strings))?;
        if !chosen && destination.existed() {
            return Err(OutputNotice::plain(
                strings.text("errors.export.nameTaken").to_owned(),
            ));
        }
        Ok(Self {
            destination,
            path,
            records,
        })
    }

    /// Publish the selected snapshot only if the approved destination is unchanged.
    pub(crate) fn save(
        self,
        text: io::Result<String>,
        strings: &Strings,
    ) -> Result<PathBuf, OutputNotice> {
        let report = |failure: Failure| failure.report(strings);
        let text = text.map_err(|error| report(error.into()))?;
        self.destination
            .write(&self.records, &|| Ok(()), |file| {
                file.write_all(text.as_bytes())
            })
            .map_err(report)?;
        Ok(self.path)
    }
}

#[test]
fn completing_a_log_name_does_not_approve_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let strings = Strings::default();
    let path = dir.path().join("log.txt");
    std::fs::write(&path, b"original").unwrap();
    let message = LogFile::choose(dir.path().join("log"), dir.path().join("records"), &strings)
        .err()
        .expect("log.txt was never selected");
    assert_eq!(message.line, strings.text("errors.export.nameTaken"));
    assert_eq!(std::fs::read(path).unwrap(), b"original");
}
