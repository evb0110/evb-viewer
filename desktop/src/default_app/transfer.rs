//! Pure rules for transferring default-app associations from EVB Viewer Next
//! to EVB Viewer after the two apps join.
//!
//! Each file type is evaluated independently and settled only when its present
//! OS choice was genuinely read. A failed or empty query stays unsettled so the
//! next start tries again without modifying anything.

use crate::shell::settings::DefaultFileTypes;
#[cfg(any(test, target_os = "macos"))]
use crate::version::Identity;
use std::path::Path;

#[cfg(any(test, target_os = "macos"))]
pub(super) const NEXT_BUNDLE_ID: &str = Identity::Next.bundle_id();
#[cfg(any(test, target_os = "linux"))]
pub(super) const NEXT_DESKTOP_ID: &str = "evb-viewer-next.desktop";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FileSlot {
    Pdf,
    DjVu,
    #[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
    DjVuMultipage,
    #[cfg_attr(not(any(test, windows)), allow(dead_code))]
    Djv,
}

impl FileSlot {
    pub(super) const fn in_set(self, set: DefaultFileTypes) -> bool {
        match self {
            Self::Pdf => set.pdf,
            Self::DjVu => set.djvu,
            Self::DjVuMultipage => set.djvu_multipage,
            Self::Djv => set.djv,
        }
    }

    pub(super) fn set(self, target: &mut DefaultFileTypes) {
        match self {
            Self::Pdf => target.pdf = true,
            Self::DjVu => target.djvu = true,
            Self::DjVuMultipage => target.djvu_multipage = true,
            Self::Djv => target.djv = true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChoiceOwner {
    Unknown,
    Stable,
    Next,
    Other,
    #[cfg_attr(not(any(test, windows)), allow(dead_code))]
    ExplicitOther,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TypeAction {
    RetryLater,
    SettleNoChange,
    TransferSilently,
    OfferOnce,
}

#[cfg_attr(not(any(test, target_os = "linux", windows)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SingleTransfer {
    Transferred,
    SettledNoChange,
    RetryLater,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TransferOutcome {
    pub settled: DefaultFileTypes,
    pub offer: DefaultFileTypes,
    pub changed: bool,
}

pub(super) fn decide_type_transfer(
    owner: ChoiceOwner,
    can_transfer_silently: bool,
    next_installed: bool,
    next_observed: bool,
) -> TypeAction {
    match owner {
        ChoiceOwner::Unknown => TypeAction::RetryLater,
        ChoiceOwner::Stable | ChoiceOwner::ExplicitOther => TypeAction::SettleNoChange,
        ChoiceOwner::Next if can_transfer_silently => TypeAction::TransferSilently,
        ChoiceOwner::Next => TypeAction::OfferOnce,
        ChoiceOwner::Other if !next_installed && next_observed => TypeAction::OfferOnce,
        ChoiceOwner::Other => TypeAction::SettleNoChange,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_slots<T: Copy, Q>(
    slots: &[(T, FileSlot)],
    settled: DefaultFileTypes,
    can_transfer_silently: bool,
    next_installed: bool,
    next_observed: DefaultFileTypes,
    query: &mut Q,
    mut read_owner: impl FnMut(&mut Q, T) -> ChoiceOwner,
    mut apply: impl FnMut(&mut Q, T) -> SingleTransfer,
) -> TransferOutcome {
    let mut out = TransferOutcome::default();
    for &(item, slot) in slots {
        if slot.in_set(settled) {
            continue;
        }
        match decide_type_transfer(
            read_owner(query, item),
            can_transfer_silently,
            next_installed,
            slot.in_set(next_observed),
        ) {
            TypeAction::RetryLater => {}
            TypeAction::SettleNoChange => slot.set(&mut out.settled),
            TypeAction::OfferOnce => {
                slot.set(&mut out.settled);
                slot.set(&mut out.offer);
            }
            TypeAction::TransferSilently => match apply(query, item) {
                SingleTransfer::Transferred => {
                    slot.set(&mut out.settled);
                    out.changed = true;
                }
                SingleTransfer::SettledNoChange => slot.set(&mut out.settled),
                SingleTransfer::RetryLater => {}
            },
        }
    }
    out
}

pub(super) fn transfer_offer_message_key(due: DefaultFileTypes) -> &'static str {
    match (due.pdf, due.any_djvu()) {
        (true, true) => "dialogs.defaultViewer.transferBoth",
        (true, false) => "dialogs.defaultViewer.transferPdf",
        (false, true) => "dialogs.defaultViewer.transferDjvu",
        (false, false) => "dialogs.defaultViewer.messageNext",
    }
}

/// Returns `true` only once Next's profile has moved aside and every
/// `native-migration/next-*.json` receipt is placed.
pub(super) fn has_placed_next_receipt(
    profile: &Path,
    next_profile: &Path,
    next_ready: bool,
) -> bool {
    if !next_ready || next_profile.symlink_metadata().is_ok() {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(profile.join("native-migration")) else {
        return false;
    };
    let mut found = false;
    for entry in entries {
        let Ok(entry) = entry else { return false };
        let name = entry.file_name();
        if !name
            .to_str()
            .is_some_and(|n| n.starts_with("next-") && n.ends_with(".json"))
        {
            continue;
        }
        let ok = std::fs::read(entry.path())
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .is_some_and(|v| v.get("placed") == Some(&serde_json::Value::Bool(true)));
        if !ok {
            return false;
        }
        found = true;
    }
    found
}

#[cfg(any(test, target_os = "macos"))]
pub(super) const MACOS_UTI_SLOTS: [(&str, FileSlot); 2] = [
    ("com.adobe.pdf", FileSlot::Pdf),
    ("com.lizardtech.djvu", FileSlot::DjVu),
];

/// macOS never calls `NSWorkspace` automatically; it only arms the calm in-app offer.
#[cfg(any(test, target_os = "macos"))]
pub(super) fn plan_macos_offer(
    settled: DefaultFileTypes,
    next_installed: bool,
    next_observed: DefaultFileTypes,
    mut read_owner: impl FnMut(&str) -> ChoiceOwner,
) -> TransferOutcome {
    run_slots(
        &MACOS_UTI_SLOTS,
        settled,
        false,
        next_installed,
        next_observed,
        &mut read_owner,
        |q, uti| q(uti),
        |_, _| unreachable!("macOS never transfers silently"),
    )
}

/// Called only from the user's click on the macOS transfer offer; rechecks each UTI first.
#[cfg(any(test, target_os = "macos"))]
pub(super) fn apply_macos_utis_guarded(
    due: DefaultFileTypes,
    next_installed: bool,
    read_owner: impl Fn(&str) -> ChoiceOwner,
    mut apply_uti: impl FnMut(&str) -> Result<bool, String>,
) -> Result<(), String> {
    for (uti, slot) in MACOS_UTI_SLOTS {
        if !slot.in_set(due) {
            continue;
        }
        let ok = match read_owner(uti) {
            ChoiceOwner::Next => true,
            ChoiceOwner::Other => !next_installed,
            ChoiceOwner::Stable | ChoiceOwner::Unknown | ChoiceOwner::ExplicitOther => false,
        };
        if ok && !apply_uti(uti)? {
            break;
        }
    }
    Ok(())
}

#[cfg(any(test, target_os = "linux"))]
pub(super) const LINUX_MIME_SLOTS: [(&str, FileSlot); 3] = [
    ("application/pdf", FileSlot::Pdf),
    ("image/vnd.djvu", FileSlot::DjVu),
    ("image/vnd.djvu+multipage", FileSlot::DjVuMultipage),
];

/// Resolves Linux's live MIME handler for transfer without letting stale GLib
/// `gio` override a third-party `xdg-mime` choice, and without overwriting a
/// newer GNOME/GLib choice when `xdg-mime` still reports Next.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn resolve_linux_mime_choice(
    xdg: Option<String>,
    query_gio: impl FnOnce() -> Option<String>,
) -> Option<String> {
    match xdg {
        Some(h) if h == NEXT_DESKTOP_ID => match query_gio() {
            Some(g) if g != NEXT_DESKTOP_ID => Some(g),
            _ => Some(h),
        },
        Some(h) => Some(h),
        None => query_gio(),
    }
}

/// Switches one Linux MIME type from Next to `stable_desktop`, rechecking directly
/// before `xdg-mime` AND directly before the `gio` fallback.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn apply_linux_mime_while_next(
    stable_desktop: &str,
    mime: &str,
    mut query: impl FnMut(&str) -> Option<String>,
    mut run_xdg: impl FnMut(&str, &str) -> Result<(), String>,
    mut run_gio: impl FnMut(&str, &str) -> Result<(), String>,
) -> SingleTransfer {
    let recheck = |q: &mut dyn FnMut(&str) -> Option<String>| match q(mime).as_deref() {
        Some(NEXT_DESKTOP_ID) => Ok(()),
        Some(_) => Err(SingleTransfer::SettledNoChange),
        None => Err(SingleTransfer::RetryLater),
    };
    if let Err(stop) = recheck(&mut query) {
        return stop;
    }
    match run_xdg(stable_desktop, mime) {
        Ok(()) => match query(mime).as_deref() {
            Some(cur) if cur == stable_desktop => return SingleTransfer::Transferred,
            Some(NEXT_DESKTOP_ID) => {}
            Some(_) => return SingleTransfer::SettledNoChange,
            None => return SingleTransfer::RetryLater,
        },
        Err(_) => {
            if let Err(stop) = recheck(&mut query) {
                return stop;
            }
        }
    }
    if run_gio(stable_desktop, mime).is_ok() && query(mime).as_deref() == Some(stable_desktop) {
        SingleTransfer::Transferred
    } else {
        SingleTransfer::RetryLater
    }
}

#[cfg(any(test, target_os = "linux"))]
pub(super) fn run_linux_transfer(
    stable_desktop: &str,
    settled: DefaultFileTypes,
    next_installed: bool,
    next_observed: DefaultFileTypes,
    mut query: impl FnMut(&str) -> Option<String>,
    mut run_xdg: impl FnMut(&str, &str) -> Result<(), String>,
    mut run_gio: impl FnMut(&str, &str) -> Result<(), String>,
) -> TransferOutcome {
    run_slots(
        &LINUX_MIME_SLOTS,
        settled,
        true,
        next_installed,
        next_observed,
        &mut query,
        |q, mime| match q(mime).as_deref() {
            None => ChoiceOwner::Unknown,
            Some(h) if h == stable_desktop => ChoiceOwner::Stable,
            Some(NEXT_DESKTOP_ID) => ChoiceOwner::Next,
            Some(_) => ChoiceOwner::Other,
        },
        |q, mime| apply_linux_mime_while_next(stable_desktop, mime, q, &mut run_xdg, &mut run_gio),
    )
}

#[cfg(any(test, windows))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WindowsExt {
    Pdf,
    DjVu,
    Djv,
}

#[cfg(any(test, windows))]
impl WindowsExt {
    pub(super) const fn info(self) -> (&'static str, &'static str, &'static str, FileSlot) {
        match self {
            Self::Pdf => (".pdf", "EVBViewerNext.pdf", "PDF Document", FileSlot::Pdf),
            Self::DjVu => (
                ".djvu",
                "EVBViewerNext.djvu",
                "DjVu Document",
                FileSlot::DjVu,
            ),
            Self::Djv => (".djv", "EVBViewerNext.djv", "DjVu Document", FileSlot::Djv),
        }
    }
}

#[cfg(any(test, windows))]
const WINDOWS_EXT_SLOTS: [(WindowsExt, FileSlot); 3] = [
    (WindowsExt::Pdf, FileSlot::Pdf),
    (WindowsExt::DjVu, FileSlot::DjVu),
    (WindowsExt::Djv, FileSlot::Djv),
];

#[cfg(any(test, windows))]
pub(super) fn is_next_executable_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("evb-viewer-next.exe"))
}

#[cfg(any(test, windows))]
pub(super) fn percent_encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(any(test, windows))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WindowsProgIdTarget {
    KeepExisting,
    Redirect {
        previous_hkcu_next: Option<(String, String)>,
    },
}

/// Never touches a ProgID whose command points to another existing installation
/// (second Stable, all-users copy, or Nightly). Captures HKCU Next's command for
/// restoration if Stable is uninstalled while Next still exists.
#[cfg(any(test, windows))]
pub(super) fn decide_windows_progid_redirect<'a>(
    hkcu_cmd: Option<&'a str>,
    hklm_cmd: Option<&'a str>,
    stable_exe: &Path,
    split_cmd: impl Fn(&'a str) -> Option<(&'a str, &'a str)>,
    paths_equal: impl Fn(&Path, &Path) -> bool,
    path_exists: impl Fn(&Path) -> bool,
) -> WindowsProgIdTarget {
    let Some(effective) = hkcu_cmd.or(hklm_cmd) else {
        return WindowsProgIdTarget::Redirect {
            previous_hkcu_next: None,
        };
    };
    let Some((exe, _)) = split_cmd(effective) else {
        return WindowsProgIdTarget::KeepExisting;
    };
    let exe_path = Path::new(exe);
    if paths_equal(exe_path, stable_exe) {
        return WindowsProgIdTarget::KeepExisting;
    }
    if is_next_executable_path(exe_path) {
        let previous_hkcu_next = hkcu_cmd.and_then(|raw| {
            let (hkcu_exe, _) = split_cmd(raw)?;
            is_next_executable_path(Path::new(hkcu_exe))
                .then(|| (hkcu_exe.to_owned(), raw.to_owned()))
        });
        return WindowsProgIdTarget::Redirect { previous_hkcu_next };
    }
    if path_exists(exe_path) {
        WindowsProgIdTarget::KeepExisting
    } else {
        WindowsProgIdTarget::Redirect {
            previous_hkcu_next: None,
        }
    }
}

/// Runs per-extension Windows transfer, rechecking `read_choice(ext)` directly
/// before EACH ProgID redirect.
#[cfg(any(test, windows))]
pub(super) fn run_windows_transfer(
    can_redirect: bool,
    settled: DefaultFileTypes,
    next_installed: bool,
    next_observed: DefaultFileTypes,
    mut read_choice: impl FnMut(WindowsExt) -> ChoiceOwner,
    mut redirect_ext: impl FnMut(WindowsExt) -> SingleTransfer,
) -> TransferOutcome {
    run_slots(
        &WINDOWS_EXT_SLOTS,
        settled,
        can_redirect,
        next_installed,
        next_observed,
        &mut read_choice,
        |q, ext| q(ext),
        |q, ext| match q(ext) {
            ChoiceOwner::Next => redirect_ext(ext),
            ChoiceOwner::Unknown => SingleTransfer::RetryLater,
            ChoiceOwner::Stable | ChoiceOwner::Other | ChoiceOwner::ExplicitOther => {
                SingleTransfer::SettledNoChange
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::default_app::{OfferContext, PromptPolicyState, Status};
    use std::cell::RefCell;

    const STABLE_DESKTOP: &str = "evb-viewer.desktop";
    const NONE: DefaultFileTypes = DefaultFileTypes {
        pdf: false,
        djvu: false,
        djvu_multipage: false,
        djv: false,
    };

    fn offer_ctx() -> OfferContext {
        OfferContext {
            status: Status::NotDefault,
            has_rested_document: true,
            has_other_notice_or_dialog: false,
            diagnostic: false,
            offered_this_session: false,
            writable_settings: true,
            now_ms: 1_760_000_000_000,
        }
    }

    fn split_win(cmd: &str) -> Option<(&str, &str)> {
        let s = cmd.trim_start();
        let (exe, args) = s.strip_prefix('"').map_or_else(
            || Some(s.split_once(char::is_whitespace).unwrap_or((s, ""))),
            |r| r.split_once('"'),
        )?;
        (!exe.is_empty()).then_some((exe, args.trim()))
    }

    fn eq_ci(a: &Path, b: &Path) -> bool {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    }

    #[test]
    fn decision1_unknown_or_empty_stays_unsettled_and_retries_only_unsettled_types() {
        let xdg = RefCell::new(Vec::<String>::new());
        let first = run_linux_transfer(
            STABLE_DESKTOP,
            NONE,
            true,
            NONE,
            |m| match m {
                "image/vnd.djvu" => None,
                _ if xdg.borrow().iter().any(|x| x == m) => Some(STABLE_DESKTOP.to_owned()),
                _ => Some(NEXT_DESKTOP_ID.to_owned()),
            },
            |_, m| {
                xdg.borrow_mut().push(m.to_owned());
                Ok(())
            },
            |_, _| panic!("no gio"),
        );
        assert!(
            first.changed
                && first.settled.pdf
                && !first.settled.djvu
                && first.settled.djvu_multipage
        );
        assert_eq!(
            *xdg.borrow(),
            vec!["application/pdf", "image/vnd.djvu+multipage"]
        );

        let mut probed = Vec::new();
        let second = run_linux_transfer(
            STABLE_DESKTOP,
            first.settled,
            true,
            NONE,
            |m| {
                probed.push(m.to_owned());
                Some(
                    if xdg.borrow().iter().any(|x| x == m) {
                        STABLE_DESKTOP
                    } else {
                        NEXT_DESKTOP_ID
                    }
                    .to_owned(),
                )
            },
            |_, m| {
                xdg.borrow_mut().push(m.to_owned());
                Ok(())
            },
            |_, _| panic!("no gio"),
        );
        assert!(second.changed && second.settled.djvu);
        assert!(probed.iter().all(|m| m == "image/vnd.djvu"));

        let mac = plan_macos_offer(NONE, true, NONE, |u| {
            if u == "com.adobe.pdf" {
                ChoiceOwner::Next
            } else {
                ChoiceOwner::Unknown
            }
        });
        assert!(mac.settled.pdf && mac.offer.pdf && !mac.settled.djvu && !mac.offer.djvu);

        let win = run_windows_transfer(
            true,
            NONE,
            true,
            NONE,
            |e| match e {
                WindowsExt::Pdf => ChoiceOwner::Stable,
                WindowsExt::DjVu => ChoiceOwner::ExplicitOther,
                WindowsExt::Djv => ChoiceOwner::Unknown,
            },
            |_| panic!("must not redirect"),
        );
        assert!(!win.changed && win.settled.pdf && win.settled.djvu && !win.settled.djv);
    }

    #[test]
    fn decision2_rechecks_directly_before_each_change_and_before_linux_gio_fallback() {
        let (reads, mut gio) = (RefCell::new(0usize), false);
        let res = apply_linux_mime_while_next(
            STABLE_DESKTOP,
            "application/pdf",
            |_| {
                let mut n = reads.borrow_mut();
                *n += 1;
                Some(
                    if *n == 1 {
                        NEXT_DESKTOP_ID
                    } else {
                        "org.gnome.Evince.desktop"
                    }
                    .to_owned(),
                )
            },
            |_, _| Err("xdg failed".into()),
            |_, _| {
                gio = true;
                Ok(())
            },
        );
        assert_eq!(res, SingleTransfer::SettledNoChange);
        assert!(!gio, "gio fallback must not overwrite Evince");

        let (reads, mut gio) = (RefCell::new(0usize), false);
        let res = apply_linux_mime_while_next(
            STABLE_DESKTOP,
            "image/vnd.djvu+multipage",
            |_| {
                let mut n = reads.borrow_mut();
                *n += 1;
                Some(
                    if *n <= 2 {
                        NEXT_DESKTOP_ID
                    } else {
                        STABLE_DESKTOP
                    }
                    .to_owned(),
                )
            },
            |_, _| Err("xdg failed".into()),
            |_, _| {
                gio = true;
                Ok(())
            },
        );
        assert_eq!(res, SingleTransfer::Transferred);
        assert!(gio);

        let (mut djvu_reads, mut redirected) = (0usize, Vec::new());
        let win = run_windows_transfer(
            true,
            NONE,
            true,
            NONE,
            |e| match e {
                WindowsExt::DjVu => {
                    djvu_reads += 1;
                    if djvu_reads == 1 {
                        ChoiceOwner::Next
                    } else {
                        ChoiceOwner::ExplicitOther
                    }
                }
                _ => ChoiceOwner::Next,
            },
            |e| {
                redirected.push(e);
                SingleTransfer::Transferred
            },
        );
        assert!(win.changed && redirected == vec![WindowsExt::Pdf, WindowsExt::Djv]);

        // Linux xdg-mime / gio disagreement must never overwrite a third app.
        assert_eq!(
            resolve_linux_mime_choice(Some("org.kde.okular.desktop".into()), || Some(
                NEXT_DESKTOP_ID.into()
            ))
            .as_deref(),
            Some("org.kde.okular.desktop")
        );
        assert_eq!(
            resolve_linux_mime_choice(Some(NEXT_DESKTOP_ID.into()), || Some(
                "org.gnome.Evince.desktop".into()
            ))
            .as_deref(),
            Some("org.gnome.Evince.desktop")
        );
        assert_eq!(
            resolve_linux_mime_choice(None, || Some(NEXT_DESKTOP_ID.into())).as_deref(),
            Some(NEXT_DESKTOP_ID)
        );
        assert_eq!(resolve_linux_mime_choice(None, || None), None);
    }

    #[test]
    fn decision3_windows_never_overwrites_another_existing_install_and_preserves_next_cmd() {
        let user_stable =
            Path::new(r"C:\Users\alice\AppData\Local\Programs\EVB Viewer\EVB Viewer.exe");
        let next_exe = r"C:\Users\alice\AppData\Local\Programs\EVB Viewer Next\evb-viewer-next.exe";
        let next_cmd = format!(r#""{next_exe}" "%1""#);
        let other_stable = r#""C:\Program Files\EVB Viewer\EVB Viewer.exe" "%1""#;
        let nightly =
            r#""C:\Users\alice\AppData\Local\Programs\EVB Viewer Nightly\EVB Viewer.exe" "%1""#;
        let own = format!(r#""{}" "%1""#, user_stable.display());

        for (hkcu, hklm) in [
            (Some(other_stable), None),
            (None, Some(nightly)),
            (Some(own.as_str()), None),
        ] {
            assert_eq!(
                decide_windows_progid_redirect(hkcu, hklm, user_stable, split_win, eq_ci, |_| true),
                WindowsProgIdTarget::KeepExisting
            );
        }
        assert_eq!(
            decide_windows_progid_redirect(
                Some(&next_cmd),
                None,
                user_stable,
                split_win,
                eq_ci,
                |_| true
            ),
            WindowsProgIdTarget::Redirect {
                previous_hkcu_next: Some((next_exe.into(), next_cmd.clone()))
            }
        );
        assert_eq!(
            decide_windows_progid_redirect(
                None,
                Some(&next_cmd),
                user_stable,
                split_win,
                eq_ci,
                |_| true
            ),
            WindowsProgIdTarget::Redirect {
                previous_hkcu_next: None
            }
        );
    }

    #[test]
    fn decision4_macos_never_auto_sets_and_click_rechecks_each_uti() {
        let planned = plan_macos_offer(NONE, true, NONE, |_| ChoiceOwner::Next);
        assert!(!planned.changed && planned.offer.pdf && planned.offer.djvu);
        assert_eq!(
            transfer_offer_message_key(planned.offer),
            "dialogs.defaultViewer.transferBoth"
        );

        let mut applied = Vec::new();
        apply_macos_utis_guarded(
            planned.offer,
            true,
            |u| {
                if u == "com.adobe.pdf" {
                    ChoiceOwner::Next
                } else {
                    ChoiceOwner::Other
                }
            },
            |u| {
                applied.push(u.to_owned());
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(applied, vec!["com.adobe.pdf"]);
    }

    #[test]
    fn owners_example_macos_both_installed_partial_and_third_app() {
        let obs_both = DefaultFileTypes {
            pdf: true,
            djvu: true,
            ..NONE
        };
        let both = plan_macos_offer(NONE, true, obs_both, |_| ChoiceOwner::Next);
        assert!(!both.changed && both.offer.pdf && both.offer.djvu);
        assert!(
            PromptPolicyState {
                suppressed: true,
                transfer_offer: both.offer,
                ..Default::default()
            }
            .should_offer(offer_ctx())
        );

        let partial = plan_macos_offer(NONE, true, obs_both, |u| {
            if u == "com.adobe.pdf" {
                ChoiceOwner::Next
            } else {
                ChoiceOwner::Stable
            }
        });
        assert!(partial.offer.pdf && !partial.offer.djvu);
        assert_eq!(
            transfer_offer_message_key(partial.offer),
            "dialogs.defaultViewer.transferPdf"
        );

        let third = plan_macos_offer(NONE, true, obs_both, |_| ChoiceOwner::Other);
        assert!(!third.changed && !third.offer.any() && third.settled.pdf && third.settled.djvu);

        let removed = plan_macos_offer(NONE, false, DefaultFileTypes { pdf: true, ..NONE }, |_| {
            ChoiceOwner::Other
        });
        assert!(removed.offer.pdf && !removed.offer.djvu);
        assert!(
            !plan_macos_offer(NONE, false, NONE, |_| ChoiceOwner::Other)
                .offer
                .any()
        );
    }

    #[test]
    fn owners_example_linux_both_installed_partial_multipage_and_third_app() {
        let done = RefCell::new(Vec::<String>::new());
        let both = run_linux_transfer(
            STABLE_DESKTOP,
            NONE,
            true,
            NONE,
            |m| {
                Some(
                    if done.borrow().iter().any(|x| x == m) {
                        STABLE_DESKTOP
                    } else {
                        NEXT_DESKTOP_ID
                    }
                    .to_owned(),
                )
            },
            |_, m| {
                done.borrow_mut().push(m.to_owned());
                Ok(())
            },
            |_, _| panic!("no gio"),
        );
        assert!(
            both.changed && both.settled.pdf && both.settled.djvu && both.settled.djvu_multipage
        );

        let done = RefCell::new(Vec::<String>::new());
        let partial = run_linux_transfer(
            STABLE_DESKTOP,
            NONE,
            true,
            NONE,
            |m| {
                Some(
                    match m {
                        "image/vnd.djvu" => STABLE_DESKTOP,
                        _ if done.borrow().iter().any(|x| x == m) => STABLE_DESKTOP,
                        _ => NEXT_DESKTOP_ID,
                    }
                    .to_owned(),
                )
            },
            |_, m| {
                done.borrow_mut().push(m.to_owned());
                Ok(())
            },
            |_, _| panic!("no gio"),
        );
        assert!(
            partial.changed
                && *done.borrow() == vec!["application/pdf", "image/vnd.djvu+multipage"]
        );

        let third = run_linux_transfer(
            STABLE_DESKTOP,
            NONE,
            true,
            DefaultFileTypes {
                pdf: true,
                djvu: true,
                djvu_multipage: true,
                djv: false,
            },
            |_| Some("org.gnome.Evince.desktop".into()),
            |_, _| panic!("must not overwrite third app"),
            |_, _| panic!("must not overwrite third app"),
        );
        assert!(!third.changed && !third.offer.any());
    }

    #[test]
    fn owners_example_windows_nsis_and_store_including_djv_partial_and_third_app() {
        let mut redirected = Vec::new();
        let all = run_windows_transfer(
            true,
            NONE,
            true,
            NONE,
            |_| ChoiceOwner::Next,
            |e| {
                redirected.push(e);
                SingleTransfer::Transferred
            },
        );
        assert!(
            all.changed
                && !all.offer.any()
                && redirected == vec![WindowsExt::Pdf, WindowsExt::DjVu, WindowsExt::Djv]
        );

        let mut redirected = Vec::new();
        let partial = run_windows_transfer(
            true,
            NONE,
            true,
            NONE,
            |e| {
                if e == WindowsExt::DjVu {
                    ChoiceOwner::Stable
                } else {
                    ChoiceOwner::Next
                }
            },
            |e| {
                redirected.push(e);
                SingleTransfer::Transferred
            },
        );
        assert!(partial.changed && redirected == vec![WindowsExt::Pdf, WindowsExt::Djv]);

        let third = run_windows_transfer(
            true,
            NONE,
            true,
            NONE,
            |_| ChoiceOwner::ExplicitOther,
            |_| panic!("must not redirect"),
        );
        assert!(!third.changed && !third.offer.any());

        let store = run_windows_transfer(
            false,
            NONE,
            true,
            NONE,
            |e| {
                if e == WindowsExt::Pdf {
                    ChoiceOwner::Next
                } else {
                    ChoiceOwner::Stable
                }
            },
            |_| panic!("Store never redirects"),
        );
        assert!(!store.changed && store.offer.pdf && !store.offer.djvu && !store.offer.djv);
        assert!(
            PromptPolicyState {
                suppressed: true,
                transfer_offer: store.offer,
                ..Default::default()
            }
            .should_offer(offer_ctx())
        );
    }

    #[test]
    fn join_merges_next_observed_types_including_multipage_and_djv() {
        let dir = tempfile::tempdir().unwrap();
        let (next, stable) = (
            dir.path().join("EVB Viewer Next"),
            dir.path().join("EVB Viewer"),
        );
        std::fs::create_dir_all(&next).unwrap();
        std::fs::create_dir_all(&stable).unwrap();
        std::fs::write(next.join("settings.json"), serde_json::to_vec(&serde_json::json!({
            "version": 2,
            "defaultViewerPrompt": { "starts": 2, "dismissals": 0, "observedDefaultTypes": ["pdf", "djvuMultipage", "djv"] }
        })).unwrap()).unwrap();
        std::fs::write(stable.join("settings.json"), serde_json::to_vec(&serde_json::json!({
            "version": 2, "suppressDefaultViewerPrompt": true, "defaultViewerPrompt": { "starts": 5, "dismissals": 3 }
        })).unwrap()).unwrap();

        assert!(
            crate::stable_import::merge_profile(&next, &stable)
                .unwrap()
                .any
        );
        let loaded = crate::shell::settings::Settings::load(Some(&stable));
        assert!(
            loaded.active.suppress_default_viewer_prompt
                && loaded.active.default_viewer_prompt.starts == 5
        );
        assert_eq!(
            loaded
                .active
                .default_app_transfer
                .next_observed_default_types,
            DefaultFileTypes {
                pdf: true,
                djvu: false,
                djvu_multipage: true,
                djv: true
            }
        );

        let mig = stable.join("native-migration");
        assert!(!has_placed_next_receipt(&stable, &next, true));
        std::fs::create_dir_all(&mig).unwrap();
        let receipt = mig.join("next-abc12345.json");
        std::fs::write(&receipt, br#"{"placed":false}"#).unwrap();
        assert!(!has_placed_next_receipt(&stable, &next, true));
        std::fs::write(&receipt, br#"{"placed":true}"#).unwrap();
        assert!(!has_placed_next_receipt(&stable, &next, true));
        std::fs::remove_dir_all(&next).unwrap();
        assert!(!has_placed_next_receipt(&stable, &next, false));
        assert!(has_placed_next_receipt(&stable, &next, true));
    }
}
