//! The shared document of an open's own working copy (M18): a protected PDF's decrypted copy or a
//! damaged PDF's repaired one, with the source as the destination. A Save of a protected PDF writes the
//! file without its protection, so the first Save of an open session asks first
//! (`unencryptedSaveNoticeGate`), unless the reader turned the notice off.
use super::{SharedDocument, session};
use crate::{pilot_edit::PilotEdit, shell::settings::Settings, store::fsio};
use gpui::{App, AppContext, Entity};
use std::path::{Path, PathBuf};

/// Both a fresh open and recovery take the protection status from the working copy.
pub fn prepared(path: PathBuf, edits: PilotEdit, cx: &mut App) -> Entity<SharedDocument> {
    let entity = cx.new(|cx| SharedDocument::new(path, String::new(), Some(edits), cx));
    session::register(&entity, cx);
    entity
}

/// The open document whose destination is `path`: another view of the file joins it instead of
/// preparing it again.
pub fn find_prepared(path: &Path, cx: &App) -> Option<Entity<SharedDocument>> {
    session::documents(cx).find(|document| {
        document
            .read(cx)
            .published_path()
            .is_some_and(|source| fsio::same_file(source, path))
    })
}

impl SharedDocument {
    /// Whether a Save must ask before it writes the file without its protection. `copy`: it writes
    /// another file and leaves the protected one alone.
    pub fn asks_before_save(&self, copy: bool, cx: &App) -> bool {
        self.protected
            && !self.unprotected_ok
            && !(copy && self.unprotected_copy_ok)
            && !cx.global::<Settings>().suppresses_unencrypted_notice()
    }

    /// The reader accepted that this session's saves remove the protection.
    pub fn allow_unprotected_save(&mut self) {
        self.unprotected_ok = true;
    }

    /// The reader accepted an unprotected copy. Writing over the protected file still asks.
    pub fn allow_unprotected_copy(&mut self) {
        self.unprotected_copy_ok = true;
    }
}
