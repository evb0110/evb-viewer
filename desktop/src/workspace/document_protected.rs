//! The shared document of an open's own working copy (M18): a protected PDF's decrypted copy or a
//! damaged PDF's repaired one, with the source as the destination. A Save of a protected PDF writes the
//! file without its protection, so the first Save of an open session asks first
//! (`unencryptedSaveNoticeGate`), unless the reader turned the notice off.
use super::{SharedDocument, session};
use crate::{
    application::grant::{Grant, one_file},
    pilot_edit::PilotEdit,
    shell::settings::Settings,
    store::{publication::name_with_suffix, reach, signed, witness},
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
        session::discard_picture(edits, cx);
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

/// Save As writes a PDF. Preserve an unfamiliar ending as part of the name.
fn pdf_name(source: &Path) -> Option<String> {
    let name = source.file_name()?.to_string_lossy();
    if source
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
    {
        Some(name.into_owned())
    } else {
        name_with_suffix(&format!("{name}.pdf"), "").ok()
    }
}

/// The first free "name (copy).pdf" beside `source`, then "(copy 2)" and on. `None`: the name has no room.
pub fn copy_name(source: &Path) -> Option<String> {
    let name = pdf_name(source)?;
    (1u32..).find_map(|copy| {
        let suffix = if copy == 1 {
            " (copy)".to_string()
        } else {
            format!(" (copy {copy})")
        };
        match name_with_suffix(&name, &suffix) {
            Ok(name) => std::fs::symlink_metadata(source.with_file_name(&name))
                .is_err()
                .then_some(Some(name)),
            Err(_) => Some(None),
        }
    })?
}

/// Whether the file a reader approved as `fact` may be the one opened as `own`, whatever its path is now: one
/// device and file id, or one length where a move gave new ids or a volume another time, or nothing to tell by.
/// Its bytes would tell for certain, but this only decides whether to ask, never whether to write, and another
/// file of that length costs one question.
fn may_be_one_file(own: Option<&str>, fact: &str) -> bool {
    let Some(own) = own else {
        return true;
    };
    witness::file_id(own).is_some_and(|own| witness::file_id(fact) == Some(own))
        || witness::same_length(Some(own), Some(fact))
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Original {
    #[serde(skip)]
    pub protected_pdf: bool,
    #[serde(rename = "rawPath")]
    pub path: PathBuf,
    #[serde(rename = "versionFact")]
    pub version: Option<String>,
}

impl Original {
    pub fn matches(&self, path: &Path, fact: Option<&str>) -> bool {
        self.check(path, fact).unwrap_or(true)
    }

    pub fn check(&self, path: &Path, fact: Option<&str>) -> Option<bool> {
        let Some(fact) = fact else { return Some(false) };
        let version = self.version.as_deref();
        let possible = may_be_one_file(version, fact);
        let id = version.and_then(witness::file_id);
        let same_id = id.is_some() && id == witness::file_id(fact);
        if same_id || version.is_none() || (self.protected_pdf && possible) {
            return Some(true);
        }
        let (path, own) = (path.to_owned(), self.clone());
        let length = witness::size_and_mtime(fact);
        reach::within(&self.path, reach::BRIEF, move || {
            if signed::is_same(&path, &signed::capture(&own.path)) {
                return Some(true);
            }
            if possible {
                let now = witness::path_fact(&own.path).ok()?;
                witness::same(now.as_deref(), own.version.as_deref()).then_some(())?;
                return witness::same_bytes(&own.path, &path, length?.0).ok();
            }
            Some(false)
        })?
    }
}

impl SharedDocument {
    pub fn originals(&self) -> Vec<Original> {
        let mut originals: Vec<_> = self.picture.clone().into_iter().collect();
        if self.protected {
            originals.push(Original {
                protected_pdf: true,
                path: self.destination(),
                version: self.version.clone(),
            });
        }
        originals
    }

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

    /// Whether the file picked at `path`, `fact` as the reader approved it, is this document's own: under
    /// any spelling of its name, or moved since it was opened. The Save writes over exactly that `fact`.
    /// Only asked of a protected PDF. When its drive does not answer, the file may be its own.
    pub fn is_own_file(&self, path: &Path, fact: Option<&str>) -> bool {
        self.originals().iter().any(|own| own.matches(path, fact))
    }

    /// Plans the name Save As proposes without disk I/O. `Some(path)` asks a worker for a free `(copy)` name.
    pub fn save_as_name_plan(&self) -> Option<(Option<PathBuf>, String)> {
        let name = pdf_name(&self.destination())?;
        if self.pages_missing {
            return Some((None, name_with_suffix(&name, "-repaired").unwrap_or(name)));
        }
        if (self.protected || self.requires_save_as)
            && let Some(own) = self.published_path().map(Path::to_owned)
        {
            let fallback = name_with_suffix(&name, " (copy)").unwrap_or(name);
            return Some((Some(own), fallback));
        }
        Some((None, name))
    }

    pub fn resolve_save_as_name(own: PathBuf, fallback: String) -> String {
        copy_name(&own).unwrap_or(fallback)
    }

    /// Whether a Save must ask before it writes the file without its protection. `copy`: it writes
    /// another file and leaves the protected one alone.
    pub fn asks_before_save(&self, copy: bool, cx: &App) -> bool {
        self.protected
            && !self.unprotected_ok
            && !(copy && self.unprotected_copy_ok)
            && !cx.global::<Settings>().suppresses_unencrypted_notice(copy)
    }

    /// The reader accepted that this session's saves remove the protection.
    pub fn allow_unprotected_save(&mut self) {
        self.unprotected_ok = true;
    }

    /// The reader accepted an unprotected copy. Writing over the protected file still asks.
    pub fn allow_unprotected_copy(&mut self) {
        self.unprotected_copy_ok = true;
    }

    #[cfg(test)]
    pub fn forget_unprotected_answers(&mut self) {
        self.unprotected_ok = false;
        self.unprotected_copy_ok = false;
    }
}

#[cfg(test)]
mod tests {
    use super::{SharedDocument, copy_name, may_be_one_file};
    use gpui::AppContext;

    /// A Save As proposes another name where the document's own would invite writing over a file that
    /// should stay.
    #[gpui::test]
    fn save_as_proposes_a_name_that_spares_the_original(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("Report.pdf");
        std::fs::write(&source, b"original").unwrap();
        cx.update(crate::workspace::session::tests::test_session);
        let document = cx.new(|cx| SharedDocument::new(source, String::new(), None, cx));
        let planned = |document: &SharedDocument| {
            document.save_as_name_plan().map(|(own, fallback)| {
                let needs_probe = own.is_some();
                let name = match own {
                    Some(own) => SharedDocument::resolve_save_as_name(own, fallback),
                    None => fallback,
                };
                (needs_probe, name)
            })
        };
        document.update(cx, |document, _| {
            for (protected, pages_missing, needs_probe, name) in [
                (false, false, false, "Report.pdf"),
                (true, false, true, "Report (copy).pdf"),
                (false, true, false, "Report-repaired.pdf"),
                (true, true, false, "Report-repaired.pdf"),
            ] {
                document.protected = protected;
                document.pages_missing = pages_missing;
                assert_eq!(planned(document), Some((needs_probe, name.into())));
            }
            document.protected = false;
            document.pages_missing = false;
            document.requires_save_as = true;
            assert_eq!(planned(document), Some((true, "Report (copy).pdf".into())));
        });
    }

    #[gpui::test]
    fn save_as_keeps_an_unfamiliar_ending_and_proposes_a_valid_pdf(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("report.2024");
        std::fs::write(&source, b"%PDF-1.7").unwrap();
        cx.update(crate::workspace::session::tests::test_session);
        let document = cx.new(|cx| SharedDocument::new(source.clone(), String::new(), None, cx));
        document.update(cx, |document, _| {
            for (protected, missing, expected) in [
                (false, false, "report.2024.pdf"),
                (true, false, "report.2024 (copy).pdf"),
                (false, true, "report.2024-repaired.pdf"),
            ] {
                document.protected = protected;
                document.pages_missing = missing;
                let (own, fallback) = document.save_as_name_plan().unwrap();
                let name = match own {
                    Some(own) => SharedDocument::resolve_save_as_name(own, fallback),
                    None => fallback,
                };
                assert_eq!(name, expected);
                crate::store::directory::DocumentDirectory::check_save_as_target(
                    "pdf",
                    &dir.path().join(name),
                )
                .unwrap();
                assert_eq!(document.destination(), source);
            }
        });
    }

    #[test]
    fn one_file_is_known_after_a_write_and_after_a_move() {
        let opened = Some("file-v2:3:1:2:3");
        for (now, one) in [
            ("file-v2:9:8:2:3 changed-v1:7", true),
            ("file-v2:3:1:5:6 content-v2:3:abc", true),
            ("file-v2:3:4:5:6", true),
            ("file-v2:9:4:2:6", false),
            ("file-v2:9:1:5:3", false),
            ("content-v2:3:abc", false),
        ] {
            assert_eq!(may_be_one_file(opened, now), one, "{now}");
        }
        assert!(!may_be_one_file(Some("file-v2:3:1:2:0"), "file-v2:4:1:2:0"));
        // Nothing tells that it is another file.
        assert!(may_be_one_file(None, "file-v2:3:1:2:3"));
    }

    #[test]
    fn a_copy_is_proposed_under_a_free_name() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("Report.final.pdf");
        std::fs::write(&source, b"protected").unwrap();
        assert_eq!(
            copy_name(&source).as_deref(),
            Some("Report.final (copy).pdf")
        );
        std::fs::write(dir.path().join("Report.final (copy).pdf"), b"taken").unwrap();
        assert_eq!(
            copy_name(&source).as_deref(),
            Some("Report.final (copy 2).pdf")
        );
    }
}
