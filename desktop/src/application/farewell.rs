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
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    AppContext as _, Bounds, Context, FocusHandle, IntoElement, ParentElement as _, Render,
    TitlebarOptions, Window, WindowBounds, WindowOptions, div, px, size,
};
use std::{
    collections::VecDeque,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

const DOWNLOAD: &str = "https://github.com/evb0110/evb-viewer/releases/latest";
#[cfg(target_os = "linux")]
const REMOVE: &str = "sudo apt remove evb-viewer-next";

struct Batch {
    paths: Vec<PathBuf>,
    combine: bool,
}

enum Request {
    Files(Batch),
    Open,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Delivery {
    Idle,
    Sending,
    Failed,
}

struct Farewell {
    focus: FocusHandle,
    selected: Option<usize>,
    moved: Moved,
    installed: bool,
    removable: bool,
    removal_failed: bool,
    delivery: Delivery,
    requests: mpsc::UnboundedSender<Request>,
}

fn settings(profile: &Path) -> Settings {
    let mut settings = Settings::load(None);
    if let Ok(bytes) = fs::read(profile.join("settings.json"))
        && let Ok(data) = crate::bounded_json::from_slice::<serde_json::Value>(&bytes)
    {
        settings.active.dark = data["theme"] == "dark";
        settings.active.strings =
            Strings::new(language(data["locale"].as_str().unwrap_or_default()));
    }
    settings
}

fn launch(app: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    if !Command::new("/usr/bin/open")
        .arg("-a")
        .arg(app)
        .status()?
        .success()
    {
        return Err(io::Error::other("EVB Viewer did not open"));
    }
    #[cfg(not(target_os = "macos"))]
    Command::new(app).spawn()?;
    Ok(())
}

impl Farewell {
    fn listen(
        stable: PathBuf,
        mut incoming: mpsc::UnboundedReceiver<Request>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let mut pending = VecDeque::new();
            while let Some(request) = incoming.next().await {
                match request {
                    Request::Files(batch) => {
                        pending.push_back(batch);
                        // After a lost reply only the reader can decide to retry.
                        if pending.len() > 1 {
                            continue;
                        }
                    }
                    Request::Open if pending.is_empty() => pending.push_back(Batch {
                        paths: Vec::new(),
                        combine: false,
                    }),
                    Request::Open => {}
                }
                if this
                    .update(cx, |view, cx| {
                        view.delivery = Delivery::Sending;
                        view.selected = None;
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                while let Some(batch) = pending.pop_front() {
                    let profile = stable.clone();
                    let (batch, installed, sent) = cx
                        .background_executor()
                        .spawn(async move {
                            let app = updates::successor_app();
                            let sent = app.as_ref().is_some_and(|app| {
                                super::instance::forward(
                                    &profile,
                                    &batch.paths,
                                    batch.combine,
                                    Some(&|| launch(app)),
                                )
                                .is_ok()
                            });
                            (batch, app.is_some(), sent)
                        })
                        .await;
                    if !sent {
                        pending.push_front(batch);
                        let _ = this.update(cx, |view, cx| {
                            view.installed = installed;
                            view.delivery = Delivery::Failed;
                            cx.notify();
                        });
                        break;
                    }
                    // Include Finder events received while waiting for the reply.
                    while let Ok(request) = incoming.try_recv() {
                        if let Request::Files(batch) = request {
                            pending.push_back(batch);
                        }
                    }
                    if pending.is_empty() {
                        cx.update(|cx| cx.quit());
                        return;
                    }
                }
            }
        })
        .detach();
    }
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
    let installed = updates::successor_app().is_some();
    let removable = installed && moved == Moved::Confirmed && can_remove();
    let settings = settings(&stable);
    let (requests, incoming) = mpsc::unbounded();
    if !paths.is_empty() {
        let _ = requests.unbounded_send(Request::Files(Batch {
            paths: paths.to_vec(),
            combine,
        }));
    }
    let application = gpui_platform::application().with_assets(ui::Assets);
    let finder = requests.clone();
    application.on_open_urls(move |urls| {
        let paths: Vec<_> = urls.iter().filter_map(|url| super::file_url(url)).collect();
        if !paths.is_empty() {
            let _ = finder.unbounded_send(Request::Files(Batch {
                paths,
                combine: false,
            }));
        }
    });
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
                Farewell::listen(stable, incoming, cx);
                Farewell {
                    focus,
                    moved,
                    installed,
                    removable,
                    requests,
                    selected: None,
                    removal_failed: false,
                    delivery: Delivery::Idle,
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
        let title = match self.moved {
            Moved::Interrupted | Moved::Uncertain => "updates.movedCheckTitle",
            Moved::Confirmed if self.installed => "updates.movedTitle",
            _ => "updates.movedAwayTitle",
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
        match self.moved {
            Moved::Interrupted => dialog = dialog.child(div().child(t("updates.movedInterrupted"))),
            Moved::Uncertain => dialog = dialog.child(div().child(t("updates.movedUncertain"))),
            Moved::Confirmed if self.installed => {
                dialog = dialog.child(div().child(t("updates.movedDescription")));
            }
            _ => {}
        }
        if !self.installed {
            dialog = dialog.child(div().child(t("updates.movedMissing")));
        }
        if self.delivery == Delivery::Idle {
            #[cfg(target_os = "macos")]
            if self.installed
                && self.moved == Moved::Confirmed
                && evb_updater::successor::own_bundle()
                    .is_ok_and(|path| path.parent() == Some(Path::new("/Applications")))
            {
                dialog = dialog.child(div().child(t("updates.movedSharedMac")));
            }
            if self.removable {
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
                                    view.removal_failed = true;
                                    view.removable = false;
                                    view.selected = None;
                                    cx.notify();
                                }
                            });
                        },
                    ));
                }
            }
        }
        if self.removal_failed {
            dialog = dialog.child(div().child(t("updates.movedRemoveFailed")));
        }
        if self.delivery == Delivery::Failed && self.installed {
            dialog = dialog.child(div().child(t("updates.movedOpenFailed")));
        }
        let requests = self.requests.clone();
        let open = move |_: &mut Window, _: &mut gpui::App| {
            let _ = requests.unbounded_send(Request::Open);
        };
        let sending = self.delivery == Delivery::Sending;
        if self.installed {
            dialog = dialog.button(
                DialogButton::primary(t("updates.movedOpenAction"), open).disabled(sending),
            );
        } else {
            dialog = dialog
                .button(DialogButton::secondary(t("common.retry"), open).disabled(sending))
                .button(DialogButton::primary(
                    t("updates.movedDownloadAction"),
                    |_, cx| cx.open_url(DOWNLOAD),
                ));
        }
        dialog
    }
}

#[cfg(any(target_os = "macos", all(test, unix)))]
fn private_bundle(bundle: &Path, home: &Path, shared: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let name = format!("{}.app", crate::version::NEXT_NAME);
    bundle == home.join("Applications").join(&name)
        && shared
            .join(name)
            .symlink_metadata()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        && bundle.symlink_metadata().is_ok_and(|meta| {
            // SAFETY: getuid has no arguments or failure case.
            meta.is_dir() && meta.uid() == unsafe { libc::getuid() }
        })
}

#[cfg(target_os = "macos")]
fn own_bundle() -> Option<PathBuf> {
    let bundle = evb_updater::successor::own_bundle().ok()?;
    private_bundle(&bundle, &dirs::home_dir()?, Path::new("/Applications")).then_some(bundle)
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

    #[cfg(unix)]
    #[test]
    fn farewell_never_trashes_a_shared_or_ambiguous_installation() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let shared = temp.path().join("Applications");
        let name = format!("{}.app", crate::version::NEXT_NAME);
        let mine = home.join("Applications").join(&name);
        let everyone = shared.join(name);
        fs::create_dir_all(&everyone).unwrap();
        assert!(!private_bundle(&everyone, &home, &shared));
        fs::create_dir_all(&mine).unwrap();
        assert!(!private_bundle(&mine, &home, &shared));
        fs::remove_dir(&everyone).unwrap();
        assert!(private_bundle(&mine, &home, &shared));
    }

    #[test]
    fn farewell_waits_for_the_owner_to_accept_files_and_combine() {
        use super::super::{Activation, Instance, file_url, instance::forward};
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("Stable");
        let paths = [temp.path().join("A #1.pdf"), temp.path().join("b.pdf")];
        assert!(
            forward(
                &profile,
                &paths,
                false,
                Some(&|| Err(io::ErrorKind::NotFound.into()))
            )
            .is_err()
        );
        assert!(!profile.exists());
        let (tx, mut rx) = mpsc::unbounded();
        let _owner = Instance::claim(&profile, &[], false, tx).unwrap().unwrap();
        for combine in [true, false] {
            forward(
                &profile,
                &paths,
                combine,
                Some(&|| panic!("already running")),
            )
            .unwrap();
            let urls = match rx.try_recv().unwrap() {
                Activation::Combine { combine: urls } if combine => urls,
                Activation::Urls(urls) if !combine => urls,
                _ => panic!("wrong activation"),
            };
            assert_eq!(
                urls.iter()
                    .filter_map(|url| file_url(url))
                    .collect::<Vec<_>>(),
                paths
            );
            assert!(rx.try_recv().is_err());
        }
        drop(rx);
        assert!(
            forward(
                &profile,
                &paths,
                false,
                Some(&|| panic!("already listening"))
            )
            .is_err()
        );
    }

    #[gpui::test]
    fn farewell_offers_the_download_and_retry_when_the_app_is_missing(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            ui::install(cx);
        });
        let (view, cx) = cx.add_window_view(|_, cx| Farewell {
            focus: cx.focus_handle(),
            moved: Moved::Confirmed,
            installed: false,
            removable: false,
            removal_failed: false,
            selected: None,
            delivery: Delivery::Idle,
            requests: mpsc::unbounded().0,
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
            assert!(shown("common.retry"));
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
