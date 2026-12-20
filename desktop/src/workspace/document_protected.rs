//! The shared document of an open's own working copy (M18): a protected PDF's decrypted copy or a
//! damaged PDF's repaired one, with the source as the destination. A Save of a protected PDF writes the
//! file without its protection, so the first Save of an open session asks first
//! (`unencryptedSaveNoticeGate`), unless the reader turned the notice off.
use super::{SharedDocument, session};
use crate::{pilot_edit::PilotEdit, shell::settings::Settings, store::fsio};
use gpui::{App, AppContext, Entity};
use std::path::{Path, PathBuf};

/// The document the PDF at `path` opens as, prepared into `edits`' store directory: decrypted when
/// `protected`, else repaired.
pub fn prepared(
    path: PathBuf,
    edits: PilotEdit,
    protected: bool,
    cx: &mut App,
) -> Entity<SharedDocument> {
    let entity = cx.new(|cx| {
        let mut document = SharedDocument::new(path, String::new(), Some(edits), cx);
        document.protected = protected;
        document
    });
    session::register(&entity, cx);
    entity
}

/// The open document whose destination is `path`: another view of the file joins it instead of
/// preparing it again.
pub fn find_prepared(path: &Path, cx: &App) -> Option<Entity<SharedDocument>> {
    session::documents(cx).find(|document| fsio::same_file(&document.read(cx).destination(), path))
}

impl SharedDocument {
    /// Whether a Save must ask before it writes the file without its protection.
    pub fn asks_before_save(&self, cx: &App) -> bool {
        self.protected
            && !self.unprotected_ok
            && !cx.global::<Settings>().suppresses_unencrypted_notice()
    }

    /// The reader accepted that this session's saves remove the protection.
    pub fn allow_unprotected_save(&mut self) {
        self.unprotected_ok = true;
    }
}
