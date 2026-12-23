//! macOS default-app queries, registration via NSWorkspace / UniformTypeIdentifiers,
//! and LaunchServices cleanup of stale EVB Viewer Next.app copies.

use super::{MakeDefaultOutcome, Status, run_command_with_timeout};
use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSBundle, NSError, NSString, NSURL, ns_string};
use objc2_uniform_type_identifiers::UTType;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

/// Next's own bundle identifier (`desktop/scripts/package-plan.mjs`).
/// Never touch Stable's `com.evb.viewer`.
const NEXT_BUNDLE_ID: &str = "com.evb.viewer.next";
const CONTENT_TYPES: &[&str] = &["com.adobe.pdf", "com.lizardtech.djvu"];
const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";
const LSREGISTER_TIMEOUT: Duration = Duration::from_secs(10);
const SET_DEFAULT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const NS_USER_CANCELLED_ERROR: isize = 3072;
const USER_CANCELED_ERR: isize = -128;

#[derive(Clone, Debug, PartialEq, Eq)]
struct MacErrorInfo {
    domain: String,
    code: isize,
    description: String,
    underlying: Vec<MacErrorInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MacSetErrorAction {
    UserCancelled(String),
    Failed(String),
}

fn is_user_cancel_error(err: &MacErrorInfo) -> bool {
    (err.domain == "NSCocoaErrorDomain" && err.code == NS_USER_CANCELLED_ERROR)
        || (err.domain == "NSOSStatusErrorDomain" && err.code == USER_CANCELED_ERR)
        || err.underlying.iter().any(is_user_cancel_error)
}

fn format_mac_error_chain(err: &MacErrorInfo) -> String {
    let mut out = format!("{} ({}): {}", err.domain, err.code, err.description);
    for child in &err.underlying {
        out.push_str(" [underlying: ");
        out.push_str(&format_mac_error_chain(child));
        out.push(']');
    }
    out
}

fn classify_mac_set_error(uti: &str, err: &MacErrorInfo) -> MacSetErrorAction {
    let formatted = format!("{uti}: {}", format_mac_error_chain(err));
    if is_user_cancel_error(err) {
        MacSetErrorAction::UserCancelled(formatted)
    } else {
        MacSetErrorAction::Failed(formatted)
    }
}

fn extract_mac_error(err: &NSError, depth: usize) -> MacErrorInfo {
    let underlying = if depth < 8 {
        err.underlyingErrors()
            .iter()
            .map(|child| extract_mac_error(&child, depth + 1))
            .collect()
    } else {
        Vec::new()
    };
    MacErrorInfo {
        domain: err.domain().to_string(),
        code: err.code(),
        description: err.localizedDescription().to_string(),
        underlying,
    }
}

fn running_next_bundle() -> Option<Retained<NSURL>> {
    let bundle = NSBundle::mainBundle();
    let id = bundle.bundleIdentifier()?;
    if !id.to_string().eq_ignore_ascii_case(NEXT_BUNDLE_ID) {
        return None;
    }
    Some(bundle.bundleURL())
}

fn url_to_path(url: &NSURL) -> Option<PathBuf> {
    url.path().map(|p| PathBuf::from(p.to_string()))
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn handler_url_for_content_type(uti: &str) -> Option<Retained<NSURL>> {
    let ut = UTType::typeWithIdentifier(&NSString::from_str(uti))?;
    NSWorkspace::sharedWorkspace().URLForApplicationToOpenContentType(&ut)
}

fn is_next_handler(handler_url: &NSURL, running_bundle_path: Option<&Path>) -> bool {
    if let Some(bundle) = NSBundle::bundleWithURL(handler_url)
        && let Some(id) = bundle.bundleIdentifier()
        && id.to_string().eq_ignore_ascii_case(NEXT_BUNDLE_ID)
    {
        return true;
    }
    if let (Some(running), Some(handler_path)) = (running_bundle_path, url_to_path(handler_url)) {
        return paths_match(running, &handler_path);
    }
    false
}

pub(super) fn status() -> Status {
    autoreleasepool(|_| {
        let Some(bundle_url) = running_next_bundle() else {
            return Status::Unknown;
        };
        let running_path = url_to_path(&bundle_url);
        for &uti in CONTENT_TYPES {
            let Some(handler_url) = handler_url_for_content_type(uti) else {
                return Status::NotDefault;
            };
            if !is_next_handler(&handler_url, running_path.as_deref()) {
                return Status::NotDefault;
            }
        }
        Status::Default
    })
}

pub(super) fn make_default() -> Result<MakeDefaultOutcome, String> {
    autoreleasepool(|_| {
        let Some(bundle_url) = running_next_bundle() else {
            return Err("EVB Viewer Next is not running from an installed app bundle".to_owned());
        };
        let running_path = url_to_path(&bundle_url);
        let workspace = NSWorkspace::sharedWorkspace();

        for &uti in CONTENT_TYPES {
            if handler_url_for_content_type(uti)
                .as_deref()
                .is_some_and(|url| is_next_handler(url, running_path.as_deref()))
            {
                continue;
            }
            let Some(ut) = UTType::typeWithIdentifier(&NSString::from_str(uti)) else {
                return Err(format!("macOS does not recognize content type {uti}"));
            };
            let (tx, rx) = mpsc::channel::<Result<(), MacErrorInfo>>();
            let tx = Arc::new(Mutex::new(Some(tx)));
            let handler = RcBlock::new(move |error: *mut NSError| {
                // SAFETY: AppKit passes either null or a valid NSError pointer for this callback.
                let outcome = match unsafe { error.as_ref() } {
                    Some(err) => Err(extract_mac_error(err, 0)),
                    None => Ok(()),
                };
                if let Ok(mut guard) = tx.lock()
                    && let Some(sender) = guard.take()
                {
                    let _ = sender.send(outcome);
                }
            });
            // macOS 27 may show a system confirmation sheet per content type; an accepted request
            // completes without error, declining ends cleanly without asking for the next type,
            // and status is re-read when the app becomes active.
            workspace.setDefaultApplicationAtURL_toOpenContentType_completionHandler(
                &bundle_url,
                &ut,
                Some(&handler),
            );
            match rx.recv_timeout(SET_DEFAULT_TIMEOUT) {
                Ok(Ok(())) => {}
                Ok(Err(err_info)) => match classify_mac_set_error(uti, &err_info) {
                    MacSetErrorAction::UserCancelled(msg) => {
                        return Ok(MakeDefaultOutcome::Cancelled(msg));
                    }
                    MacSetErrorAction::Failed(msg) => return Err(msg),
                },
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Ok(MakeDefaultOutcome::Cancelled(format!(
                        "{uti}: timed out after 10 minutes waiting for macOS confirmation"
                    )));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(format!("{uti}: macOS completion handler disconnected"));
                }
            }
        }
        Ok(MakeDefaultOutcome::Done)
    })
}

fn is_in_applications_dir(bundle_path: &Path, home_dir: Option<&Path>) -> bool {
    if bundle_path.extension().and_then(|e| e.to_str()) != Some("app") {
        return false;
    }
    let system_apps = Path::new("/Applications");
    if bundle_path != system_apps && bundle_path.starts_with(system_apps) {
        return true;
    }
    if let Some(home) = home_dir {
        let user_apps = home.join("Applications");
        if bundle_path != user_apps && bundle_path.starts_with(&user_apps) {
            return true;
        }
    }
    false
}

fn other_registered_copies(current_bundle: &Path, registered: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut others = Vec::new();
    for path in registered {
        if paths_match(current_bundle, &path) {
            continue;
        }
        let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if seen.insert(key) {
            others.push(path);
        }
    }
    others
}

/// Unregisters other copies of `EVB Viewer Next.app` from LaunchServices so backups and
/// unpacked downloads do not duplicate Open With entries. Operates strictly on Next's own
/// bundle ID (`com.evb.viewer.next`), only when running from `/Applications` or
/// `~/Applications`, and never touches any files on disk.
pub(super) fn unregister_other_copies() {
    autoreleasepool(|_| {
        let Some(bundle_url) = running_next_bundle() else {
            return;
        };
        let Some(current_path) = url_to_path(&bundle_url) else {
            return;
        };
        if !is_in_applications_dir(&current_path, dirs::home_dir().as_deref()) {
            return;
        }
        let urls = NSWorkspace::sharedWorkspace()
            .URLsForApplicationsWithBundleIdentifier(ns_string!("com.evb.viewer.next"));
        let registered: Vec<PathBuf> = urls.iter().filter_map(|url| url_to_path(&url)).collect();
        for other in other_registered_copies(&current_path, registered) {
            let mut cmd = Command::new(LSREGISTER);
            cmd.arg("-u").arg(&other);
            match run_command_with_timeout(&mut cmd, LSREGISTER_TIMEOUT) {
                Ok(out) if out.status.success() => {
                    crate::app_log::info(&format!(
                        "unregistered another copy of EVB Viewer Next: {}",
                        other.display()
                    ));
                }
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    crate::app_log::warn(&format!(
                        "lsregister -u {} exited with {}: {}",
                        other.display(),
                        out.status,
                        stderr.trim()
                    ));
                }
                Err(error) => {
                    crate::app_log::warn(&format!(
                        "failed to unregister {}: {error}",
                        other.display()
                    ));
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbundled_test_binary_reports_unknown_and_can_read_pdf_handler() {
        // Read-only: never changes user defaults or shows any UI.
        assert_eq!(status(), Status::Unknown);
        // Verify NSWorkspace + UTType query works on macOS for PDF.
        autoreleasepool(|_| {
            let handler = handler_url_for_content_type("com.adobe.pdf");
            assert!(
                handler.is_some(),
                "macOS must report a default application URL for com.adobe.pdf"
            );
        });
    }

    #[test]
    fn applications_directory_filter_accepts_system_and_user_applications_only() {
        let home = Path::new("/Users/tester");
        assert!(is_in_applications_dir(
            Path::new("/Applications/EVB Viewer Next.app"),
            Some(home)
        ));
        assert!(is_in_applications_dir(
            Path::new("/Users/tester/Applications/EVB Viewer Next.app"),
            Some(home)
        ));
        assert!(!is_in_applications_dir(
            Path::new("/Users/tester/Downloads/EVB Viewer Next.app"),
            Some(home)
        ));
        assert!(!is_in_applications_dir(
            Path::new("/ApplicationsOther/EVB Viewer Next.app"),
            Some(home)
        ));
        assert!(!is_in_applications_dir(
            Path::new("/Applications/EVB Viewer Next"),
            Some(home)
        ));
    }

    #[test]
    fn other_registered_copies_excludes_running_copy_and_deduplicates() {
        let current = Path::new("/Applications/EVB Viewer Next.app");
        let registered = vec![
            PathBuf::from("/Applications/EVB Viewer Next.app"),
            PathBuf::from("/Users/tester/Downloads/EVB Viewer Next.app"),
            PathBuf::from("/Users/tester/Downloads/EVB Viewer Next.app"),
            PathBuf::from("/Volumes/Backup/EVB Viewer Next.app"),
        ];
        assert_eq!(
            other_registered_copies(current, registered),
            vec![
                PathBuf::from("/Users/tester/Downloads/EVB Viewer Next.app"),
                PathBuf::from("/Volumes/Backup/EVB Viewer Next.app"),
            ]
        );
    }

    #[test]
    fn mac_error_classification_treats_direct_and_underlying_cancel_as_normal_end() {
        let cocoa_cancel = MacErrorInfo {
            domain: "NSCocoaErrorDomain".into(),
            code: 3072,
            description: "The operation was cancelled.".into(),
            underlying: Vec::new(),
        };
        assert!(matches!(
            classify_mac_set_error("com.adobe.pdf", &cocoa_cancel),
            MacSetErrorAction::UserCancelled(msg) if msg.contains("NSCocoaErrorDomain") && msg.contains("3072")
        ));

        let osstatus_cancel = MacErrorInfo {
            domain: "NSOSStatusErrorDomain".into(),
            code: -128,
            description: "userCanceledErr".into(),
            underlying: Vec::new(),
        };
        assert!(matches!(
            classify_mac_set_error("com.adobe.pdf", &osstatus_cancel),
            MacSetErrorAction::UserCancelled(msg) if msg.contains("NSOSStatusErrorDomain") && msg.contains("-128")
        ));

        let wrapped_cancel = MacErrorInfo {
            domain: "NSOSStatusErrorDomain".into(),
            code: -50,
            description: "Wrapper error".into(),
            underlying: vec![osstatus_cancel],
        };
        assert!(matches!(
            classify_mac_set_error("com.adobe.pdf", &wrapped_cancel),
            MacSetErrorAction::UserCancelled(msg) if msg.contains("-128")
        ));

        let real_failure = MacErrorInfo {
            domain: "NSOSStatusErrorDomain".into(),
            code: -10814,
            description: "Application not found".into(),
            underlying: vec![MacErrorInfo {
                domain: "LaunchServicesDomain".into(),
                code: 42,
                description: "Missing bundle".into(),
                underlying: Vec::new(),
            }],
        };
        match classify_mac_set_error("com.lizardtech.djvu", &real_failure) {
            MacSetErrorAction::Failed(msg) => {
                assert!(msg.contains("NSOSStatusErrorDomain"));
                assert!(msg.contains("-10814"));
                assert!(msg.contains("LaunchServicesDomain"));
                assert!(msg.contains("42"));
            }
            MacSetErrorAction::UserCancelled(msg) => panic!("unexpected cancel: {msg}"),
        }
    }
}
