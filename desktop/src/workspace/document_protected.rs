//! The shared document of an open's own working copy (M18): a protected PDF's decrypted copy or a
//! damaged PDF's repaired one, with the source as the destination. A Save of a protected PDF writes the
//! file without its protection, so the first Save of an open session asks first
//! (`unencryptedSaveNoticeGate`), unless the reader turned the notice off.
use super::{SharedDocument, session};
use crate::{
    application::grant::{Grant, one_file},
    pilot_edit::PilotEdit,
    shell::settings::Settings,
    store::{publication::name_with_suffix, witness},
};
use gpui::{App, AppContext, Entity};
use std::path::{Path, PathBuf};

/// Both a fresh open and recovery take the protection status from the working copy.
/// The file can have been opened elsewhere while the engine made this copy (a second password
/// question, a second repair): a document of the same version, or of the one a Save put there since,
/// wins and this copy goes. A copy of a newer version is a document of its own.
///
/// `now` is the fact of the file at `path` when the copy was made.
pub fn prepared(
    path: PathBuf,
    now: Option<&str>,
    edits: PilotEdit,
    cx: &mut App,
) -> Entity<SharedDocument> {
    let version = edits.projection().version;
    let open = session::documents(cx)
        .find(|document| document.read(cx).opened(&path, version.as_deref(), now));
    if let Some(open) = open {
        let _ = edits.retire(true);
        return open;
    }
    let entity = cx.new(|cx| SharedDocument::new(path, String::new(), Some(edits), cx));
    session::register(&entity, cx);
    entity
}

/// The open document of the file `grant` was given for: another view of the file joins it instead of
/// preparing it again.
pub fn find_prepared(grant: &Grant, cx: &App) -> Option<Entity<SharedDocument>> {
    session::documents(cx).find(|document| document.read(cx).holds_file(grant))
}

impl SharedDocument {
    /// Whether the file of `grant` is this document's and still the version it was opened from or
    /// saved as: another program can have replaced it. Only exactly the same version is shared: at worst
    /// a file its volume renumbered gets a second document, but a new file never shows the old one.
    pub fn holds_file(&self, grant: &Grant) -> bool {
        let version = self.version.as_deref();
        self.published_path()
            .is_some_and(|path| grant.names(path, version))
            && version.is_none_or(|version| witness::same(Some(&grant.fact()), Some(version)))
    }

    /// Whether this document was opened from `version` of the file at `path`, or has the one there `now`.
    fn opened(&self, path: &Path, version: Option<&str>, now: Option<&str>) -> bool {
        let own = self.version.as_deref();
        self.published_path().is_some_and(|source| {
            [version, now].into_iter().any(|version| {
                one_file(source, own, path, version)
                    && (own.is_none() || witness::same(own, version))
            })
        })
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
