//! A document's annotations as a text or Word file.
use super::{
    OutputNotice, Source,
    docx::supported as names_docx,
    publication::{Destination, Failure},
    snapshot,
};
use crate::{
    jobs::Stop,
    ocr::docx::{self, DocxPage},
    shell::catalog::Strings,
};
use std::{
    io::{BufWriter, Write},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Text,
    Word,
}

impl Form {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Text => ".txt",
            Self::Word => ".docx",
        }
    }

    pub(super) fn names(self, path: &Path) -> bool {
        match self {
            Self::Text => path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("txt")),
            Self::Word => names_docx(path),
        }
    }
}

/// Writes `text` to the path the reader chose. Each line is a paragraph in Word, with its own
/// direction. `false`: stopped, and nothing was written.
pub fn save(
    text: &str,
    form: Form,
    source: &Source,
    path: &Path,
    stop: &Stop,
    strings: &Strings,
) -> Result<bool, OutputNotice> {
    if !form.names(path) {
        return Err(OutputNotice::plain(
            strings
                .text("errors.browser.imageExtensionMismatch")
                .replace("{extensions}", form.extension()),
        ));
    }
    let store = source.store.root();
    let destination = Destination::select(path, &source.protected(), store)
        .map_err(|error| Failure::from(error).report(strings))?;
    let result = destination.write(store, &|| snapshot::check(stop), |file| match form {
        Form::Text => file.write_all(text.as_bytes()),
        Form::Word => {
            let page = DocxPage {
                text: text.to_owned(),
                ..Default::default()
            };
            let pages = [Ok(page)];
            docx::write(BufWriter::new(file), pages, false, &|| stop.stopped())
        }
    });
    match result {
        Ok(()) => Ok(true),
        Err(Failure::Failed(_)) if stop.stopped() => Ok(false),
        Err(failure) => Err(failure.report(strings)),
    }
}
