//! Extract only the selected pages from the same revision and edit plan as print.
use super::{Source, publication::Destination};
use crate::{
    engine::{self, Error},
    jobs::Stop,
    shell::catalog::Strings,
};
use serde_json::json;
use std::{fs::File, io, path::PathBuf};

impl Source {
    pub fn extract(
        &self,
        mut pages: Vec<u32>,
        mut path: PathBuf,
        strings: &Strings,
    ) -> Result<PathBuf, Error> {
        pages.sort_unstable();
        if self.components.is_some()
            || pages.is_empty()
            || pages.last() >= Some(&self.total)
            || pages.windows(2).any(|pair| pair[0] == pair[1])
        {
            return Err(Error::new("extract", "Invalid pages"));
        }
        let chosen = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
        if !chosen {
            path.as_mut_os_string().push(".pdf");
        }
        let store = self.store.root();
        let destination = Destination::select(&path, &self.protected(), store)?;
        // Appending a suffix cannot grant permission to overwrite the resulting name.
        if !chosen && destination.existed() {
            return Err(Error::new(
                "extract",
                strings.text("errors.export.writeFailed"),
            ));
        }
        let snapshot = self.snapshot(&Stop::default())?;
        let input = &snapshot.inputs[0];
        if engine::read_page_sizes(input)?.page_count != self.total {
            return Err(Error::new(
                "revision",
                "The document changed. Nothing was written.",
            ));
        }
        let scratch = engine::Scratch::create()?;
        let count = pages.len() as u32;
        let pages: Vec<_> = pages.into_iter().map(|i| i + 1).collect();
        let job = json!({"kind": "pdf-operation",
            "options": {"operation": "extractPages", "pages": pages}});
        let output = engine::run(&[input], &scratch, job)?
            .output
            .ok_or_else(|| Error::new("extract", "No PDF was produced"))?;
        if engine::read_page_sizes(&output)?.page_count != count {
            return Err(Error::new(
                "extract",
                "The new PDF did not reopen as expected",
            ));
        }
        destination
            .write(store, &|| Ok(()), |file| {
                io::copy(&mut File::open(&output)?, file)?;
                Ok(())
            })
            .map_err(|failure| Error::new("extract", failure.notice(strings)))?;
        Ok(path)
    }
}
