//! Pure policy for offering to take back PDF and DjVu defaults still held by EVB Viewer Next.
//!
//! No silent writes, no remembered history, and no ProgID redirects:
//! 1. Does nothing unless a placed takeover receipt (`profile/native-migration/next-<id>.json`) exists.
//! 2. Uses one strict per-entry live-handler resolver for offer, click, and completion.
//! 3. Settles PDF and DjVu independently: Unknown writes nothing and retries up to 3 starts per receipt.
//! 4. `Not Now` is final for the offered types of that receipt; an uncompleted click leaves one retry.

use crate::shell::settings::{NextTakeoverOfferState, TakeoverReceiptState};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(super) const MAX_PROBE_STARTS: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FileKind {
    Pdf,
    Djvu,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DueTypes {
    pub pdf: bool,
    pub djvu: bool,
}

impl DueTypes {
    pub(super) fn any(self) -> bool {
        self.pdf || self.djvu
    }

    pub(super) fn includes(self, kind: FileKind) -> bool {
        match kind {
            FileKind::Pdf => self.pdf,
            FileKind::Djvu => self.djvu,
        }
    }

    pub(crate) fn message_key(self) -> &'static str {
        match (self.pdf, self.djvu) {
            (true, false) => "dialogs.defaultViewer.transferPdf",
            (false, true) => "dialogs.defaultViewer.transferDjvu",
            (true, true) | (false, false) => "dialogs.defaultViewer.transferBoth",
        }
    }
}

/// Live OS default-handler observation for a single OS entry (extension, UTI, or MIME type).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiveHandler {
    /// Confirmed live handler is exact EVB Viewer Next right now.
    Next,
    /// Confirmed live handler is another application (including EVB Viewer itself) or uninstalled Next.
    Other,
    /// Query failed, timed out, returned empty, or tools disagreed. Never offers or writes.
    Unknown,
}

/// Combined strict live-handler result for one file kind (`Pdf` or `Djvu`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KindProbe {
    /// At least one entry of this kind is confirmed exact EVB Viewer Next right now.
    Next,
    /// Every entry of this kind is confirmed not Next.
    Other,
    /// No entry is confirmed Next, and at least one entry was unknown or disagreed.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProbeResult {
    pub pdf: KindProbe,
    pub djvu: KindProbe,
}

impl ProbeResult {
    pub(super) fn unknown_for(requested: DueTypes) -> Self {
        Self {
            pdf: if requested.pdf {
                KindProbe::Unknown
            } else {
                KindProbe::Other
            },
            djvu: if requested.djvu {
                KindProbe::Unknown
            } else {
                KindProbe::Other
            },
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StepOutcome {
    Applied,
    NotCompleted,
}

/// Per-type outcome of acting on the user's "Set as Default" click for a takeover offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KindClick {
    /// This type was not part of the offer and stays untouched.
    Skipped,
    /// Every entry of this type became default or had already changed to another program.
    Settled,
    /// At least one entry did not complete (declined, unknown, disagreement, Settings page, or error).
    NotCompleted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ClickResult {
    pub pdf: KindClick,
    pub djvu: KindClick,
    pub error: Option<String>,
}

impl ClickResult {
    pub(super) fn all_not_completed(due: DueTypes, error: Option<String>) -> Self {
        Self {
            pdf: if due.pdf {
                KindClick::NotCompleted
            } else {
                KindClick::Skipped
            },
            djvu: if due.djvu {
                KindClick::NotCompleted
            } else {
                KindClick::Skipped
            },
            error,
        }
    }
}

fn kind_open(entry: Option<&TakeoverReceiptState>, kind: FileKind) -> bool {
    let Some(entry) = entry else {
        return true;
    };
    let (done, retried) = match kind {
        FileKind::Pdf => (entry.pdf_done, entry.pdf_retried),
        FileKind::Djvu => (entry.djvu_done, entry.djvu_retried),
    };
    !done && (entry.checks < MAX_PROBE_STARTS || retried)
}

pub(super) fn is_receipt_done(state: &NextTakeoverOfferState, id: &str) -> bool {
    if state.done.iter().any(|seen| seen == id) {
        return true;
    }
    state.receipts.get(id).is_some_and(|entry| {
        !kind_open(Some(entry), FileKind::Pdf) && !kind_open(Some(entry), FileKind::Djvu)
    })
}

fn finish_if_settled(state: &mut NextTakeoverOfferState, id: &str) {
    let settled = state.receipts.get(id).is_some_and(|entry| {
        (entry.pdf_done && entry.djvu_done)
            || (!kind_open(Some(entry), FileKind::Pdf) && !kind_open(Some(entry), FileKind::Djvu))
    });
    if settled {
        state.receipts.remove(id);
        if !state.done.iter().any(|seen| seen == id) {
            state.done.push(id.to_owned());
        }
    }
}

/// Returns placed takeover receipt IDs in `<profile>/native-migration/next-<id>.json`
/// that still have at least one open file type.
pub(super) fn unhandled_placed_receipts(
    profile: &Path,
    state: &NextTakeoverOfferState,
) -> Vec<String> {
    let dir = profile.join("native-migration");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(stem) = name
            .strip_prefix("next-")
            .and_then(|rest| rest.strip_suffix(".json"))
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if is_receipt_done(state, stem) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if json.get("schema").and_then(Value::as_u64) == Some(1)
            && json.get("placed").and_then(Value::as_bool) == Some(true)
            && json.get("id").and_then(Value::as_str) == Some(stem)
        {
            ids.push(stem.to_owned());
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

pub(super) fn open_types_for_receipts(
    state: &NextTakeoverOfferState,
    receipts: &[String],
) -> DueTypes {
    let mut open = DueTypes::default();
    for id in receipts {
        if state.done.iter().any(|seen| seen == id) {
            continue;
        }
        let entry = state.receipts.get(id);
        if kind_open(entry, FileKind::Pdf) {
            open.pdf = true;
        }
        if kind_open(entry, FileKind::Djvu) {
            open.djvu = true;
        }
    }
    open
}

/// Runs the takeover probe only when at least one placed receipt still has an open file type.
/// Returns `None` without calling `probe_live` when no unhandled receipt exists.
pub(super) fn run_takeover_check(
    profile: &Path,
    state: &NextTakeoverOfferState,
    probe_live: impl FnOnce(DueTypes) -> Option<ProbeResult>,
) -> Option<(Vec<String>, ProbeResult)> {
    let receipts = unhandled_placed_receipts(profile, state);
    if receipts.is_empty() {
        return None;
    }
    let requested = open_types_for_receipts(state, &receipts);
    if !requested.any() {
        return None;
    }
    let result = probe_live(requested).unwrap_or_else(|| ProbeResult::unknown_for(requested));
    Some((receipts, result))
}

/// Probes only the requested file kinds using one strict per-entry resolver.
pub(super) fn probe_entries(
    entries: &[(&'static str, FileKind)],
    requested: DueTypes,
    probe: impl Fn(&str) -> LiveHandler,
) -> ProbeResult {
    let probe_kind = |kind: FileKind| {
        if !requested.includes(kind) {
            return KindProbe::Other;
        }
        let mut saw_any = false;
        let mut saw_unknown = false;
        for &(target, entry_kind) in entries {
            if entry_kind != kind {
                continue;
            }
            saw_any = true;
            match probe(target) {
                LiveHandler::Next => return KindProbe::Next,
                LiveHandler::Unknown => saw_unknown = true,
                LiveHandler::Other => {}
            }
        }
        if !saw_any || saw_unknown {
            KindProbe::Unknown
        } else {
            KindProbe::Other
        }
    };
    ProbeResult {
        pdf: probe_kind(FileKind::Pdf),
        djvu: probe_kind(FileKind::Djvu),
    }
}

/// Extracts takeover receipt IDs from `Notice::Complete` `.advised` marker paths
/// (`<profile>/native-migration/next-<id>.advised`).
pub(super) fn advice_receipt_ids(marks: &[PathBuf]) -> Vec<String> {
    let mut ids = Vec::new();
    for path in marks {
        let Some(id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("next-")?.strip_suffix(".advised"))
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if !ids.iter().any(|seen| seen == id) {
            ids.push(id.to_owned());
        }
    }
    ids
}

/// Applies one start's strict live-handler probe to `state` and returns the due types to offer.
/// - `Other` settles that type immediately.
/// - `Unknown` writes nothing and leaves that type open for later starts (at most 3 starts).
/// - `Next` marks that type due for the explicit offer toast.
pub(super) fn record_probe_result(
    state: &mut NextTakeoverOfferState,
    receipts: &[String],
    probe: ProbeResult,
) -> (DueTypes, bool) {
    let mut due = DueTypes::default();
    let mut changed = false;
    for id in receipts {
        if state.done.iter().any(|seen| seen == id) {
            continue;
        }
        let before = state.receipts.get(id).cloned();
        let entry = state.receipts.entry(id.clone()).or_default();
        entry.checks = entry.checks.saturating_add(1);
        for (done, retried, result, due_slot) in [
            (
                &mut entry.pdf_done,
                &mut entry.pdf_retried,
                probe.pdf,
                &mut due.pdf,
            ),
            (
                &mut entry.djvu_done,
                &mut entry.djvu_retried,
                probe.djvu,
                &mut due.djvu,
            ),
        ] {
            if *done {
                continue;
            }
            match result {
                KindProbe::Other => {
                    *done = true;
                    *retried = false;
                }
                KindProbe::Next => {
                    *due_slot = true;
                }
                KindProbe::Unknown => {
                    if entry.checks >= MAX_PROBE_STARTS {
                        *done = true;
                        *retried = false;
                    }
                }
            }
        }
        if before.as_ref() != Some(entry) {
            changed = true;
        }
        let done_before = state.done.len();
        finish_if_settled(state, id);
        if state.done.len() != done_before {
            changed = true;
        }
    }
    (due, changed)
}

/// Records `Not Now` (or `X` dismiss) for only the offered types (`due`): unoffered/unknown
/// types remain open for later starts.
pub(super) fn record_not_now(
    state: &mut NextTakeoverOfferState,
    receipts: &[String],
    due: DueTypes,
) -> bool {
    let mut changed = false;
    for id in receipts {
        if state.done.iter().any(|seen| seen == id) {
            continue;
        }
        let before = state.receipts.get(id).cloned();
        let entry = state.receipts.entry(id.clone()).or_default();
        if due.pdf && !entry.pdf_done {
            entry.pdf_done = true;
            entry.pdf_retried = false;
        }
        if due.djvu && !entry.djvu_done {
            entry.djvu_done = true;
            entry.djvu_retried = false;
        }
        if before.as_ref() != Some(entry) {
            changed = true;
        }
        let done_before = state.done.len();
        finish_if_settled(state, id);
        if state.done.len() != done_before {
            changed = true;
        }
    }
    changed
}

/// Records per-type outcomes of a "Set as Default" click: settled types finish immediately;
/// uncompleted types stay open for one later retry; skipped/unknown types remain untouched.
pub(super) fn record_click_result(
    state: &mut NextTakeoverOfferState,
    receipts: &[String],
    result: &ClickResult,
) -> bool {
    let mut changed = false;
    for id in receipts {
        if state.done.iter().any(|seen| seen == id) {
            continue;
        }
        let before = state.receipts.get(id).cloned();
        let entry = state.receipts.entry(id.clone()).or_default();
        for (done, retried, kind_click) in [
            (&mut entry.pdf_done, &mut entry.pdf_retried, result.pdf),
            (&mut entry.djvu_done, &mut entry.djvu_retried, result.djvu),
        ] {
            if *done {
                continue;
            }
            match kind_click {
                KindClick::Skipped => {}
                KindClick::Settled => {
                    *done = true;
                    *retried = false;
                }
                KindClick::NotCompleted => {
                    if *retried {
                        *done = true;
                        *retried = false;
                    } else {
                        *retried = true;
                    }
                }
            }
        }
        if before.as_ref() != Some(entry) {
            changed = true;
        }
        let done_before = state.done.len();
        finish_if_settled(state, id);
        if state.done.len() != done_before {
            changed = true;
        }
    }
    changed
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn apply_per_entry(
    entries: &[(&'static str, FileKind)],
    due: DueTypes,
    probe: impl Fn(&str) -> LiveHandler,
    mut apply: impl FnMut(&str) -> Result<StepOutcome, String>,
) -> ClickResult {
    let mut error = None;
    let mut aborted = false;
    let mut apply_kind = |kind: FileKind| {
        if !due.includes(kind) {
            return KindClick::Skipped;
        }
        if aborted {
            return KindClick::NotCompleted;
        }
        let mut not_completed = false;
        for &(target, entry_kind) in entries {
            if entry_kind != kind {
                continue;
            }
            match probe(target) {
                LiveHandler::Other => {}
                LiveHandler::Unknown => not_completed = true,
                LiveHandler::Next => match apply(target) {
                    Ok(StepOutcome::Applied) => {}
                    Ok(StepOutcome::NotCompleted) => {
                        not_completed = true;
                        aborted = true;
                        break;
                    }
                    Err(err) => {
                        if error.is_none() {
                            error = Some(err);
                        }
                        not_completed = true;
                        aborted = true;
                        break;
                    }
                },
            }
        }
        if not_completed {
            KindClick::NotCompleted
        } else {
            KindClick::Settled
        }
    };
    let pdf = apply_kind(FileKind::Pdf);
    let djvu = apply_kind(FileKind::Djvu);
    ClickResult { pdf, djvu, error }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ToolQuery {
    Ok(String),
    NotFound,
    Failed,
}

/// Linux live-handler rule: both tools must agree (unless `gio` is absent), neither may fail
/// or time out, and Next's desktop entry must still be installed.
#[cfg(any(target_os = "linux", test))]
pub(super) fn classify_linux_handler(
    xdg: ToolQuery,
    gio: ToolQuery,
    next_desktop_id: &str,
    next_installed: bool,
) -> LiveHandler {
    let ToolQuery::Ok(xdg_raw) = xdg else {
        return LiveHandler::Unknown;
    };
    let xdg_id = xdg_raw.trim();
    if xdg_id.is_empty() {
        return LiveHandler::Unknown;
    }
    match gio {
        ToolQuery::Failed => return LiveHandler::Unknown,
        ToolQuery::Ok(gio_raw) => {
            let gio_id = gio_raw.trim();
            if gio_id.is_empty() || gio_id != xdg_id {
                return LiveHandler::Unknown;
            }
        }
        ToolQuery::NotFound => {}
    }
    if xdg_id == next_desktop_id && next_installed {
        LiveHandler::Next
    } else {
        LiveHandler::Other
    }
}

/// Applies Linux default registration for one MIME type using the single strict resolver for
/// pre-fallback check and completion: tool disagreement is never treated as completed.
#[cfg(any(target_os = "linux", test))]
pub(super) fn apply_linux_entry(
    mime: &str,
    probe: impl Fn(&str) -> LiveHandler,
    mut run_xdg: impl FnMut(&str) -> Result<(), String>,
    mut run_gio: impl FnMut(&str) -> Result<(), String>,
) -> Result<StepOutcome, String> {
    let xdg_err = run_xdg(mime).err();
    match probe(mime) {
        LiveHandler::Other => Ok(StepOutcome::Applied),
        LiveHandler::Unknown => match xdg_err {
            Some(err) => Err(err),
            None => Ok(StepOutcome::NotCompleted),
        },
        LiveHandler::Next => match run_gio(mime) {
            Ok(()) => match probe(mime) {
                LiveHandler::Other => Ok(StepOutcome::Applied),
                LiveHandler::Next | LiveHandler::Unknown => Ok(StepOutcome::NotCompleted),
            },
            Err(gio_err) => Err(xdg_err.unwrap_or(gio_err)),
        },
    }
}

/// Windows live-handler rule: ProgID and executable must both resolve, UserChoice (if present)
/// must agree with ProgID, and the live executable must still be an existing `evb-viewer-next.exe`.
#[cfg(any(windows, test))]
pub(super) fn classify_windows_handler(
    prog_id: Option<&str>,
    user_choice: Option<&str>,
    exe: Option<&str>,
    exe_exists: bool,
    expected_next_prog_id: &str,
) -> LiveHandler {
    let (Some(prog_id), Some(exe)) = (prog_id, exe) else {
        return LiveHandler::Unknown;
    };
    if let Some(choice) = user_choice
        && !choice.eq_ignore_ascii_case(prog_id)
    {
        return LiveHandler::Unknown;
    }
    let is_next_exe = exe
        .rsplit(['\\', '/'])
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("evb-viewer-next.exe"));
    if prog_id.eq_ignore_ascii_case(expected_next_prog_id) && is_next_exe && exe_exists {
        LiveHandler::Next
    } else {
        LiveHandler::Other
    }
}

#[cfg(any(windows, test))]
pub(super) fn apply_settings_page(
    entries: &[(&'static str, FileKind)],
    due: DueTypes,
    probe: impl Fn(&str) -> LiveHandler,
    open_settings: impl FnOnce() -> Result<(), String>,
) -> ClickResult {
    let live = probe_entries(entries, due, probe);
    let kind_click = |kind: FileKind, probe_val: KindProbe| {
        if !due.includes(kind) {
            KindClick::Skipped
        } else if probe_val == KindProbe::Other {
            KindClick::Settled
        } else {
            KindClick::NotCompleted
        }
    };
    let pdf = kind_click(FileKind::Pdf, live.pdf);
    let djvu = kind_click(FileKind::Djvu, live.djvu);
    let any_live_next =
        (due.pdf && live.pdf == KindProbe::Next) || (due.djvu && live.djvu == KindProbe::Next);
    let error = if any_live_next {
        open_settings().err()
    } else {
        None
    };
    ClickResult { pdf, djvu, error }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn write_receipt(profile: &Path, id: &str, placed: bool) {
        let dir = profile.join("native-migration");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("next-{id}.json")),
            format!(r#"{{"schema":1,"id":"{id}","movedAt":1,"placed":{placed}}}"#),
        )
        .unwrap();
    }

    #[test]
    fn no_receipt_starts_no_process() {
        let dir = tempfile::tempdir().unwrap();
        let state = NextTakeoverOfferState::default();
        let probes = Cell::new(0usize);
        assert!(
            run_takeover_check(dir.path(), &state, |_| {
                probes.set(probes.get() + 1);
                Some(ProbeResult {
                    pdf: KindProbe::Next,
                    djvu: KindProbe::Next,
                })
            })
            .is_none()
        );
        assert_eq!(probes.get(), 0);

        // An unplaced receipt also starts no process.
        write_receipt(dir.path(), "draft", false);
        assert!(
            run_takeover_check(dir.path(), &state, |_| {
                probes.set(probes.get() + 1);
                Some(ProbeResult {
                    pdf: KindProbe::Next,
                    djvu: KindProbe::Other,
                })
            })
            .is_none()
        );
        assert_eq!(probes.get(), 0);
    }

    #[test]
    fn handler_is_next_other_or_unknown() {
        const LINUX: &[(&str, FileKind)] = &[
            ("application/pdf", FileKind::Pdf),
            ("image/vnd.djvu", FileKind::Djvu),
            ("image/vnd.djvu+multipage", FileKind::Djvu),
        ];
        // Live Next -> offers for matching types only.
        let both = DueTypes {
            pdf: true,
            djvu: true,
        };
        let probed = probe_entries(LINUX, both, |mime| match mime {
            "application/pdf" => LiveHandler::Next,
            _ => LiveHandler::Other,
        });
        assert_eq!(
            probed,
            ProbeResult {
                pdf: KindProbe::Next,
                djvu: KindProbe::Other,
            }
        );
        assert_eq!(
            DueTypes {
                pdf: true,
                djvu: false,
            }
            .message_key(),
            "dialogs.defaultViewer.transferPdf"
        );

        // Another program or removed Next -> no offer.
        assert_eq!(
            classify_linux_handler(
                ToolQuery::Ok("evince.desktop".into()),
                ToolQuery::Ok("evince.desktop".into()),
                "evb-viewer-next.desktop",
                true,
            ),
            LiveHandler::Other
        );
        assert_eq!(
            classify_linux_handler(
                ToolQuery::Ok("evb-viewer-next.desktop".into()),
                ToolQuery::Ok("evb-viewer-next.desktop".into()),
                "evb-viewer-next.desktop",
                false,
            ),
            LiveHandler::Other
        );
        assert_eq!(
            classify_linux_handler(
                ToolQuery::Ok("evb-viewer-next.desktop".into()),
                ToolQuery::NotFound,
                "evb-viewer-next.desktop",
                true,
            ),
            LiveHandler::Next
        );
        assert_eq!(
            classify_windows_handler(
                Some("EVBViewerNext.pdf"),
                Some("EVBViewerNext.pdf"),
                Some(r"C:\Apps\evb-viewer-next.exe"),
                true,
                "EVBViewerNext.pdf",
            ),
            LiveHandler::Next
        );
        assert_eq!(
            classify_windows_handler(
                Some("EVBViewerNext.pdf"),
                Some("EVBViewerNext.pdf"),
                Some(r"C:\Apps\evb-viewer-next.exe"),
                false,
                "EVBViewerNext.pdf",
            ),
            LiveHandler::Other
        );

        // Error, timeout, or disagreeing tools -> Unknown -> no offer.
        assert_eq!(
            classify_linux_handler(
                ToolQuery::Ok("evb-viewer-next.desktop".into()),
                ToolQuery::Ok("evince.desktop".into()),
                "evb-viewer-next.desktop",
                true,
            ),
            LiveHandler::Unknown
        );
        assert_eq!(
            classify_linux_handler(
                ToolQuery::Ok("evb-viewer-next.desktop".into()),
                ToolQuery::Failed,
                "evb-viewer-next.desktop",
                true,
            ),
            LiveHandler::Unknown
        );
        assert_eq!(
            classify_linux_handler(
                ToolQuery::Failed,
                ToolQuery::Ok("evb-viewer-next.desktop".into()),
                "evb-viewer-next.desktop",
                true,
            ),
            LiveHandler::Unknown
        );
        assert_eq!(
            classify_windows_handler(
                Some("EVBViewerNext.pdf"),
                Some("AcroExch.Document"),
                Some(r"C:\Apps\evb-viewer-next.exe"),
                true,
                "EVBViewerNext.pdf",
            ),
            LiveHandler::Unknown
        );
        let both = DueTypes {
            pdf: true,
            djvu: true,
        };
        assert_eq!(
            probe_entries(LINUX, both, |_| LiveHandler::Unknown),
            ProbeResult {
                pdf: KindProbe::Unknown,
                djvu: KindProbe::Unknown,
            }
        );
        assert_eq!(
            probe_entries(LINUX, both, |_| LiveHandler::Other),
            ProbeResult {
                pdf: KindProbe::Other,
                djvu: KindProbe::Other,
            }
        );
    }

    #[test]
    fn handler_changes_between_offer_and_click_does_nothing_and_says_nothing() {
        const MAC: &[(&str, FileKind)] = &[
            ("com.adobe.pdf", FileKind::Pdf),
            ("com.lizardtech.djvu", FileKind::Djvu),
        ];
        let mut applied = Vec::new();
        let outcome = apply_per_entry(
            MAC,
            DueTypes {
                pdf: true,
                djvu: true,
            },
            |uti| match uti {
                "com.adobe.pdf" => LiveHandler::Other,
                _ => LiveHandler::Next,
            },
            |uti| {
                applied.push(uti.to_owned());
                Ok(StepOutcome::Applied)
            },
        );
        assert_eq!(
            outcome,
            ClickResult {
                pdf: KindClick::Settled,
                djvu: KindClick::Settled,
                error: None,
            }
        );
        assert_eq!(applied, vec!["com.lizardtech.djvu"]);

        // Windows: if all due types changed to another program before click, do not open Settings.
        const WIN: &[(&str, FileKind)] = &[
            (".pdf", FileKind::Pdf),
            (".djvu", FileKind::Djvu),
            (".djv", FileKind::Djvu),
        ];
        let opened = Cell::new(false);
        let win_outcome = apply_settings_page(
            WIN,
            DueTypes {
                pdf: true,
                djvu: false,
            },
            |_| LiveHandler::Other,
            || {
                opened.set(true);
                Ok(())
            },
        );
        assert_eq!(
            win_outcome,
            ClickResult {
                pdf: KindClick::Settled,
                djvu: KindClick::Skipped,
                error: None,
            }
        );
        assert!(!opened.get());

        // Windows: .djv left with Next while .pdf and .djvu are Stable keeps DjVu open.
        let win_partial = probe_entries(
            WIN,
            DueTypes {
                pdf: true,
                djvu: true,
            },
            |ext| match ext {
                ".djv" => LiveHandler::Next,
                _ => LiveHandler::Other,
            },
        );
        assert_eq!(
            win_partial,
            ProbeResult {
                pdf: KindProbe::Other,
                djvu: KindProbe::Next,
            }
        );

        // Linux: if handler changes between xdg-mime and gio fallback, gio fallback must not run.
        let gio_called = Cell::new(false);
        let linux_step = apply_linux_entry(
            "application/pdf",
            |_| LiveHandler::Other,
            |_| Ok(()),
            |_| {
                gio_called.set(true);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(linux_step, StepOutcome::Applied);
        assert!(!gio_called.get());

        // Linux: disagreement between xdg-mime and gio after xdg-mime default is NOT completion.
        let linux_disagree = apply_linux_entry(
            "application/pdf",
            |_| LiveHandler::Unknown,
            |_| Ok(()),
            |_| {
                gio_called.set(true);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(linux_disagree, StepOutcome::NotCompleted);
        assert!(!gio_called.get());
    }

    #[test]
    fn unknown_retries_up_to_three_starts_and_types_settle_independently() {
        let dir = tempfile::tempdir().unwrap();
        write_receipt(dir.path(), "r1", true);
        let mut state = NextTakeoverOfferState::default();

        // Start 1: PDF is Next, DjVu is Unknown -> offers PDF only; DjVu stays open.
        let (receipts, probe1) = run_takeover_check(dir.path(), &state, |req| {
            assert_eq!(
                req,
                DueTypes {
                    pdf: true,
                    djvu: true,
                }
            );
            Some(ProbeResult {
                pdf: KindProbe::Next,
                djvu: KindProbe::Unknown,
            })
        })
        .unwrap();
        let (due1, _) = record_probe_result(&mut state, &receipts, probe1);
        assert_eq!(
            due1,
            DueTypes {
                pdf: true,
                djvu: false,
            }
        );
        // Answering Not Now on PDF settles PDF only, never the unknown DjVu.
        assert!(record_not_now(&mut state, &receipts, due1));
        assert!(!is_receipt_done(&state, "r1"));

        // Start 2: only DjVu is probed; still Unknown -> still open, no offer.
        let (receipts, probe2) = run_takeover_check(dir.path(), &state, |req| {
            assert_eq!(
                req,
                DueTypes {
                    pdf: false,
                    djvu: true,
                }
            );
            Some(ProbeResult {
                pdf: KindProbe::Other,
                djvu: KindProbe::Unknown,
            })
        })
        .unwrap();
        let (due2, _) = record_probe_result(&mut state, &receipts, probe2);
        assert!(!due2.any());
        assert!(!is_receipt_done(&state, "r1"));

        // Start 3: DjVu still Unknown -> 3rd start settles the receipt so checks stop.
        let (receipts, probe3) = run_takeover_check(dir.path(), &state, |req| {
            assert_eq!(
                req,
                DueTypes {
                    pdf: false,
                    djvu: true,
                }
            );
            Some(ProbeResult {
                pdf: KindProbe::Other,
                djvu: KindProbe::Unknown,
            })
        })
        .unwrap();
        let (due3, _) = record_probe_result(&mut state, &receipts, probe3);
        assert!(!due3.any());
        assert!(is_receipt_done(&state, "r1"));

        // Start 4: settled receipt starts no probe.
        assert!(run_takeover_check(dir.path(), &state, |_| panic!("must not probe")).is_none());
    }

    #[test]
    fn refused_confirmation_keeps_offer_for_one_later_start() {
        let dir = tempfile::tempdir().unwrap();
        write_receipt(dir.path(), "r1", true);
        let mut state = NextTakeoverOfferState::default();

        // Start 1: handler is Next, user clicks Set as Default, then cancels macOS confirmation.
        let (receipts, probe) = run_takeover_check(dir.path(), &state, |_| {
            Some(ProbeResult {
                pdf: KindProbe::Next,
                djvu: KindProbe::Next,
            })
        })
        .unwrap();
        let (due, _) = record_probe_result(&mut state, &receipts, probe);
        const MAC: &[(&str, FileKind)] = &[
            ("com.adobe.pdf", FileKind::Pdf),
            ("com.lizardtech.djvu", FileKind::Djvu),
        ];
        let calls = Cell::new(0usize);
        let outcome = apply_per_entry(
            MAC,
            due,
            |_| LiveHandler::Next,
            |_| {
                calls.set(calls.get() + 1);
                Ok(StepOutcome::NotCompleted)
            },
        );
        assert_eq!(
            outcome,
            ClickResult {
                pdf: KindClick::NotCompleted,
                djvu: KindClick::NotCompleted,
                error: None,
            }
        );
        assert_eq!(
            calls.get(),
            1,
            "cancel stops before asking for the second type"
        );
        assert!(record_click_result(&mut state, &receipts, &outcome));

        // Start 2: receipt is still unhandled, so the offer may come once more.
        assert_eq!(unhandled_placed_receipts(dir.path(), &state), vec!["r1"]);

        // Second refusal settles the receipt so it does not repeat forever.
        assert!(record_click_result(&mut state, &receipts, &outcome));
        assert!(unhandled_placed_receipts(dir.path(), &state).is_empty());
    }

    #[test]
    fn second_receipt_asks_again_after_not_now() {
        let dir = tempfile::tempdir().unwrap();
        write_receipt(dir.path(), "first", true);
        let mut state = NextTakeoverOfferState::default();

        let first = unhandled_placed_receipts(dir.path(), &state);
        assert_eq!(first, vec!["first"]);
        // Not Now is final for the offered types of the first takeover receipt.
        assert!(record_not_now(
            &mut state,
            &first,
            DueTypes {
                pdf: true,
                djvu: true,
            }
        ));
        assert!(unhandled_placed_receipts(dir.path(), &state).is_empty());

        // A later takeover creates a second receipt, which may ask again.
        write_receipt(dir.path(), "second", true);
        assert_eq!(
            unhandled_placed_receipts(dir.path(), &state),
            vec!["second"]
        );
    }
}
