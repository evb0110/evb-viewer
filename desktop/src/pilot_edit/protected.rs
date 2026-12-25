//! Signed, protected and damaged inputs (M18, section 9.2), after `preparePdf` in
//! `documentWorkingCopyHandlers.ts`. A password-protected or restricted PDF opens as the engine's
//! decrypted copy, a damaged one (`corrupt-xref`) as its repaired copy. Either copy becomes the
//! document's working revision, marked as the open's own (`open_only`, `evbPreparedOpen`), with the
//! source as its destination: the source stays as it was until the reader saves, and a copy nobody
//! edited is neither restored after a crash nor kept when its last view closes. A signed source, or one
//! whose signatures cannot be read, needs Save As, since a plain Save rewrites the whole file. So does a
//! source whose repaired copy may lack pages, which the reader is told.
//!
//! The password is a trust-boundary value: it lives in a `Secret` that wipes its bytes when dropped,
//! reaches the engine only on its standard input, and is never logged, stored, drafted or shown.
use super::{Error, PilotEdit, store_error};
use crate::{
    engine::{self, Scratch},
    store::{
        Store,
        directory::{
            Change, DocumentDirectory, DraftsAfter, Init, Mutation, MutationResult, Name, Source,
        },
        manifest::PreparedOpen,
        witness,
    },
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

/// The engine's ceiling for a password, in UTF-8 bytes (`PDF_DECRYPT_PASSWORD_MAX_BYTES`).
pub(crate) const MAX_PASSWORD_BYTES: usize = 4_095;

/// A typed password. Its bytes are wiped when it is dropped; it has no `Debug` or `Display`.
#[derive(Default)]
pub struct Secret(String);

impl Secret {
    pub fn from_owned(text: String) -> Self {
        Self(text)
    }

    #[cfg(test)]
    pub fn push(&mut self, text: &str) -> bool {
        if self.0.len() + text.len() <= MAX_PASSWORD_BYTES {
            self.0.push_str(text);
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub fn pop(&mut self) {
        self.0.pop();
    }

    #[cfg(test)]
    pub fn chars(&self) -> usize {
        self.0.chars().count()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Moves the typed password out, leaving this one empty.
    #[cfg(test)]
    pub fn take(&mut self) -> Self {
        Self(std::mem::take(&mut self.0))
    }
}

pub(crate) fn wipe_string(text: &mut String) {
    // SAFETY: zero bytes are valid UTF-8, and the string is emptied right after.
    unsafe { text.as_bytes_mut().fill(0) };
    text.clear();
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe_string(&mut self.0);
    }
}

#[cfg(test)]
thread_local! {
    /// For the unit tests, which have no engine to ask: a file is signed when it names a `/ByteRange`.
    pub static NO_SIGNATURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the PDF at `path` is signed; `None` where the file itself does not tell, and an error where it could
/// not be asked. Another program can hold a file for a moment, as a virus scanner does, so for about a second
/// it is asked again: call it on a worker.
pub(super) fn signed(path: &Path) -> Result<Option<bool>, Error> {
    signed_in(path, false)
}

/// `signed`. A copy of a damaged file (`is_rebuilt`) can have lost the signature that a field names, so there
/// that is no empty field.
fn signed_in(path: &Path, is_rebuilt: bool) -> Result<Option<bool>, Error> {
    let mut answer = ask_signed(path, is_rebuilt);
    for pause in [150, 300, 500] {
        match &answer {
            Ok(_) => break,
            Err(error) if opens_prepared(&error.code) => return Ok(None),
            Err(_) => {}
        }
        std::thread::sleep(Duration::from_millis(pause));
        answer = ask_signed(path, is_rebuilt);
    }
    answer
}

fn ask_signed(path: &Path, is_rebuilt: bool) -> Result<Option<bool>, Error> {
    crate::store::drill::point("signature-asked")?;
    #[cfg(test)]
    if NO_SIGNATURE.get() {
        let bytes = std::fs::read(path)?;
        return Ok(Some(bytes.windows(10).any(|part| part == b"/ByteRange")));
    }
    let scratch = Scratch::create()?;
    let job =
        json!({"kind": "pdf-operation", "options": {"operation": "conformance", "afterPage": 0}});
    let result = engine::run(&[path], &scratch, job)?;
    Ok(read_signed(&result.report["data"], is_rebuilt))
}

fn read_signed(facts: &Value, is_rebuilt: bool) -> Option<bool> {
    let is_unclear = facts["hasUnreadableSignature"] == true
        || (is_rebuilt && facts["hasMissingSignature"] == true);
    facts["isSigned"]
        .as_bool()
        .filter(|signed| *signed || !is_unclear)
}

/// What one attempt to open a protected PDF found.
pub enum Unlock {
    /// Decrypted: the document, its working revision the decrypted copy.
    Opened(Box<PilotEdit>),
    /// The PDF needs a password, or the one given was not accepted.
    NeedsPassword,
    /// It is encrypted in a way the engine cannot decrypt.
    Unsupported,
    /// It turned out not to be encrypted: open it as it is.
    Plain,
}

impl PilotEdit {
    /// Decrypts the PDF at `source` with `password`, or without one for restrictions alone, into a new
    /// store directory. Runs the engine and the store: call it on a worker.
    pub fn unlock(
        source: &Path,
        store: &Store,
        password: Option<&Secret>,
    ) -> Result<Unlock, Error> {
        let version = witness::path_fact(source)?;
        let scratch = Scratch::create()?;
        let mut options = json!({"operation": "decryptFile"});
        if let Some(password) = password.filter(|password| !password.is_empty()) {
            options["payload"] = Value::String(password.0.clone());
        }
        let job = json!({"kind": "pdf-operation", "options": options});
        let run = engine::run(&[source], &scratch, job);
        let result = match run {
            Ok(result) => result,
            Err(error) if error.code == "needs-password" => return Ok(Unlock::NeedsPassword),
            Err(error) if matches!(error.code.as_str(), "encrypted" | "unsupported-filter") => {
                return Ok(Unlock::Unsupported);
            }
            Err(error) => return Err(error),
        };
        let data = &result.report["data"];
        if data["format"] != "evb-pdf-decrypt" || data["schemaVersion"] != 1 {
            return Err(Error::new("protocol", "Unknown decrypt report"));
        }
        match (data["outcome"].as_str(), result.output) {
            (Some("opened"), _) => Ok(Unlock::Plain),
            (Some("rewritten"), Some(output)) => {
                let edits =
                    Self::from_prepared(source, version, store, &output, PreparedOpen::Decrypted)?;
                Ok(Unlock::Opened(Box::new(edits)))
            }
            _ => Err(Error::new("protocol", "Malformed decrypt report")),
        }
    }

    /// `normalizePdfAppendBase` at open: the PDF at `source`, whose cross-reference table is damaged,
    /// as its repaired copy in a new store directory. On a worker.
    pub fn repair_open(source: &Path, store: &Store) -> Result<Self, Error> {
        let version = witness::path_fact(source)?;
        let repaired = repaired_copy(source, None, &|| false)?;
        let kind = if repaired.pages_missing {
            PreparedOpen::Incomplete
        } else {
            PreparedOpen::Repaired
        };
        Self::from_prepared(source, version, store, &repaired.path, kind)
    }

    /// A document whose working revision is the open's own copy at `prepared` of `version` of `source`.
    fn from_prepared(
        source: &Path,
        version: Option<String>,
        store: &Store,
        prepared: &Path,
        kind: PreparedOpen,
    ) -> Result<Self, Error> {
        let name = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document.pdf".into());
        let mut directory =
            DocumentDirectory::create(store, Name::File(&name), None, Init::Prepared(source, kind))
                .map_err(store_error)?;
        // Another program can replace the file while the engine reads it. A Save would then take the
        // new one for the version this copy is of. Another file id is another version here, whatever its
        // size and time.
        let baseline = directory.snapshot().baseline.clone().unwrap_or_default();
        if !witness::same(version.as_deref(), Some(&baseline)) {
            let _ = directory.remove();
            return Err(Error::new(
                "revision",
                "The file changed while it was being opened.",
            ));
        }
        let mut unsigned = false;
        let committed = directory.mutate(
            None,
            Mutation {
                change: Change::Rewrite {
                    source: Source::Path(prepared),
                    imported: false,
                    open_only: true,
                    destination: None,
                },
                drafts: DraftsAfter::Clear,
                inherit_text_identity: false,
            },
        );
        match committed {
            Ok(MutationResult::Committed(_)) => {
                // A plain Save rewrites the whole file: a signed original, or one with pages the copy
                // may lack, needs Save As. An unclear answer is not kept: each Save asks again.
                let noted = if matches!(kind, PreparedOpen::Incomplete) {
                    directory.protect_incomplete_original(source)
                } else {
                    // The engine rebuilds the index of a damaged file, also when it decrypts one, and does
                    // not say so.
                    match signed_in(prepared, true) {
                        Ok(Some(true)) => directory.protect_signed_original(source),
                        Ok(Some(false)) => {
                            unsigned = true;
                            directory.note_unsigned_original()
                        }
                        Ok(None) | Err(_) => Ok(()),
                    }
                };
                if let Err(error) = noted {
                    let _ = directory.remove();
                    return Err(store_error(error));
                }
            }
            other => {
                let _ = directory.remove();
                return Err(match other {
                    Err(error) => store_error(error),
                    _ => Error::new("revision", "The file changed while it was being opened."),
                });
            }
        }
        let mut edits = Self::new(PathBuf::from(source), Some(store.clone()));
        let revision = super::history_revision(&directory);
        Arc::make_mut(&mut edits.history).set_revision(revision);
        if unsigned {
            edits.document.unsigned.store(revision, Ordering::Relaxed);
        }
        *edits.document.directory.lock().unwrap() = Some(directory);
        Ok(edits)
    }

    pub fn opened_decrypted(&self) -> bool {
        self.document
            .directory
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|directory| directory.snapshot().opened_decrypted())
    }
}

/// The open failures a working copy answers: a password or restrictions, and a damaged
/// cross-reference table.
pub fn opens_prepared(code: &str) -> bool {
    matches!(code, "encrypted" | "corrupt-xref")
}

/// A validated copy, in `scratch` while it is kept.
pub(super) struct Repaired {
    pub scratch: Scratch,
    pub path: PathBuf,
    /// The input is cut off, or names pages it does not have.
    pub pages_missing: bool,
}

/// Rebuilds the structure of `input` into a scratch copy (`conformance-repair`, which keeps object
/// numbers) and validates it: the engine's structure check passes and its pages read, `pages` of them
/// when given. Anything else is `validation`, and nothing is written. `stopped` ends it at any point.
pub(super) fn repaired_copy(
    input: &Path,
    pages: Option<usize>,
    stopped: &dyn Fn() -> bool,
) -> Result<Repaired, Error> {
    let scratch = Scratch::create()?;
    let job = json!({"kind": "pdf-structure", "options": {"kind": "conformance-repair"}});
    let result = engine::run_cancellable(&[input], &scratch, job, stopped, |_, _| {})?;
    let pages_missing = result.report["pagesMissing"] == true;
    let path = result
        .output
        .ok_or_else(|| Error::new("protocol", "No repaired PDF was produced"))?;
    let check = Scratch::create()?;
    let checked = engine::run_cancellable(
        &[&path],
        &check,
        json!({"kind": "pdf-structure", "options": {"kind": "check"}}),
        stopped,
        |_, _| {},
    );
    let read = engine::read_page_sizes(&path).map(|sizes| sizes.pages.len());
    match (checked, read) {
        (Ok(_), Ok(count)) if count > 0 && pages.is_none_or(|pages| pages == count) => {
            Ok(Repaired {
                scratch,
                path,
                pages_missing,
            })
        }
        _ => Err(Error::new(
            "validation",
            "The repaired PDF did not pass its validity check, so nothing was written.",
        )),
    }
}
#[cfg(test)]
mod secret_tests {
    use super::*;

    #[test]
    fn a_file_replaced_while_the_engine_read_it_is_not_opened() {
        let dir = crate::store::testing::scratch("prepared-replaced");
        let store = Store::open(&dir.join("store")).unwrap();
        let (source, copy) = (dir.join("locked.pdf"), dir.join("copy.pdf"));
        std::fs::write(&source, b"%PDF-1.4\n").unwrap();
        std::fs::write(&copy, b"%PDF-1.4\n% open\n").unwrap();
        let version = witness::path_fact(&source).unwrap();
        // Same size and time: another file is another version all the same.
        let (time, new) = (
            std::fs::metadata(&source).unwrap().modified().unwrap(),
            dir.join("new.pdf"),
        );
        std::fs::write(&new, b"%PDF-1.5\n").unwrap();
        let file = std::fs::File::options().write(true).open(&new).unwrap();
        file.set_modified(time).unwrap();
        drop(file);
        std::fs::rename(&new, &source).unwrap();
        let open = |version| {
            PilotEdit::from_prepared(&source, version, &store, &copy, PreparedOpen::Decrypted)
        };
        assert_eq!(open(version).err().unwrap().code, "revision");
        assert!(open(witness::path_fact(&source).unwrap()).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The opening asks the copy of a damaged or encrypted file, before any page is changed. That answer stays:
    /// such an original cannot be asked itself.
    #[test]
    fn a_save_uses_what_the_opening_learned_of_the_original() {
        use crate::store::drill::{Forced, testing as hooks};
        NO_SIGNATURE.set(true);
        let dir = crate::store::testing::scratch("prepared-signature");
        let store = Store::open(&dir.join("store")).unwrap();
        let (source, copy) = (dir.join("locked.pdf"), dir.join("copy.pdf"));
        for unclear in [false, true] {
            std::fs::write(&source, b"%PDF-1.4\n").unwrap();
            std::fs::write(&copy, b"%PDF-1.4\n% open\n").unwrap();
            if unclear {
                hooks::on("signature-asked", || Err(std::io::Error::other(Forced)));
            }
            let version = witness::path_fact(&source).unwrap();
            let opened =
                PilotEdit::from_prepared(&source, version, &store, &copy, PreparedOpen::Decrypted);
            hooks::clear();
            let edits = opened.unwrap();
            let id = edits.directory_id().unwrap();
            {
                // As a page operation does.
                let mut slot = edits.document.directory.lock().unwrap();
                let directory = slot.as_mut().unwrap();
                let current = directory.state().current.map(|revision| revision.id);
                directory
                    .mutate(current, Mutation::new(Change::Append(b"% pages\n")))
                    .unwrap();
            }
            // The working copy answers, the damaged original does not.
            let mut asked = 0;
            hooks::on("signature-asked", move || {
                asked += 1;
                if asked == 1 {
                    Ok(())
                } else {
                    Err(std::io::Error::other(Forced))
                }
            });
            let mut slot = edits.document.directory.lock().unwrap();
            let directory = slot.as_mut().unwrap();
            let input = store
                .root()
                .join(crate::store::manifest::DOCUMENTS_DIR)
                .join(&id)
                .join(directory.state().current.unwrap().file);
            let answer =
                super::super::keep_signed_original(directory, &edits.document, &input, None);
            // An unclear answer is never kept, neither as "signed" nor as "not signed".
            assert!(directory.state().protected_original.is_none());
            assert_eq!(directory.opened_unsigned(), !unclear);
            assert_eq!(answer.is_ok(), !unclear);
            drop(slot);
            hooks::clear();
            edits.retire(true).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// After a crash the stored answer of the opening counts: a password file cannot be asked itself.
    #[test]
    fn a_recovered_password_file_is_saved_to_its_own_file() {
        use crate::store::drill::{Forced, testing as hooks};
        NO_SIGNATURE.set(true);
        let dir = crate::store::testing::scratch("prepared-recovered");
        let store = Store::open(&dir.join("store")).unwrap();
        let (source, copy) = (dir.join("locked.pdf"), dir.join("copy.pdf"));
        // Without the record of a signature, or in a store of an older version, nothing is known.
        for (signed, lost) in [(false, false), (true, false), (true, true), (false, true)] {
            let original = b"%PDF-1.4\n% locked\n";
            std::fs::write(&source, original).unwrap();
            let bytes: &[u8] = if signed {
                b"%PDF-1.4\n/ByteRange\n"
            } else {
                b"%PDF-1.4\n% open\n"
            };
            std::fs::write(&copy, bytes).unwrap();
            let version = witness::path_fact(&source).unwrap();
            let edits =
                PilotEdit::from_prepared(&source, version, &store, &copy, PreparedOpen::Decrypted)
                    .unwrap();
            let id = edits.directory_id().unwrap();
            drop(edits);
            let mut directory = DocumentDirectory::open(&store, &id).unwrap();
            let current = directory.state().current.map(|revision| revision.id);
            let edited: &[u8] = b"%PDF-1.4\n% without the page\n";
            directory
                .mutate(
                    current,
                    Mutation::new(Change::Rewrite {
                        source: Source::Bytes(edited),
                        imported: false,
                        open_only: false,
                        destination: None,
                    }),
                )
                .unwrap();
            drop(directory);
            if lost && signed {
                let record = store.root().join(crate::store::signed::DIR);
                std::fs::remove_file(record.join(format!("{id}.json"))).unwrap();
            } else if lost {
                let file = store
                    .root()
                    .join(crate::store::manifest::DOCUMENTS_DIR)
                    .join(&id)
                    .join(crate::store::manifest::MANIFEST_NAME);
                let mut manifest: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
                let known = manifest.as_object_mut().unwrap();
                assert!(known.remove("evbUnsignedOriginal").is_some());
                std::fs::write(&file, manifest.to_string()).unwrap();
            }
            let directory = DocumentDirectory::open(&store, &id).unwrap();
            let (mut edits, _) =
                PilotEdit::recover(source.clone(), &store, directory, "tab", |_| None).unwrap();
            // The working copy answers, the file itself does not.
            let mut asked = 0;
            hooks::on("signature-asked", move || {
                asked += 1;
                if asked == 1 {
                    Ok(())
                } else {
                    Err(std::io::Error::other(Forced))
                }
            });
            let saved = edits.save(None, "", &[]);
            hooks::clear();
            let kept = signed || lost;
            let wanted = if kept { &original[..] } else { edited };
            assert_eq!(saved.is_ok(), !kept);
            assert_eq!(std::fs::read(&source).unwrap(), wanted);
            if kept {
                let copy = dir.join(format!("copy-{signed}-{lost}.pdf"));
                edits.save(Some(&copy), "", &[]).unwrap();
                assert_eq!(std::fs::read(&copy).unwrap(), edited);
                assert_eq!(std::fs::read(&source).unwrap(), original);
            }
            edits.retire(true).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A field that names a missing object is empty, except in a copy that can have lost it.
    #[test]
    fn a_field_whose_signature_is_missing_is_empty_only_in_the_file_itself() {
        for (facts, own, rebuilt) in [
            (json!({"isSigned": false}), Some(false), Some(false)),
            (
                json!({"isSigned": false, "hasMissingSignature": true}),
                Some(false),
                None,
            ),
            (
                json!({"isSigned": false, "hasUnreadableSignature": true}),
                None,
                None,
            ),
            (
                json!({"isSigned": true, "hasUnreadableSignature": true, "hasMissingSignature": true}),
                Some(true),
                Some(true),
            ),
            (json!({}), None, None),
        ] {
            assert_eq!(read_signed(&facts, false), own, "{facts}");
            assert_eq!(read_signed(&facts, true), rebuilt, "{facts}");
        }
    }

    #[test]
    fn secret_accepts_up_to_4095_bytes_and_signals_overflow() {
        let mut secret = Secret::default();
        assert!(secret.push(&"a".repeat(2_000)));
        assert_eq!(secret.chars(), 2_000);
        assert!(secret.push(&"b".repeat(2_095)));
        assert_eq!(secret.chars(), MAX_PASSWORD_BYTES);
        assert!(!secret.push("x"));
        assert_eq!(secret.chars(), MAX_PASSWORD_BYTES);
    }
}
