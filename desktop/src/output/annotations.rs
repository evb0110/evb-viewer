//! A document's annotations as a text or Word file.
use super::{
    OutputNotice, Source, Written,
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

/// The file the reader chose, as it was then.
pub struct Target {
    source: Source,
    form: Form,
    destination: Destination,
}

impl Target {
    /// Call it when the chooser closes: a file that appears or changes later is not replaced.
    pub fn choose(
        source: Source,
        form: Form,
        path: &Path,
        strings: &Strings,
    ) -> Result<Self, OutputNotice> {
        if !form.names(path) {
            return Err(OutputNotice::plain(
                strings
                    .text("errors.browser.imageExtensionMismatch")
                    .replace("{extensions}", form.extension()),
            ));
        }
        let destination = Destination::select(path, &source.protected(), source.store.root())
            .map_err(|error| Failure::from(error).report(strings))?;
        Ok(Self {
            source,
            form,
            destination,
        })
    }

    /// Writes `text`. Each line is a paragraph in Word, with its own direction.
    /// Returns `None` if stopped before publication.
    pub fn save(
        self,
        text: &str,
        stop: &Stop,
        strings: &Strings,
    ) -> Result<Option<Written<()>>, OutputNotice> {
        let store = self.source.store.root();
        let check = || snapshot::check(stop);
        let result = self
            .destination
            .write(store, &check, |file| match self.form {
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
            Ok(written) => Ok(Some(written)),
            Err(Failure::Failed(_)) if stop.stopped() => Ok(None),
            Err(failure) => Err(failure.report(strings)),
        }
    }
}
