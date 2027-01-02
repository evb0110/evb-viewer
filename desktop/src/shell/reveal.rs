//! Show a document or exported file in the host file manager (W44).
//!
//! Validates the path off the window thread (via `jobs::files::run`) before handing it to GPUI's
//! platform `reveal_path` (Finder `activateFileViewerSelectingURLs`, Explorer
//! `SHOpenFolderAndSelectItems`, Linux FileManager1 / portal) so empty, relative, or missing paths
//! fail cleanly instead of opening an arbitrary directory, and sleeping disks or silent network
//! shares never stall the UI.
use crate::{jobs::files, shell::settings::Settings, workspace::session};
use gpui::{App, AsyncApp, BackgroundExecutor};
use serde_json::json;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevealError {
    Empty,
    Relative,
    Missing,
}

fn quick_error(path: &Path) -> Option<RevealError> {
    if path.as_os_str().is_empty() {
        Some(RevealError::Empty)
    } else if !path.is_absolute() {
        Some(RevealError::Relative)
    } else {
        None
    }
}

fn validate_target(path: &Path, dir_only: bool) -> Result<PathBuf, RevealError> {
    if let Some(error) = quick_error(path) {
        return Err(error);
    }
    let present = if dir_only {
        path.is_dir()
    } else {
        path.exists()
    };
    if !present {
        return Err(RevealError::Missing);
    }
    Ok(crate::store::fsio::resolve_destination(path).unwrap_or_else(|_| path.to_path_buf()))
}

fn probe_path(
    path: &Path,
    dir_only: bool,
    executor: &BackgroundExecutor,
) -> Result<files::Answer<Result<PathBuf, RevealError>>, RevealError> {
    if let Some(error) = quick_error(path) {
        return Err(error);
    }
    let owned = path.to_path_buf();
    Ok(files::run(owned.clone(), executor, move || {
        validate_target(&owned, dir_only)
    }))
}

fn finish_open(path: &Path, result: Result<PathBuf, RevealError>, cx: &mut App) {
    match result {
        Ok(valid) => {
            #[cfg(not(test))]
            cx.open_with_system(&valid);
            #[cfg(test)]
            let _ = (&valid, cx);
        }
        Err(error) => {
            crate::app_log::warn(&format!(
                "cannot open saved file {}: {error:?}",
                path.display()
            ));
            if !cx.has_global::<session::Session>() {
                return;
            }
            let label = cx
                .global::<Settings>()
                .active
                .strings
                .text("errors.file.open");
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            let detail = format!("{}: {error:?}", path.display());
            unavailable_notice(format!("{label}: {name}"), Some(detail), cx);
        }
    }
}

/// Opens a saved file in its default application when it is a valid on-disk file.
pub fn open_saved_file(path: &Path, cx: &mut App) {
    match probe_path(path, false, cx.background_executor()) {
        Err(error) => finish_open(path, Err(error), cx),
        Ok(answer) => {
            let owned = path.to_path_buf();
            cx.spawn(async move |cx| {
                let result = answer.await;
                cx.update(|cx| finish_open(&owned, result, cx));
            })
            .detach();
        }
    }
}

/// Opens an existing directory in the OS file manager, doing nothing if the path is not a directory.
pub(crate) fn open_existing_folder(path: &Path, cx: &mut App) {
    let Ok(answer) = probe_path(path, true, cx.background_executor()) else {
        return;
    };
    let owned = path.to_path_buf();
    cx.spawn(async move |cx| {
        if let Ok(valid) = answer.await {
            cx.update(|cx| finish_open(&owned, Ok(valid), cx));
        }
    })
    .detach();
}

fn finish_reveal(
    path: &Path,
    result: Result<PathBuf, RevealError>,
    cx: &mut App,
) -> Result<(), RevealError> {
    let has_session = cx.has_global::<session::Session>();
    match result {
        Ok(valid) => {
            if has_session {
                session::log(
                    json!({"event": "reveal-in-folder", "ok": true, "path": valid.to_string_lossy()}),
                    cx,
                );
            }
            #[cfg(not(test))]
            cx.reveal_path(&valid);
            #[cfg(test)]
            let _ = (&valid, cx);
            Ok(())
        }
        Err(error) => {
            crate::app_log::warn(&format!("cannot reveal path {}: {error:?}", path.display()));
            if has_session {
                session::log(
                    json!({
                        "event": "reveal-in-folder",
                        "ok": false,
                        "reason": format!("{error:?}"),
                    }),
                    cx,
                );
                let text = cx
                    .global::<Settings>()
                    .active
                    .strings
                    .text("errors.workspace.revealInFolderFailed")
                    .to_owned();
                let detail = format!("{}: {error:?}", path.display());
                unavailable_notice(text, Some(detail), cx);
            }
            Err(error)
        }
    }
}

/// Reveals `path` in the OS file manager when it is a valid on-disk file, or tells the reader it
/// could not, awaiting validation off the window thread inside an existing task.
pub(crate) async fn reveal_in_folder_async(
    path: &Path,
    cx: &mut AsyncApp,
) -> Result<(), RevealError> {
    let result = match probe_path(path, false, cx.background_executor()) {
        Err(error) => Err(error),
        Ok(answer) => answer.await,
    };
    cx.update(|cx| finish_reveal(path, result, cx))
}

/// Reveals `path` in the OS file manager when it is a valid on-disk file, or tells the reader it
/// could not.
pub fn reveal_in_folder(path: &Path, cx: &mut App) {
    match probe_path(path, false, cx.background_executor()) {
        Err(error) => {
            let _ = finish_reveal(path, Err(error), cx);
        }
        Ok(answer) => {
            let owned = path.to_path_buf();
            cx.spawn(async move |cx| {
                let result = answer.await;
                let _ = cx.update(|cx| finish_reveal(&owned, result, cx));
            })
            .detach();
        }
    }
}

fn unavailable_notice(text: String, detail: Option<String>, cx: &mut App) {
    // The action may run inside the window that shows the notice.
    cx.defer(|cx| session::add_error_notice(text, detail, cx));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_rejects_empty_relative_and_missing_paths() {
        assert_eq!(
            validate_target(Path::new(""), false),
            Err(RevealError::Empty)
        );
        assert_eq!(
            validate_target(Path::new("relative/book.pdf"), false),
            Err(RevealError::Relative)
        );
        let dir = crate::store::testing::scratch("reveal-missing");
        let missing = dir.join("does-not-exist.pdf");
        assert_eq!(validate_target(&missing, false), Err(RevealError::Missing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn validate_accepts_existing_absolute_file(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let dir = crate::store::testing::scratch("reveal-valid");
        let file = dir.join("sample.pdf");
        let missing = dir.join("absent.pdf");
        let delayed = dir.join("created-after-queue.pdf");
        std::fs::write(&file, b"%PDF-1.4\n").unwrap();
        let resolved = validate_target(&file, false).expect("existing absolute file must validate");
        assert!(resolved.is_absolute());
        assert!(!resolved.to_string_lossy().starts_with(r"\\?\"));
        assert!(resolved.exists());
        assert_eq!(validate_target(&file, true), Err(RevealError::Missing));
        assert!(validate_target(&dir, true).is_ok());

        let mut lanes = files::testing::Guard::new(2, std::time::Duration::from_secs(60));
        lanes.hold(dir.join("blocker.pdf"));
        let outcome = std::rc::Rc::new(std::cell::Cell::new(None));
        let slot = outcome.clone();
        let delayed_in_task = delayed.clone();
        cx.spawn(async move |mut cx| {
            let ok = reveal_in_folder_async(&file, &mut cx).await;
            let absent = reveal_in_folder_async(&missing, &mut cx).await;
            let created = reveal_in_folder_async(&delayed_in_task, &mut cx).await;
            slot.set(Some((ok, absent, created)));
        })
        .detach();
        cx.run_until_parked();
        // While the folder lane is held, validation stays queued off the window thread.
        assert_eq!(lanes.waiting_count(), 1);
        std::fs::write(&delayed, b"%PDF-1.4\n").unwrap();
        lanes.release();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while outcome.get().is_none() {
            assert!(std::time::Instant::now() < deadline, "reveal task settled");
            cx.run_until_parked();
            std::thread::yield_now();
        }
        assert_eq!(
            outcome.get(),
            Some((Ok(()), Err(RevealError::Missing), Ok(())))
        );
        drop(lanes);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
