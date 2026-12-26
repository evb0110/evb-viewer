//! Pure policy for offering to take back PDF and DjVu defaults still held by EVB Viewer Next.
//!
//! No silent writes, no remembered history, and no ProgID redirects:
//! 1. Does nothing unless a placed takeover receipt (`profile/native-migration/next-<id>.json`) exists.
//! 2. Offers only when the live OS handler right now is exact EVB Viewer Next.
//! 3. Rechecks live handlers directly before acting (including before Linux's `gio` fallback).
//! 4. `Not Now` is final for that receipt; an uncompleted or refused click leaves one later retry.

use crate::shell::settings::NextTakeoverOfferState;
use serde_json::Value;
use std::{fs, path::Path};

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

    fn mark(&mut self, kind: FileKind) {
        match kind {
            FileKind::Pdf => self.pdf = true,
            FileKind::Djvu => self.djvu = true,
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

/// Live OS default-handler observation for a single file type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiveHandler {
    /// Confirmed live handler is exact EVB Viewer Next right now.
    Next,
    /// Confirmed live handler is another application (including EVB Viewer itself) or uninstalled Next.
    Other,
    /// Query failed, timed out, returned empty, or tools disagreed. Never offers or writes.
    Unknown,
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StepOutcome {
    Applied,
    NotCompleted,
}

/// Outcome of acting on the user's "Set as Default" click for a takeover offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ClickOutcome {
    /// Every due entry either became default or had already changed to another program.
    Settled,
    /// At least one due entry did not go through (declined confirmation, unknown handler, or Settings page).
    NotCompleted,
    /// The OS registration call returned an error. The offer is still not used up.
    Failed(String),
}

/// Returns placed takeover receipt IDs in `<profile>/native-migration/next-<id>.json`
/// that have not yet been settled in `done`.
pub(super) fn unhandled_placed_receipts(profile: &Path, done: &[String]) -> Vec<String> {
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
        if done.iter().any(|seen| seen == stem) {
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

/// Runs the takeover probe only when at least one placed receipt is still unhandled.
/// Returns `None` without calling `probe_live` when no unhandled receipt exists.
pub(super) fn run_takeover_check(
    profile: &Path,
    done: &[String],
    probe_live: impl FnOnce() -> Option<DueTypes>,
) -> Option<(Vec<String>, Option<DueTypes>)> {
    let receipts = unhandled_placed_receipts(profile, done);
    if receipts.is_empty() {
        return None;
    }
    Some((receipts, probe_live()))
}

pub(super) fn probe_due_entries(
    entries: &[(&'static str, FileKind)],
    probe: impl Fn(&str) -> LiveHandler,
) -> DueTypes {
    let mut due = DueTypes::default();
    for &(target, kind) in entries {
        if probe(target) == LiveHandler::Next {
            due.mark(kind);
        }
    }
    due
}

/// Marks `receipts` final so they will not prompt again (a newer receipt ID may still ask).
pub(super) fn mark_done(state: &mut NextTakeoverOfferState, receipts: &[String]) -> bool {
    let mut changed = false;
    for id in receipts {
        if !state.done.iter().any(|seen| seen == id) {
            state.done.push(id.clone());
            changed = true;
        }
        let before = state.retried.len();
        state.retried.retain(|seen| seen != id);
        if state.retried.len() != before {
            changed = true;
        }
    }
    changed
}

/// Records an uncompleted click: first failure/refusal keeps the receipt open for one later
/// start; a second failure/refusal settles it so the app does not nag indefinitely.
pub(super) fn record_uncompleted(state: &mut NextTakeoverOfferState, receipts: &[String]) -> bool {
    let mut changed = false;
    for id in receipts {
        if state.done.iter().any(|seen| seen == id) {
            continue;
        }
        if let Some(pos) = state.retried.iter().position(|seen| seen == id) {
            state.retried.remove(pos);
            state.done.push(id.clone());
            changed = true;
        } else {
            state.retried.push(id.clone());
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
) -> ClickOutcome {
    let mut not_completed = false;
    for &(target, kind) in entries {
        if !due.includes(kind) {
            continue;
        }
        match probe(target) {
            LiveHandler::Other => {}
            LiveHandler::Unknown => not_completed = true,
            LiveHandler::Next => match apply(target) {
                Ok(StepOutcome::Applied) => {}
                Ok(StepOutcome::NotCompleted) => return ClickOutcome::NotCompleted,
                Err(error) => return ClickOutcome::Failed(error),
            },
        }
    }
    if not_completed {
        ClickOutcome::NotCompleted
    } else {
        ClickOutcome::Settled
    }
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

/// Applies Linux default registration for one MIME type, rechecking the live handler directly
/// before the `gio` fallback command as well.
#[cfg(any(target_os = "linux", test))]
pub(super) fn apply_linux_entry(
    mime: &str,
    probe: impl Fn(&str) -> LiveHandler,
    mut run_xdg: impl FnMut(&str) -> Result<(), String>,
    mut run_gio: impl FnMut(&str) -> Result<(), String>,
    is_now_default: impl Fn(&str) -> bool,
) -> Result<StepOutcome, String> {
    let xdg_err = run_xdg(mime).err();
    if xdg_err.is_none() && is_now_default(mime) {
        return Ok(StepOutcome::Applied);
    }
    match probe(mime) {
        LiveHandler::Other => Ok(StepOutcome::Applied),
        LiveHandler::Unknown => Ok(StepOutcome::NotCompleted),
        LiveHandler::Next => match run_gio(mime) {
            Ok(()) if is_now_default(mime) => Ok(StepOutcome::Applied),
            Ok(()) => Ok(StepOutcome::NotCompleted),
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
) -> ClickOutcome {
    let mut any_next = false;
    let mut any_unknown = false;
    for &(target, kind) in entries {
        if !due.includes(kind) {
            continue;
        }
        match probe(target) {
            LiveHandler::Next => any_next = true,
            LiveHandler::Unknown => any_unknown = true,
            LiveHandler::Other => {}
        }
    }
    if any_next {
        match open_settings() {
            Ok(()) => ClickOutcome::NotCompleted,
            Err(error) => ClickOutcome::Failed(error),
        }
    } else if any_unknown {
        ClickOutcome::NotCompleted
    } else {
        ClickOutcome::Settled
    }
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
        let probes = Cell::new(0usize);
        assert!(
            run_takeover_check(dir.path(), &[], || {
                probes.set(probes.get() + 1);
                Some(DueTypes {
                    pdf: true,
                    djvu: true,
                })
            })
            .is_none()
        );
        assert_eq!(probes.get(), 0);

        // An unplaced receipt also starts no process.
        write_receipt(dir.path(), "draft", false);
        assert!(
            run_takeover_check(dir.path(), &[], || {
                probes.set(probes.get() + 1);
                Some(DueTypes {
                    pdf: true,
                    djvu: false,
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
        let due = probe_due_entries(LINUX, |mime| match mime {
            "application/pdf" => LiveHandler::Next,
            _ => LiveHandler::Other,
        });
        assert_eq!(
            due,
            DueTypes {
                pdf: true,
                djvu: false,
            }
        );
        assert_eq!(due.message_key(), "dialogs.defaultViewer.transferPdf");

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
        assert!(!probe_due_entries(LINUX, |_| LiveHandler::Unknown).any());
        assert!(!probe_due_entries(LINUX, |_| LiveHandler::Other).any());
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
        assert_eq!(outcome, ClickOutcome::Settled);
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
        assert_eq!(win_outcome, ClickOutcome::Settled);
        assert!(!opened.get());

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
            |_| false,
        )
        .unwrap();
        assert_eq!(linux_step, StepOutcome::Applied);
        assert!(!gio_called.get());
    }

    #[test]
    fn refused_confirmation_keeps_offer_for_one_later_start() {
        let dir = tempfile::tempdir().unwrap();
        write_receipt(dir.path(), "r1", true);
        let mut state = NextTakeoverOfferState::default();

        // Start 1: handler is Next, user clicks Set as Default, then cancels macOS confirmation.
        let (receipts, _) = run_takeover_check(dir.path(), &state.done, || {
            Some(DueTypes {
                pdf: true,
                djvu: true,
            })
        })
        .unwrap();
        const MAC: &[(&str, FileKind)] = &[
            ("com.adobe.pdf", FileKind::Pdf),
            ("com.lizardtech.djvu", FileKind::Djvu),
        ];
        let calls = Cell::new(0usize);
        let outcome = apply_per_entry(
            MAC,
            DueTypes {
                pdf: true,
                djvu: true,
            },
            |_| LiveHandler::Next,
            |_| {
                calls.set(calls.get() + 1);
                Ok(StepOutcome::NotCompleted)
            },
        );
        assert_eq!(outcome, ClickOutcome::NotCompleted);
        assert_eq!(
            calls.get(),
            1,
            "cancel stops before asking for the second type"
        );
        assert!(record_uncompleted(&mut state, &receipts));

        // Start 2: receipt is still unhandled, so the offer may come once more.
        assert_eq!(
            unhandled_placed_receipts(dir.path(), &state.done),
            vec!["r1"]
        );

        // Second refusal settles the receipt so it does not repeat forever.
        assert!(record_uncompleted(&mut state, &receipts));
        assert!(unhandled_placed_receipts(dir.path(), &state.done).is_empty());
    }

    #[test]
    fn second_receipt_asks_again_after_not_now() {
        let dir = tempfile::tempdir().unwrap();
        write_receipt(dir.path(), "first", true);
        let mut state = NextTakeoverOfferState::default();

        let first = unhandled_placed_receipts(dir.path(), &state.done);
        assert_eq!(first, vec!["first"]);
        // Not Now is final for the first takeover receipt.
        assert!(mark_done(&mut state, &first));
        assert!(unhandled_placed_receipts(dir.path(), &state.done).is_empty());

        // A later takeover creates a second receipt, which may ask again.
        write_receipt(dir.path(), "second", true);
        assert_eq!(
            unhandled_placed_receipts(dir.path(), &state.done),
            vec!["second"]
        );
    }
}
