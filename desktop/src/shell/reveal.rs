//! Show a document or exported file in the host file manager (W44).
//!
//! Validates the path before handing it to GPUI's platform `reveal_path`
//! (Finder `activateFileViewerSelectingURLs`, Explorer `SHOpenFolderAndSelectItems`,
//! Linux FileManager1 / portal) so empty, relative, or missing paths fail cleanly
//! instead of opening an arbitrary directory.
use crate::{shell::settings::Settings, workspace::session};
use gpui::App;
use serde_json::json;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevealError {
    Empty,
    Relative,
    Missing,
}

/// Validates that `path` names an existing absolute file or directory on disk. The result has the
/// plain spelling: Explorer refuses the `\\?\` one that `canonicalize` gives on Windows.
pub fn validate(path: &Path) -> Result<PathBuf, RevealError> {
    if path.as_os_str().is_empty() {
        return Err(RevealError::Empty);
    }
    if !path.is_absolute() {
        return Err(RevealError::Relative);
    }
    if !path.exists() {
        return Err(RevealError::Missing);
    }
    Ok(crate::store::fsio::resolve_destination(path).unwrap_or_else(|_| path.to_path_buf()))
}

/// Opens a saved file in its default application when it is a valid on-disk file.
pub fn open_saved_file(path: &Path, cx: &mut App) -> Result<(), RevealError> {
    let valid = validate(path).inspect_err(|error| {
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
    })?;
    #[cfg(not(test))]
    cx.open_with_system(&valid);
    #[cfg(test)]
    let _ = (&valid, cx);
    Ok(())
}

/// Reveals `path` in the OS file manager when it is a valid on-disk file, or tells the reader it could not.
pub fn reveal_in_folder(path: &Path, cx: &mut App) -> Result<(), RevealError> {
    reveal_checked(path, validate(path), cx)
}

/// A recovered export may be on a drive that has stopped answering since startup.
pub(crate) fn reveal_when_ready(path: PathBuf, cx: &mut App) {
    let check = crate::jobs::files::run(path.clone(), cx.background_executor(), move || {
        let valid = validate(&path);
        (path, valid)
    });
    cx.spawn(async move |cx| {
        let (path, valid) = check.await;
        let _ = cx.update(|cx| reveal_checked(&path, valid, cx));
    })
    .detach();
}

fn reveal_checked(
    path: &Path,
    valid: Result<PathBuf, RevealError>,
    cx: &mut App,
) -> Result<(), RevealError> {
    let has_session = cx.has_global::<session::Session>();
    match valid {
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

fn unavailable_notice(text: String, detail: Option<String>, cx: &mut App) {
    // The action may run inside the window that shows the notice.
    cx.defer(|cx| session::add_error_notice(text, detail, cx));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_rejects_empty_relative_and_missing_paths() {
        assert_eq!(validate(Path::new("")), Err(RevealError::Empty));
        assert_eq!(
            validate(Path::new("relative/book.pdf")),
            Err(RevealError::Relative)
        );
        let dir = crate::store::testing::scratch("reveal-missing");
        let missing = dir.join("does-not-exist.pdf");
        assert_eq!(validate(&missing), Err(RevealError::Missing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_accepts_existing_absolute_file() {
        let dir = crate::store::testing::scratch("reveal-valid");
        let file = dir.join("sample.pdf");
        std::fs::write(&file, b"%PDF-1.4\n").unwrap();
        let resolved = validate(&file).expect("existing absolute file must validate");
        assert!(resolved.is_absolute());
        assert!(!resolved.to_string_lossy().starts_with(r"\\?\"));
        assert!(resolved.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn reveal_in_folder_returns_ok_for_existing_file_and_err_for_missing(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = crate::store::testing::scratch("reveal-gpui");
        let file = dir.join("ok.pdf");
        std::fs::write(&file, b"%PDF-1.4\n").unwrap();
        let missing = dir.join("absent.pdf");
        cx.update(|cx| {
            assert_eq!(reveal_in_folder(&file, cx), Ok(()));
            assert_eq!(reveal_in_folder(&missing, cx), Err(RevealError::Missing));
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
