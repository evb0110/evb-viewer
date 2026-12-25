//! The shared document of an open's own working copy (M18): a protected PDF's decrypted copy or a
//! damaged PDF's repaired one, with the source as the destination. A Save of a protected PDF writes the
//! file without its protection, so the first Save of an open session asks first
//! (`unencryptedSaveNoticeGate`), unless the reader turned the notice off.
use super::{SharedDocument, session};
use crate::{
    pilot_edit::PilotEdit,
    shell::settings::Settings,
    store::{fsio, publication::name_with_suffix, witness},
};
use gpui::{App, AppContext, Entity};
use std::path::{Path, PathBuf};

/// Both a fresh open and recovery take the protection status from the working copy.
/// The file can have been opened elsewhere while the engine made this copy (a second password
/// question, a second repair): a document of the same version, or of the one a Save put there since,
/// wins and this copy goes. A copy of a newer version is a document of its own.
pub fn prepared(path: PathBuf, edits: PilotEdit, cx: &mut App) -> Entity<SharedDocument> {
    let version = edits.projection().version;
    let open = find_prepared(&path, cx).or_else(|| {
        session::documents(cx).find(|document| document.read(cx).opened(&path, version.as_deref()))
    });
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
    session::documents(cx).find(|document| document.read(cx).holds_file(path))
}

impl SharedDocument {
    fn names(&self, path: &Path) -> bool {
        self.published_path()
            .is_some_and(|source| fsio::same_file(source, path))
    }

    /// Whether the file at `path` is this document's and still the version it was opened from or
    /// saved as: another program can have replaced it. Only exactly the same version is shared: at worst
    /// a file its volume renumbered gets a second document, but a new file never shows the old one.
    pub fn holds_file(&self, path: &Path) -> bool {
        self.names(path)
            && self.version.as_deref().is_none_or(|version| {
                matches!(witness::path_fact(path), Ok(fact) if witness::same(fact.as_deref(), Some(version)))
            })
    }

    /// Whether this document was opened from `version` of the file at `path`.
    fn opened(&self, path: &Path, version: Option<&str>) -> bool {
        self.names(path) && witness::same(self.version.as_deref(), version)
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
