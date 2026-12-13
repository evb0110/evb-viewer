//! Finding pages by number in a page-local load, which reads the page tree
//! only on the way down to the pages an edit names.
use crate::types::{domain_error, PageTreeResolver, PdfObjectSource, Result};
use evb_pdf_wasm_support::NativeErrorCode;
use lopdf::ObjectId;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;

/// The pages a page-local load found by index, and the page count the page
/// tree declares.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocatedPages {
    pub count: u32,
    pub ids: BTreeMap<u32, ObjectId>,
}

impl LocatedPages {
    /// The `indexes` of a loaded page tree, as an eager load numbers them.
    pub fn resolve(document: &impl PdfObjectSource, indexes: &BTreeSet<u32>) -> Result<Self> {
        let resolver = PageTreeResolver::new(document)?;
        Ok(Self {
            count: resolver.page_count(),
            ids: indexes
                .iter()
                .map(|index| {
                    if *index >= resolver.page_count() {
                        return Err(page_index_error(*index));
                    }
                    Ok((*index, resolver.page_id(document, index + 1)?))
                })
                .collect::<Result<_>>()?,
        })
    }
}

fn page_index_error(index: u32) -> Box<dyn Error> {
    domain_error(
        NativeErrorCode::InvalidRequest,
        format!("Page index {index} is outside the PDF page tree"),
    )
}
