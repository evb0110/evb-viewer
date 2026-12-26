//! A launch after EVB Viewer took the last profile. Never claim or recreate it.
use crate::{
    shell::{
        catalog::{Strings, language},
        settings::Settings,
    },
    store::installed::next::{self, Moved},
    ui::{self, Dialog, DialogButton},
    version::Identity,
};
use evb_desktop::updates;
use gpui::{
    AppContext as _, Bounds, Context, FocusHandle, IntoElement, ParentElement as _, Render,
    TitlebarOptions, Window, WindowBounds, WindowOptions, div, px, size,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const DOWNLOAD: &str = "https://github.com/evb0110/evb-viewer/releases/latest";
#[cfg(target_os = "linux")]
const REMOVE: &str = "sudo apt remove evb-viewer-next";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Missing,
    OpenOnly,
    Confirmed { removable: bool },
}

impl Destination {
    fn new(moved: Moved, installed: bool) -> Self {
        match (installed, moved) {
            (false, _) => Self::Missing,
            (true, Moved::Recorded) => Self::OpenOnly,
            (true, Moved::Confirmed) => Self::Confirmed {
                removable: can_remove(),
            },
        }
    }
}

struct Farewell {
    focus: FocusHandle,
    selected: Option<usize>,
    destination: Destination,
    failed: bool,
    paths: Vec<PathBuf>,
    combine: bool,
}

fn settings(profile: &Path) -> Settings {
    let mut settings = Settings::load(None);
    if let Ok(bytes) = fs::read(profile.join("settings.json"))
        && let Ok(data) = crate::bounded_json::from_slice::<serde_json::Value>(&bytes)
    {
        settings.active.dark = data["theme"] == "dark";
        settings.active.strings =
            Strings::new(language(data["locale"].as_str().unwrap_or_default())).into();
    }
    settings
}

fn open(app: &Path, paths: &[PathBuf], combine: bool) -> bool {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut cmd = Command::new("/usr/bin/open");
        cmd.arg("-a").arg(app);
        if combine {
            cmd.arg("--args");
        }
        cmd
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = Command::new(app);
    if combine {
        command.arg("--combine");
    }
    command.args(paths).spawn().is_ok()
}

pub(super) fn show(next: &Path, paths: &[PathBuf], combine: bool) -> bool {
    let Some(stable) = dirs::config_dir()
        .filter(|path| path.is_absolute())
        .map(|dir| dir.join(Identity::Stable.product_name()))
    else {
        return false;
    };
    let Some(moved) = next::moved(next, &stable) else {
        return false;
    };
    let app = updates::successor_app();
    if !paths.is_empty() && app.as_deref().is_some_and(|app| open(app, paths, combine)) {
        return true;
    }
    let destination = Destination::new(moved, app.is_some());
    let settings = settings(&stable);
    let paths = paths.to_vec();
    let application = gpui_platform::application().with_assets(ui::Assets);
    if let Some(app) = app {
        application.on_open_urls(move |urls| {
            let files: Vec<_> = urls.iter().filter_map(|url| super::file_url(url)).collect();
            if !files.is_empty() {
                open(&app, &files, false);
            }
        });
    }
    application.run(move |cx| {
        cx.set_global(settings);
        ui::install(cx);
        ui::contrast::follow_system(cx);
        ui::motion::follow_system(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(660.), px(400.)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some(crate::version::NEXT_NAME.into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let window = cx.open_window(options, move |window, cx| {
            let view = cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                window.activate_window();
                Farewell {
                    focus,
                    destination,
                    selected: None,
                    failed: false,
                    paths,
                    combine,
                }
            });
            cx.new(|cx| ui::root(view, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(error) = window.await {
                stderr_line!("Cannot open the final window: {error}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
    true
}

impl Render for Farewell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = &cx.global::<Settings>().active;
        let t = |key| active.strings.text(key).to_owned();
        let title = if matches!(self.destination, Destination::Confirmed { .. }) {
            "updates.movedTitle"
        } else {
            "updates.movedAwayTitle"
        };
        let entity = cx.entity();
        let mut dialog = Dialog::new(&self.focus, t(title))
            .fullscreen(true)
            .selected(self.selected)
            .on_select(move |index, _, cx| {
                entity.update(cx, |view, cx| {
                    view.selected = Some(index);
                    cx.notify();
                })
            })
            .on_dismiss(t("common.close"), |_, cx| cx.quit())
            .child(ui::viewer_icon(active.scale()));
        if self.destination == Destination::Missing {
            dialog =
                dialog
                    .child(div().child(t("updates.movedMissing")))
                    .button(DialogButton::primary(
                        t("updates.movedDownloadAction"),
                        |_, cx| cx.open_url(DOWNLOAD),
                    ));
        } else {
            if matches!(self.destination, Destination::Confirmed { .. }) {
                dialog = dialog.child(div().child(t("updates.movedDescription")));
            }
            if matches!(self.destination, Destination::Confirmed { removable: true }) {
                dialog = dialog.child(div().child(t("updates.movedRemoveSafe")));
                #[cfg(target_os = "linux")]
                {
                    dialog = dialog
                        .child(div().child(t("updates.movedRemoveCommand")))
                        .child(div().child(REMOVE))
                        .button(DialogButton::secondary(
                            t("updates.movedCopyAction"),
                            |_, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    REMOVE.into(),
                                ));
                            },
                        ));
                }
                #[cfg(any(windows, target_os = "macos"))]
                {
                    let entity = cx.entity();
                    dialog = dialog.button(DialogButton::secondary(
                        t("updates.movedRemoveAction"),
                        move |_, cx| {
                            entity.update(cx, |view, cx| {
                                let moved = super::profile_root().ok().and_then(|next| {
                                    let stable =
                                        dirs::config_dir()?.join(Identity::Stable.product_name());
                                    next::moved(&next, &stable)
                                });
                                if moved == Some(Moved::Confirmed)
                                    && updates::successor_app().is_some()
                                    && remove()
                                {
                                    cx.quit();
                                } else {
                                    view.failed = true;
                                    view.destination = Destination::OpenOnly;
                                    view.selected = None;
                                    cx.notify();
                                }
                            });
                        },
                    ));
                }
            }
            if self.failed {
                dialog = dialog.child(div().child(t("updates.movedRemoveFailed")));
            }
            let entity = cx.entity();
            dialog = dialog.button(DialogButton::primary(
                t("updates.movedOpenAction"),
                move |_, cx| {
                    entity.update(cx, |view, cx| {
                        if updates::successor_app()
                            .is_some_and(|app| open(&app, &view.paths, view.combine))
                        {
                            cx.quit();
                        } else {
                            view.destination = Destination::Missing;
                            view.selected = None;
                            cx.notify();
                        }
                    });
                },
            ));
        }
        dialog
    }
}

#[cfg(target_os = "macos")]
fn own_bundle() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let bundle = evb_updater::successor::own_bundle().ok()?;
    let name = format!("{}.app", crate::version::NEXT_NAME);
    let locations = [
        dirs::home_dir()?.join("Applications").join(&name),
        Path::new("/Applications").join(name),
    ];
    if !locations.contains(&bundle) {
        return None;
    }
    for path in locations {
        if path != bundle && path.symlink_metadata().err()?.kind() != std::io::ErrorKind::NotFound {
            return None;
        }
    }
    let meta = bundle.symlink_metadata().ok()?;
    // SAFETY: getuid has no arguments or failure case.
    (meta.is_dir() && meta.uid() == unsafe { libc::getuid() }).then_some(bundle)
}

fn can_remove() -> bool {
    #[cfg(target_os = "macos")]
    return own_bundle().is_some();
    #[cfg(windows)]
    return evb_updater::successor::own_uninstaller()
        .ok()
        .flatten()
        .is_some();
    #[cfg(not(any(windows, target_os = "macos")))]
    updates::is_from_package()
}

#[cfg(target_os = "macos")]
fn remove() -> bool {
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    own_bundle().is_some_and(|path| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .is_ok()
    })
}

#[cfg(windows)]
fn remove() -> bool {
    evb_updater::successor::own_uninstaller()
        .ok()
        .flatten()
        .is_some_and(|program| Command::new(program).arg("/currentuser").spawn().is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn farewell_offers_only_the_download_when_the_app_is_missing(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            ui::install(cx);
        });
        let (view, cx) = cx.add_window_view(|_, cx| Farewell {
            focus: cx.focus_handle(),
            destination: Destination::new(Moved::Confirmed, false),
            failed: false,
            selected: None,
            paths: Vec::new(),
            combine: false,
        });
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
            window.draw(cx).clear(cx);
            let nodes = ui::a11y_nodes(window);
            let strings = &cx.global::<Settings>().active.strings;
            let shown = |key| {
                nodes
                    .values()
                    .any(|n| n["aria"]["label"] == strings.text(key))
            };
            assert!(shown("updates.movedAwayTitle") && shown("updates.movedDownloadAction"));
            assert!(!shown("updates.movedTitle") && !shown("updates.movedOpenAction"));
            assert!(!shown("updates.movedRemoveAction") && !shown("updates.movedCopyAction"));
        });
        cx.simulate_keystrokes("enter");
        assert_eq!(cx.opened_url().as_deref(), Some(DOWNLOAD));
    }

    #[test]
    fn farewell_only_reads_the_appearance_of_the_other_app() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.json");
        fs::write(
            &path,
            br#"{"theme":"dark","locale":"de","agentMcpEnabled":true}"#,
        )
        .unwrap();
        let active = settings(temp.path()).active;
        assert!(active.dark && !active.agent_mcp);
        assert_eq!(active.strings.language, language("de"));
        fs::write(&path, b"{torn").unwrap();
        let _ = settings(temp.path());
        assert_eq!(fs::read(&path).unwrap(), b"{torn");
    }
}
