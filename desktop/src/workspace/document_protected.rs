//! The shared document of an open's own working copy (M18): a protected PDF's decrypted copy or a
//! damaged PDF's repaired one, with the source as the destination. A Save of a protected PDF writes the
//! file without its protection, so the first Save of an open session asks first
//! (`unencryptedSaveNoticeGate`), unless the reader turned the notice off.
use super::{SharedDocument, find, session};
use crate::{
    application::grant::{Grant, Version},
    pilot_edit::PilotEdit,
    shell::settings::Settings,
    store::{publication::name_with_suffix, witness},
};
use gpui::{App, AppContext, Entity};
use std::path::{Path, PathBuf};

/// Both a fresh open and recovery take the protection status from the working copy.
/// The file can have been opened elsewhere while the engine made this copy (a second password
/// question, a second repair): a document of the same version wins and this copy goes. A copy of a newer
/// version, or one that nothing proves to be the same, is a document of its own.
pub fn prepared(path: PathBuf, edits: PilotEdit, cx: &mut App) -> Entity<SharedDocument> {
    let seen = edits.projection().version;
    let seen = seen.and_then(|version| edits.seen_at_open(&version).cloned());
    let open = session::documents(cx)
        .find(|document| {
            let document = document.read(cx);
            seen.as_ref().is_some_and(|seen| document.opened(seen))
        })
        .or_else(|| find(&Grant::acquire(path.clone()).ok()?, false, cx));
    if let Some(open) = open {
        let _ = edits.retire(true);
        return open;
    }
    let entity = cx.new(|cx| SharedDocument::new(path, String::new(), Some(edits), cx));
    session::register(&entity, cx);
    entity
}

/// The open document of the file now at `path`: another view of the file joins it instead of
/// preparing it again.
pub fn find_prepared(path: &Path, cx: &App) -> Option<Entity<SharedDocument>> {
    find(&Grant::acquire(path.to_owned()).ok()?, false, cx)
}

impl SharedDocument {
    /// Whether this document was opened from the version of a file that was `seen` later.
    fn opened(&self, seen: &Version) -> bool {
        let own = self.version().zip(self.edits.as_ref());
        own.and_then(|(version, edits)| edits.seen_at_open(version))
            .is_some_and(|own| own.lasts && witness::proves_unchanged(&own.witness, &seen.witness))
            && self.published_path().is_some()
    }

    /// Whether a Save must ask before it writes the file without its protection.
    pub fn asks_before_save(&self, cx: &App) -> bool {
        self.protected
            && !self.unprotected_ok
            && !cx.global::<Settings>().suppresses_unencrypted_notice()
    }

    /// The name Save As proposes: the document's own, or another one for a repaired copy that may lack
    /// pages, whose damaged original stays.
    pub fn save_as_name(&self) -> Option<String> {
        let name = self
            .destination()
            .file_name()?
            .to_string_lossy()
            .into_owned();
        Some(if self.pages_missing {
            name_with_suffix(&name, "-repaired").unwrap_or(name)
        } else {
            name
        })
    }

    /// The reader accepted that this session's saves remove the protection.
    pub fn allow_unprotected_save(&mut self) {
        self.unprotected_ok = true;
    }
}
