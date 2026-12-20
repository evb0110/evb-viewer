//! Semantic history, pending edits, the Save frontier and revision binding (M13, section 9.1).
//!
//! `ledger` is the document's one command timeline, `annotations` its canonical annotations with what the
//! working bytes and the saved file hold of them, `plan` the immutable annotation part of a Save, and
//! `document` ties them to one working document and the store's byte revision.

pub mod annotations;
pub mod document;
pub mod ledger;
pub mod metadata;
pub mod pages;
pub mod plan;
pub mod semantic;
#[cfg(test)]
mod tests;
