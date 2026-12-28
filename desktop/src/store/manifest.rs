//! Manifest version 1 of `packages/document-store/manifest.ts`, the only commit point of a document
//! directory. Decoding accepts exactly what `isManifest` accepts. Fields this version does not know are
//! kept and written back, as the TypeScript store's object spreads keep them.

use super::{fsio, kept_notices::KeptCause, signed, witness};
use crate::bounded_json::is_place;
use serde_json::{Map, Value};
use std::{io, path::Path};

/// The manifest key that marks a working revision an open made itself (M18): a protected PDF's decrypted
/// copy or a damaged PDF's repaired one. The predecessor keeps unknown keys.
const PREPARED_OPEN: &str = "evbPreparedOpen";
const DECRYPTED_OPEN: &str = "evbDecryptedOpen";
/// The working copy may lack pages of the damaged destination.
const PAGES_MISSING: &str = "evbPagesMissing";
/// The repair found every page of the damaged destination, or the destination is this app's own file since.
/// Drafts of versions that did not check have neither key.
const PAGES_COMPLETE: &str = "evbPagesComplete";
const OPENED_CONTENT: &str = "evbOpenedContent";
const TAKEN_CONTENT: &str = "evbTakenContent";
const TAKING: &str = "evbTaking";
const OPENED_PAGES: &str = "evbOpenedPages";
const OPENED_MARKS: &str = "evbOpenedMarks";
/// Edits show on another file only with proof that their pages are in it. Records of versions that did not
/// describe the opened file lack the key: for them the same size and time are all there is.
const NEEDS_PROOF: &str = "evbNeedsProof";
/// The `witness::Seen::lasting` of the destination, from the look that made it the baseline.
const BASELINE_APPROVAL: &str = "evbBaselineApproval";
/// The last `meanwhile` number whose files later drafts replaced.
const MEANWHILE_ENDED: &str = "evbMeanwhileEnded";
/// How many pages the Assistant took out that the destination still has.
const REMOVED_BY_ASSISTANT: &str = "evbRemovedByAssistant";
/// The reader gave up the unsaved work in this revision, but an interrupted Save still needs the record.
const DISCARDED: &str = "evbDiscarded";
/// The `signed::mark` of the protection record that a Save As ended. The record itself can still be there.
const PROTECTION_ENDED: &str = "evbProtectionEnded";
/// In a publish record: its file is installed, and the staging name is a second name of it.
const INSTALLED: &str = "evbInstalled";
/// Why the version was kept that a finished Save still has to name.
const OTHER_PROGRAM: &str = "evbOtherProgram";
/// Where an owed kept version still was before it got its name, and its metadata and content witness.
const KEPT_FROM: &str = "evbKeptFrom";

#[derive(Clone, Copy)]
pub enum PreparedOpen {
    Decrypted,
    Repaired,
    /// Repaired from a file that is cut off or names pages it does not have.
    Incomplete,
}

pub const DOCUMENTS_DIR: &str = "documents";
pub const MANIFEST_NAME: &str = "manifest.json";

/// Whether the document directory `dir` has a manifest. An empty file is none: `installed::left_out`
/// puts one where the manifest is missing.
pub fn is_in(dir: &Path) -> io::Result<bool> {
    match dir.join(MANIFEST_NAME).symlink_metadata() {
        Ok(meta) => Ok(!meta.is_file() || meta.len() > 0),
        Err(error) if fsio::is_missing(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn is_store_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

pub fn is_ext(ext: &str) -> bool {
    (1..=16).contains(&ext.len()) && ext.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// `r<digits>.<ext>`.
pub fn is_revision_file(name: &str) -> bool {
    let Some(rest) = name.strip_prefix('r') else {
        return false;
    };
    let Some((digits, ext)) = rest.split_once('.') else {
        return false;
    };
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) && is_ext(ext)
}

/// `drafts-<[A-Za-z0-9-]{1,64}>.json`.
pub fn is_drafts_file(name: &str) -> bool {
    name.strip_prefix("drafts-")
        .and_then(|rest| rest.strip_suffix(".json"))
        .is_some_and(|middle| {
            (1..=64).contains(&middle.len())
                && middle
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

pub fn mint_text_identity() -> String {
    format!("ti1:{}", super::fsio::random_hex(16))
}

/// `parseTextIdentity`: the value when it is a current-version text identity.
pub fn parse_text_identity(value: Option<&str>) -> Option<String> {
    let value = value?;
    let body = value.strip_prefix("ti1:")?;
    ((8..=128).contains(&body.len())
        && body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'))
    .then(|| value.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Foreign {
    Staged,
    Committed,
}

/// The bytes `[0, length)` of `file`.
#[derive(Clone, Debug, PartialEq)]
pub struct Revision {
    pub id: u64,
    pub file: String,
    pub length: u64,
    pub witness: Option<String>,
    pub foreign: Option<Foreign>,
    pub open_only: bool,
    pub text_identity: Option<String>,
    pub ocr_applied: bool,
    pub extra: Map<String, Value>,
}

impl Revision {
    pub fn new(id: u64, file: String, length: u64) -> Self {
        Self {
            id,
            file,
            length,
            witness: None,
            foreign: None,
            open_only: false,
            text_identity: None,
            ocr_applied: false,
            extra: Map::new(),
        }
    }

    /// The content of these bytes, when `without_destination` made this revision.
    pub(super) fn taken_content(&self) -> Option<&str> {
        self.extra.get(TAKEN_CONTENT)?.as_str()
    }
}

/// History entry: a revision with a file, or revision 1 kept as the destination's witness alone.
#[derive(Clone, Debug, PartialEq)]
pub enum HistoryRevision {
    File(Revision),
    Destination {
        witness: String,
        text_identity: Option<String>,
        extra: Map<String, Value>,
    },
}

impl HistoryRevision {
    pub fn id(&self) -> u64 {
        match self {
            Self::File(revision) => revision.id,
            Self::Destination { .. } => 1,
        }
    }

    pub fn witness(&self) -> Option<&str> {
        match self {
            Self::File(revision) => revision.witness.as_deref(),
            Self::Destination { witness, .. } => Some(witness),
        }
    }

    pub fn text_identity(&self) -> Option<&str> {
        match self {
            Self::File(revision) => revision.text_identity.as_deref(),
            Self::Destination { text_identity, .. } => text_identity.as_deref(),
        }
    }

    pub fn as_file(&self) -> Option<&Revision> {
        match self {
            Self::File(revision) => Some(revision),
            Self::Destination { .. } => None,
        }
    }

    pub fn as_file_mut(&mut self) -> Option<&mut Revision> {
        match self {
            Self::File(revision) => Some(revision),
            Self::Destination { .. } => None,
        }
    }
}

/// A publish whose outcome is unknown (`IPendingPublish`).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PendingPublish {
    pub destination: String,
    pub witness: Option<String>,
    pub temp: Option<String>,
    pub baseline: Option<String>,
    pub extra: Map<String, Value>,
}

impl PendingPublish {
    /// The record of a finished Save whose staging name could not be removed yet. The old app deletes a
    /// staging file that has the recorded witness, or any where none is recorded, whatever the destination
    /// holds by then. So the record gets a witness that no file has.
    pub(super) fn installed(mut self) -> Self {
        self.witness = Some(INSTALLED.into());
        self.extra.insert(INSTALLED.into(), Value::Bool(true));
        self
    }

    /// The record of a finished Save whose kept version the list of kept originals did not take (`is_owed`).
    /// `from` names where the version still was before it got the name `kept`, and its metadata and content witness.
    pub(super) fn owed(
        destination: String,
        kept: &Path,
        cause: KeptCause,
        from: Option<(&Path, &str)>,
    ) -> Self {
        let mut owed = Self {
            destination,
            temp: Some(kept.to_string_lossy().into_owned()),
            ..Self::default()
        };
        let is_other = cause == KeptCause::OtherProgram;
        owed.extra.insert(OTHER_PROGRAM.into(), is_other.into());
        if let Some((source, fact)) = from {
            owed.extra.insert(
                KEPT_FROM.into(),
                Value::Array(vec![
                    source.to_string_lossy().into_owned().into(),
                    fact.into(),
                ]),
            );
        }
        owed.installed()
    }

    pub(super) fn kept_from(&self) -> Option<(&str, &str)> {
        let from = self.extra.get(KEPT_FROM)?.as_array()?;
        if from.len() != 2 {
            return None;
        }
        Some((from[0].as_str()?, from[1].as_str()?))
    }

    pub(super) fn kept_cause(&self) -> KeptCause {
        match self.extra.get(OTHER_PROGRAM) {
            Some(Value::Bool(true)) => KeptCause::OtherProgram,
            _ => KeptCause::FailedSave,
        }
    }

    pub(super) fn is_owed(&self) -> bool {
        self.extra.contains_key(OTHER_PROGRAM)
    }

    pub(super) fn is_installed(&self) -> bool {
        self.extra.get(INSTALLED) == Some(&Value::Bool(true))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub ext: String,
    pub name: Option<String>,
    pub next: u64,
    pub current: Option<Revision>,
    pub history: Vec<HistoryRevision>,
    pub destination: Option<String>,
    pub baseline: Option<String>,
    pub destination_text_identity: Option<String>,
    pub pending_publish: Option<PendingPublish>,
    pub unsettled: Option<Vec<PendingPublish>>,
    pub drafts: Option<String>,
    pub extra: Map<String, Value>,
}

impl Manifest {
    pub fn new(ext: String, name: Option<String>) -> Self {
        Self {
            ext,
            name,
            next: 2,
            current: None,
            history: Vec::new(),
            destination: None,
            baseline: None,
            destination_text_identity: None,
            pending_publish: None,
            unsettled: None,
            drafts: None,
            extra: Map::new(),
        }
    }

    // Older stores preserve unknown fields and still see the conversion's clean baseline.
    pub(super) fn set_picture(&mut self, original: &crate::workspace::document::Original) {
        self.extra
            .insert("evbViewedPicture".into(), serde_json::json!(original));
    }

    pub(crate) fn picture(&self) -> Option<crate::workspace::document::Original> {
        serde_json::from_value(self.extra.get("evbViewedPicture")?.clone()).ok()
    }

    /// `isDirty`: drafts exist, a publish is unresolved, or the current bytes are not known to be the baseline.
    pub fn is_dirty(&self) -> bool {
        self.drafts.is_some() || self.needs_publication()
    }

    /// Whether every publish of the document has a known outcome.
    pub fn is_settled(&self) -> bool {
        self.pending_publish.is_none() && self.unsettled.is_none()
    }

    /// Adds the records of kept versions that the list still has to take, each once.
    pub(super) fn owe(&mut self, owed: Vec<PendingPublish>) {
        for owed in owed {
            let unsettled = self.unsettled.get_or_insert_default();
            let is_known = unsettled.iter().any(|known| {
                known == &owed
                    || (known.is_owed()
                        && owed.is_owed()
                        && known.destination == owed.destination
                        && known.temp == owed.temp)
            });
            if !is_known {
                unsettled.push(owed);
            }
        }
    }

    /// Takes out the record of a version that did not get the name in it.
    pub(super) fn pay(&mut self, owed: &PendingPublish) {
        if let Some(unsettled) = &mut self.unsettled {
            unsettled.retain(|known| known != owed);
        }
        self.unsettled = self.unsettled.take().filter(|left| !left.is_empty());
    }

    /// Recovery may have consumed the drafts into working bytes before
    /// publication. Those bytes still need Save even with an empty history.
    pub fn needs_publication(&self) -> bool {
        // After Save As, the old drive can still owe us a settlement. Its record
        // keeps the directory alive, but cannot make the new, acknowledged copy dirty.
        let is_open = |record: &PendingPublish| {
            let proof = record.witness.as_deref().and_then(witness::content_fact);
            let here = self
                .destination
                .as_ref()
                .is_none_or(|p| p == &record.destination);
            !record.is_installed() && (proof.is_none() || self.current.is_none() || here)
        };
        self.pending_publish.is_some()
            || (self.unsettled.iter().flatten()).any(is_open)
            || self.current.as_ref().is_some_and(|current| {
                !witness::same(current.witness.as_deref(), self.baseline.as_deref())
            })
    }

    /// The same record without the work the reader discarded.
    pub(super) fn discarding(&self) -> Self {
        let mut next = Self {
            drafts: None,
            ..self.clone()
        };
        next.extra.insert(DISCARDED.into(), self.revision_mark());
        next
    }

    /// Whether everything unsaved here was discarded. Only an interrupted Save keeps the directory then.
    /// Later work, also of a version that does not know the mark, has other bytes or drafts.
    pub fn is_discarded(&self) -> bool {
        self.drafts.is_none() && self.extra.get(DISCARDED) == Some(&self.revision_mark())
    }

    fn revision_mark(&self) -> Value {
        self.current.as_ref().map_or(1, |current| current.id).into()
    }

    pub(crate) fn is_unchanged_baseline_copy(&self, revision: &Revision) -> bool {
        revision.id == 1
            && revision.foreign.is_none()
            && revision.witness.is_some()
            && witness::same(revision.witness.as_deref(), self.baseline.as_deref())
    }

    /// Describes the opened version for a directory that could not keep a copy of it: its content, a
    /// fingerprint of its pages, and a mark of what each page paints.
    pub(super) fn describe_opened(
        &mut self,
        content: &str,
        pages: Option<&str>,
        marks: Option<&str>,
    ) {
        self.extra.insert(OPENED_CONTENT.into(), content.into());
        if let Some(pages) = pages {
            self.extra.insert(OPENED_PAGES.into(), pages.into());
        }
        if let Some(marks) = marks {
            self.extra.insert(OPENED_MARKS.into(), marks.into());
        }
    }

    /// The baseline is no longer the opened version.
    pub(super) fn forget_opened(&mut self) {
        self.extra.remove(OPENED_CONTENT);
        self.extra.remove(OPENED_PAGES);
        self.extra.remove(OPENED_MARKS);
    }

    pub fn opened_content(&self) -> Option<&str> {
        self.extra.get(OPENED_CONTENT)?.as_str()
    }

    pub fn opened_pages(&self) -> Option<&str> {
        self.extra.get(OPENED_PAGES)?.as_str()
    }

    pub(super) fn meanwhile_ended(&self) -> u64 {
        self.extra
            .get(MEANWHILE_ENDED)
            .and_then(Value::as_u64)
            .unwrap_or_default()
    }

    pub(super) fn end_meanwhile(&mut self, number: u64) {
        self.extra.insert(MEANWHILE_ENDED.into(), number.into());
    }

    pub fn opened_marks(&self) -> Option<&str> {
        self.extra.get(OPENED_MARKS)?.as_str()
    }

    /// Notes the `witness::Seen::lasting` of the look that made the destination the baseline.
    pub(super) fn note_approval(&mut self, approval: Option<String>) {
        match approval {
            Some(approval) => self.extra.insert(BASELINE_APPROVAL.into(), approval.into()),
            None => self.extra.remove(BASELINE_APPROVAL),
        };
    }

    /// That note, while it is one of the present baseline. A Save names another one without a note: its new
    /// file changed a moment ago.
    pub(super) fn baseline_approval(&self) -> Option<&str> {
        let approval = self.extra.get(BASELINE_APPROVAL)?.as_str()?;
        witness::same(witness::approved_fact(approval), self.baseline.as_deref())
            .then_some(approval)
    }

    /// Notes from the first commit on that the size and time of a file do not prove it: a crash can come
    /// before the opened version is copied or described.
    pub(super) fn require_proof(&mut self) {
        self.extra.insert(NEEDS_PROOF.into(), Value::Bool(true));
    }

    pub fn needs_proof(&self) -> bool {
        self.extra.get(NEEDS_PROOF) == Some(&Value::Bool(true))
    }

    /// Record why the working copy was made before its first revision can be recovered.
    pub(super) fn mark_prepared_open(&mut self, kind: PreparedOpen) {
        self.extra.insert(PREPARED_OPEN.into(), Value::Bool(true));
        match kind {
            PreparedOpen::Decrypted => {
                self.extra.insert(DECRYPTED_OPEN.into(), Value::Bool(true));
            }
            PreparedOpen::Incomplete => self.mark_pages_missing(),
            PreparedOpen::Repaired => self.mark_pages_complete(),
        }
    }

    /// Notes, in the commit that names the new file, that `record` protects nothing any more.
    pub(super) fn end_protection(&mut self, record: &signed::Protected) {
        self.extra
            .insert(PROTECTION_ENDED.into(), signed::mark(record).into());
    }

    pub fn has_ended_protection(&self, record: &signed::Protected) -> bool {
        self.extra.get(PROTECTION_ENDED).and_then(Value::as_str) == Some(&signed::mark(record))
    }

    pub(super) fn forget_ended_protection(&mut self) {
        self.extra.remove(PROTECTION_ENDED);
    }

    fn mark_pages_complete(&mut self) {
        self.extra.insert(PAGES_COMPLETE.into(), Value::Bool(true));
    }

    pub(super) fn mark_pages_missing(&mut self) {
        self.extra.insert(PAGES_MISSING.into(), Value::Bool(true));
    }

    /// Whether the damaged destination may hold pages the working copy lacks. So may that of a repaired
    /// copy without a record that it is complete.
    pub fn pages_missing(&self) -> bool {
        let is_set = |key| self.extra.get(key) == Some(&Value::Bool(true));
        is_set(PAGES_MISSING)
            || (is_set(PREPARED_OPEN) && !is_set(DECRYPTED_OPEN) && !is_set(PAGES_COMPLETE))
    }

    /// Only a decrypted copy needs the warning. Consent belongs to the current open session.
    pub fn opened_decrypted(&self) -> bool {
        self.extra.get(DECRYPTED_OPEN) == Some(&Value::Bool(true))
    }

    pub(super) fn note_removed_by_assistant(&mut self, pages: u32) {
        if pages == 0 {
            self.extra.remove(REMOVED_BY_ASSISTANT);
        } else {
            self.extra.insert(REMOVED_BY_ASSISTANT.into(), pages.into());
        }
    }

    pub fn removed_by_assistant(&self) -> u32 {
        let pages = self.extra.get(REMOVED_BY_ASSISTANT).and_then(Value::as_u64);
        pages.map_or(0, |pages| pages.try_into().unwrap_or(u32::MAX))
    }

    /// A confirmed publication makes the unprotected file the new baseline, even after a crash.
    pub(super) fn acknowledge_publication(&mut self, destination: String, witness: String) {
        self.destination = Some(destination);
        self.baseline = Some(witness);
        self.extra.remove(DECRYPTED_OPEN);
        self.extra.remove(REMOVED_BY_ASSISTANT);
        self.extra.remove(TAKING);
        self.extra.remove(PAGES_MISSING);
        self.mark_pages_complete();
        self.forget_opened();
    }

    /// Notes, before the copy, that the document takes the bytes of its destination as its first revision.
    /// Until that copy is committed no revision names it, and the destination can be gone by the next start.
    /// `opened`: these are the bytes the document was opened with.
    pub(super) fn taking(&self, content: &str, opened: bool) -> Self {
        let mut next = self.clone();
        next.extra.insert(
            TAKING.into(),
            serde_json::json!({"from": self.destination, "content": content, "opened": opened}),
        );
        next
    }

    /// The same file under its real path. A takeover's note follows it, and so its copy stays known.
    pub(super) fn rename_destination(&mut self, path: String) {
        if self.being_taken().is_some() {
            self.extra[TAKING]["from"] = path.as_str().into();
        }
        self.destination = Some(path);
    }

    /// The `content-v2` fact of the bytes being taken, and whether they are the opened ones.
    pub(super) fn being_taken(&self) -> Option<(&str, bool)> {
        let note = self.extra.get(TAKING)?;
        if self.current.is_some() || note["from"].as_str() != Some(self.destination.as_deref()?) {
            return None;
        }
        Some((note["content"].as_str()?, note["opened"] == true))
    }

    /// Whether a takeover left a note here, also when an edit gave the document other bytes meanwhile.
    pub(super) fn has_taking_note(&self) -> bool {
        self.extra.contains_key(TAKING)
    }

    /// `current`, the copy a takeover made, is the document's private copy now.
    pub(super) fn with_taken_copy(&self, current: Revision) -> Self {
        let mut next = Self {
            current: Some(current),
            ..self.clone()
        };
        next.extra.remove(TAKING);
        next
    }

    /// The file that can hold those bytes. Nothing deletes it for being unnamed.
    pub fn taken_file(&self) -> Option<String> {
        let unplaced = self.destination.is_none() && self.current.is_none();
        (self.being_taken().is_some() || unplaced && self.has_taking_note())
            .then(|| format!("r1.{}", self.ext))
    }

    /// The document of a file the reader never chose: every byte of it is unsaved and only a Save As, to be
    /// offered `name`, gives it a place. `current` holds those bytes.
    /// Its `content-v2` fact stays with it, to tell damaged bytes from them.
    pub(super) fn without_destination(
        &self,
        name: String,
        mut current: Revision,
        content: String,
    ) -> Self {
        current.extra.insert(TAKEN_CONTENT.into(), content.into());
        let mut next = Self {
            name: Some(name),
            current: Some(Revision {
                witness: None,
                foreign: None,
                open_only: false,
                ..current
            }),
            ..self.clone()
        };
        next.forget_destination();
        next.extra.remove(TAKING);
        next
    }

    /// Every byte the document has is unsaved from now on, also of an open's own copy.
    fn forget_destination(&mut self) {
        self.destination = None;
        self.baseline = None;
        self.destination_text_identity = None;
        // A version only the destination held goes with it.
        self.history.retain(|revision| revision.as_file().is_some());
        self.extra.remove(PREPARED_OPEN);
        self.extra.remove(DECRYPTED_OPEN);
        self.forget_opened();
    }

    /// An open's own decrypted or repaired copy the reader has not edited (M18): only the open made its bytes.
    pub fn is_unedited_prepared_open(&self) -> bool {
        self.extra.get(PREPARED_OPEN) == Some(&Value::Bool(true)) && self.has_no_user_edits()
    }

    /// `hasNoUserEdits`.
    pub fn has_no_user_edits(&self) -> bool {
        self.drafts.is_none()
            && self.pending_publish.is_none()
            && self.unsettled.is_none()
            && self
                .current
                .as_ref()
                .is_none_or(|current| current.open_only || self.is_unchanged_baseline_copy(current))
            && self.history.iter().all(|revision| match revision {
                HistoryRevision::File(revision) => {
                    revision.open_only || self.is_unchanged_baseline_copy(revision)
                }
                HistoryRevision::Destination { .. } => true,
            })
    }

    /// `namedFiles`: every file of the directory the manifest names.
    pub fn named_files(&self) -> std::collections::BTreeSet<String> {
        self.current
            .iter()
            .chain(self.history.iter().filter_map(HistoryRevision::as_file))
            .map(|revision| revision.file.clone())
            .chain(self.drafts.clone())
            .collect()
    }

    /// `currentTextIdentity`.
    pub fn current_text_identity(&self) -> Option<String> {
        parse_text_identity(match &self.current {
            Some(current) => current.text_identity.as_deref(),
            None => self.destination_text_identity.as_deref(),
        })
    }
}

// ---- Decoding, exactly as `isManifest` accepts.

type Decoded<T> = Result<T, String>;

fn object<'a>(value: &'a Value, what: &str) -> Decoded<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| format!("{what} is not an object"))
}

fn opt_str(record: &Map<String, Value>, key: &str) -> Decoded<Option<String>> {
    match record.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("{key} is not a string")),
    }
}

/// The path under `key`, or `None` also for one that names no file for certain.
fn place(record: &Map<String, Value>, key: &str) -> Decoded<Option<String>> {
    Ok(opt_str(record, key)?.filter(|path| is_place(path)))
}

/// `isCount`: a safe non-negative integer.
fn count(value: Option<&Value>) -> Option<u64> {
    let number = value?;
    if let Some(number) = number.as_u64() {
        return (number <= 9_007_199_254_740_991).then_some(number);
    }
    let number = number.as_f64()?;
    (number >= 0.0 && number.fract() == 0.0 && number <= 9_007_199_254_740_991.0)
        .then_some(number as u64)
}

fn optional_true(record: &Map<String, Value>, key: &str) -> Decoded<bool> {
    match record.get(key) {
        None => Ok(false),
        Some(Value::Bool(true)) => Ok(true),
        Some(_) => Err(format!("{key} is neither absent nor true")),
    }
}

fn rest(record: &Map<String, Value>, known: &[&str]) -> Map<String, Value> {
    record
        .iter()
        .filter(|(key, _)| !known.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

const REVISION_KEYS: &[&str] = &[
    "id",
    "file",
    "length",
    "witness",
    "foreign",
    "openOnly",
    "textIdentity",
    "ocrApplied",
];

fn revision(value: &Value) -> Decoded<Revision> {
    let record = object(value, "a revision")?;
    let file = opt_str(record, "file")?.filter(|file| is_revision_file(file));
    let (Some(id), Some(file), Some(length)) =
        (count(record.get("id")), file, count(record.get("length")))
    else {
        return Err("a revision lacks id, a revision file name or length".into());
    };
    let foreign = match record.get("foreign") {
        None => None,
        Some(Value::String(text)) if text == "staged" => Some(Foreign::Staged),
        Some(Value::String(text)) if text == "committed" => Some(Foreign::Committed),
        Some(_) => return Err("foreign is neither staged nor committed".into()),
    };
    Ok(Revision {
        id,
        file,
        length,
        witness: opt_str(record, "witness")?,
        foreign,
        open_only: optional_true(record, "openOnly")?,
        text_identity: opt_str(record, "textIdentity")?,
        ocr_applied: optional_true(record, "ocrApplied")?,
        extra: rest(record, REVISION_KEYS),
    })
}

fn history_revision(value: &Value) -> Decoded<HistoryRevision> {
    let record = object(value, "a history revision")?;
    if record.contains_key("file") {
        return revision(value).map(HistoryRevision::File);
    }
    let witness = opt_str(record, "witness")?;
    let is_one = record.get("id").and_then(Value::as_f64) == Some(1.0);
    match witness {
        Some(witness) if is_one => Ok(HistoryRevision::Destination {
            witness,
            text_identity: opt_str(record, "textIdentity")?,
            extra: rest(record, &["id", "witness", "textIdentity"]),
        }),
        _ => Err("a destination revision is not revision 1 with a witness".into()),
    }
}

/// `None` for a publish to a place that cannot be told: nothing can settle it. A start names
/// its folder where a version of the file can be left (`unplaced_publishes`).
fn pending(value: &Value) -> Decoded<Option<PendingPublish>> {
    let record = object(value, "a publish record")?;
    let destination =
        opt_str(record, "destination")?.ok_or("a publish record has no destination")?;
    let record = PendingPublish {
        witness: opt_str(record, "witness")?,
        temp: place(record, "temp")?,
        baseline: opt_str(record, "baseline")?,
        extra: rest(record, &["destination", "witness", "temp", "baseline"]),
        destination,
    };
    Ok(is_place(&record.destination).then_some(record))
}

const MANIFEST_KEYS: &[&str] = &[
    "version",
    "ext",
    "name",
    "next",
    "current",
    "history",
    "destination",
    "baseline",
    "destinationTextIdentity",
    "pendingPublish",
    "unsettled",
    "drafts",
];

pub fn decode(value: &Value) -> Decoded<Manifest> {
    let record = object(value, "the manifest")?;
    if record.get("version").and_then(Value::as_f64) != Some(1.0) {
        return Err("the manifest is not version 1".into());
    }
    let ext = opt_str(record, "ext")?
        .filter(|ext| is_ext(ext))
        .ok_or("no valid ext")?;
    let next = count(record.get("next")).ok_or("next is not a count")?;
    let history = record
        .get("history")
        .and_then(Value::as_array)
        .ok_or("history is not an array")?
        .iter()
        .map(history_revision)
        .collect::<Decoded<_>>()?;
    let current = record.get("current").map(revision).transpose()?;
    let drafts = opt_str(record, "drafts")?;
    if drafts
        .as_deref()
        .is_some_and(|drafts| !is_drafts_file(drafts))
    {
        return Err("drafts is not a drafts file name".into());
    }
    let unsettled = match record.get("unsettled") {
        None => None,
        Some(Value::Array(records)) => {
            let records = records
                .iter()
                .filter_map(|record| pending(record).transpose());
            Some(records.collect::<Decoded<Vec<_>>>()?).filter(|known| !known.is_empty())
        }
        Some(_) => return Err("unsettled is not an array".into()),
    };
    let mut manifest = Manifest {
        ext,
        name: opt_str(record, "name")?,
        next,
        current,
        history,
        destination: opt_str(record, "destination")?,
        baseline: opt_str(record, "baseline")?,
        destination_text_identity: opt_str(record, "destinationTextIdentity")?,
        pending_publish: record
            .get("pendingPublish")
            .map(pending)
            .transpose()?
            .flatten(),
        unsettled,
        drafts,
        extra: rest(record, MANIFEST_KEYS),
    };
    let destination = manifest.destination.as_deref();
    if destination.is_some_and(|path| !is_place(path)) {
        manifest.forget_destination();
    }
    Ok(manifest)
}

pub fn decode_bytes(bytes: &[u8]) -> Decoded<Manifest> {
    let value: Value =
        crate::bounded_json::from_slice(bytes).map_err(|error| format!("not JSON: {error}"))?;
    decode(&value)
}

/// The destination and the staging name of each publish that `decode` leaves out.
pub(super) fn unplaced_publishes(bytes: &[u8]) -> Vec<(String, Option<String>)> {
    let value: Value = crate::bounded_json::from_slice(bytes).unwrap_or_default();
    let unsettled = value["unsettled"].as_array().into_iter().flatten();
    [&value["pendingPublish"]]
        .into_iter()
        .chain(unsettled)
        .filter_map(|record| {
            let destination = record["destination"]
                .as_str()
                .filter(|path| !is_place(path))?;
            let temp = record["temp"].as_str().map(str::to_owned);
            Some((destination.to_owned(), temp))
        })
        .collect()
}

// ---- Encoding: the same JSON names, absent fields left out as `JSON.stringify` leaves out `undefined`.

fn put(record: &mut Map<String, Value>, key: &str, value: Option<impl Into<Value>>) {
    if let Some(value) = value {
        record.insert(key.into(), value.into());
    }
}

fn encode_revision(revision: &Revision) -> Value {
    let mut record = revision.extra.clone();
    record.insert("id".into(), revision.id.into());
    record.insert("file".into(), revision.file.clone().into());
    record.insert("length".into(), revision.length.into());
    put(&mut record, "witness", revision.witness.clone());
    put(
        &mut record,
        "foreign",
        revision.foreign.map(|foreign| match foreign {
            Foreign::Staged => "staged",
            Foreign::Committed => "committed",
        }),
    );
    put(&mut record, "openOnly", revision.open_only.then_some(true));
    put(&mut record, "textIdentity", revision.text_identity.clone());
    put(
        &mut record,
        "ocrApplied",
        revision.ocr_applied.then_some(true),
    );
    Value::Object(record)
}

fn encode_history(revision: &HistoryRevision) -> Value {
    match revision {
        HistoryRevision::File(revision) => encode_revision(revision),
        HistoryRevision::Destination {
            witness,
            text_identity,
            extra,
        } => {
            let mut record = extra.clone();
            record.insert("id".into(), 1.into());
            record.insert("witness".into(), witness.clone().into());
            put(&mut record, "textIdentity", text_identity.clone());
            Value::Object(record)
        }
    }
}

fn encode_pending(record: &PendingPublish) -> Value {
    let mut out = record.extra.clone();
    out.insert("destination".into(), record.destination.clone().into());
    put(&mut out, "witness", record.witness.clone());
    put(&mut out, "temp", record.temp.clone());
    put(&mut out, "baseline", record.baseline.clone());
    Value::Object(out)
}

pub fn encode(manifest: &Manifest) -> Value {
    let mut record = manifest.extra.clone();
    record.insert("version".into(), 1.into());
    record.insert("ext".into(), manifest.ext.clone().into());
    put(&mut record, "name", manifest.name.clone());
    record.insert("next".into(), manifest.next.into());
    put(
        &mut record,
        "current",
        manifest.current.as_ref().map(encode_revision),
    );
    record.insert(
        "history".into(),
        Value::Array(manifest.history.iter().map(encode_history).collect()),
    );
    put(&mut record, "destination", manifest.destination.clone());
    put(&mut record, "baseline", manifest.baseline.clone());
    put(
        &mut record,
        "destinationTextIdentity",
        manifest.destination_text_identity.clone(),
    );
    put(
        &mut record,
        "pendingPublish",
        manifest.pending_publish.as_ref().map(encode_pending),
    );
    put(
        &mut record,
        "unsettled",
        manifest
            .unsettled
            .as_ref()
            .map(|records| Value::Array(records.iter().map(encode_pending).collect())),
    );
    put(&mut record, "drafts", manifest.drafts.clone());
    Value::Object(record)
}

pub fn encode_bytes(manifest: &Manifest) -> Vec<u8> {
    serde_json::to_vec(&encode(manifest)).expect("a manifest always serializes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips_a_typescript_manifest_and_keeps_unknown_fields() {
        let written = json!({
            "version": 1, "ext": "pdf", "name": "Book.pdf", "next": 4,
            "current": {"id": 3, "file": "r2.pdf", "length": 1200, "textIdentity": "ti1:abcdefgh", "ocrApplied": true, "later": [1]},
            "history": [
                {"id": 1, "witness": "file-v2:10:1:2:3", "textIdentity": "ti1:zzzzzzzz"},
                {"id": 2, "file": "r2.pdf", "length": 1000, "witness": "content-v2:1000:ab", "foreign": "committed"}
            ],
            "destination": "/tmp/Book.pdf", "baseline": "file-v2:10:1:2:3",
            "pendingPublish": {"destination": "/tmp/Book.pdf", "temp": "/tmp/.0123456789abcdef.tmp"},
            "unsettled": [{"destination": "/tmp/Old.pdf", "witness": "file-v2:1:1:1:1", "baseline": "file-v2:0:0:0:0"}],
            "drafts": "drafts-1234-abcd.json",
            "futureField": {"kept": true}
        });
        let manifest = decode(&written).unwrap();
        assert_eq!(manifest.current.as_ref().unwrap().length, 1200);
        assert!(manifest.is_dirty());
        assert_eq!(encode(&manifest), written);
    }

    #[test]
    fn a_name_with_half_a_character_does_not_cost_the_document() {
        let text = br#"{"version":1,"ext":"pdf","name":"half \ud83d.pdf","next":2,"history":[]}"#;
        let name = decode_bytes(text).ok().and_then(|manifest| manifest.name);
        assert_eq!(name.as_deref(), Some("half \u{fffd}.pdf"));
    }

    #[test]
    fn refuses_what_is_manifest_refuses() {
        let base = || json!({"version": 1, "ext": "pdf", "next": 2, "history": []});
        assert!(decode(&base()).is_ok());
        for (key, value) in [
            ("version", json!(2)),
            ("ext", json!("p.f")),
            ("next", json!(-1)),
            ("next", json!(1.5)),
            ("history", json!({})),
            ("drafts", json!("drafts-.json")),
            (
                "current",
                json!({"id": 1, "file": "../r1.pdf", "length": 1}),
            ),
            (
                "current",
                json!({"id": 1, "file": "r1.pdf", "length": 1, "openOnly": false}),
            ),
            ("current", json!(null)),
            ("pendingPublish", json!({"witness": "x"})),
            ("unsettled", json!({})),
        ] {
            let mut bad = base();
            bad[key] = value;
            assert!(decode(&bad).is_err(), "{key} = {}", bad[key]);
        }
    }
}
