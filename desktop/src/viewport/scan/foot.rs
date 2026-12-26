//! The foot of the settings: the one button that starts a cleanup, what the workspace has to say
//! about it, and, after the press, its one progress bar and Cancel. It only shows what the review
//! owns (`Review::detecting`, `queued_run` and `run`). The bar stands where the button was and the
//! lines keep their room, so nothing moves when a cleanup starts or ends.
use super::{super::Viewer, text};
use crate::{
    jobs::eta,
    ocr::session::fill,
    scan::{
        preferences::{DOCUMENT_MAX_PAGES, NotStored},
        review::{Ended, RunEnd},
    },
    shell::{
        catalog::Strings,
        settings::Settings,
        status::{Message as _, Voice},
        theme::{KeyboardControl as _, Theme},
    },
    ui::{self, TooltipExt as _, tokens},
};
use gpui::{
    AnyElement, App, ClickEvent, Context, FontWeight, Hsla, Modifiers, MouseButton, Role,
    SharedString, Window, div, prelude::*, px, rgba, svg,
};
use serde_json::json;

/// The narrowest settings, at 100 %, that hold the button and its lines.
const COLUMN_MIN: f32 = 220.0;

/// What the button cleans: every page, or the pages chosen in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Scope {
    pub(super) selected: bool,
    /// The included pages among them.
    pub(super) pages: usize,
}

impl Scope {
    fn label(self, strings: &Strings) -> String {
        let key = if self.selected {
            "scanCleanup.cleanUpSelected"
        } else {
            "scanCleanup.cleanUpAll"
        };
        strings.count(key, self.pages)
    }
}

/// What the foot shows, read from the review.
enum State {
    Idle,
    Checking {
        done: u32,
        total: u32,
    },
    Ready {
        findings: usize,
    },
    CheckFailed,
    /// A cleanup was refused or failed: the interface key of why.
    Failed(&'static str),
    Running {
        serial: u64,
        filled: f32,
        step: &'static str,
        counts: Option<(u32, u32)>,
        left: Option<u64>,
        stopping: bool,
    },
}

impl Viewer {
    pub(super) fn scan_scope(&self, cx: &App) -> Scope {
        let total = self.scan_page_count();
        let selected = self.scan_selected_pages();
        let selected = Some(selected).filter(|pages| (2..total as usize).contains(&pages.len()));
        let options = self.scan_options(cx);
        let included = |page: &u32| !options.page(*page).excluded;
        Scope {
            selected: selected.is_some(),
            pages: match selected {
                Some(pages) => pages.iter().filter(|page| included(page)).count(),
                None => (1..=total).filter(included).count(),
            },
        }
    }

    /// Whether the foot runs below the whole workspace: the settings are no column of their own, or
    /// too thin a one for the interface size.
    pub(super) fn scan_foot_below(&self, cx: &App) -> bool {
        let scale = cx.global::<Settings>().active.scale();
        self.scan_narrow() || self.scan.settings_width < COLUMN_MIN * scale
    }

    fn scan_foot_state(&self, cx: &App) -> State {
        let Some(shared) = self.shared() else {
            return State::Idle;
        };
        let document = shared.read(cx);
        let scan = &document.scan;
        if let Some(run) = &scan.run {
            let (step, counts) = if run.stop.stopped() {
                ("scanCleanup.detectAll.canceling", None)
            } else if !run.converts() {
                (
                    "scanCleanup.activity.detail.normalizing",
                    Some((run.done, run.total)),
                )
            } else if run.done < run.total {
                (
                    "scanCleanup.activity.detail.rendering",
                    Some((run.done, run.total)),
                )
            } else {
                ("scanCleanup.activity.detail.assembling", None)
            };
            return State::Running {
                serial: run.serial,
                filled: scan.run_filled(),
                step,
                counts,
                left: Some(run)
                    .filter(|run| !run.stop.stopped())
                    .and_then(|run| run.estimate.left()),
                stopping: run.stop.stopped(),
            };
        }
        let checking = scan
            .detecting
            .as_ref()
            .filter(|detecting| !detecting.stop.stopped())
            .map(|detecting| (detecting.done, detecting.total));
        if let Some(run) = &scan.queued_run {
            return State::Running {
                serial: run.serial,
                filled: scan.run_filled(),
                step: "scanCleanup.start.step",
                counts: checking,
                left: scan
                    .detecting
                    .as_ref()
                    .and_then(|detecting| detecting.estimate.left()),
                stopping: false,
            };
        }
        let failed = self.scan.refused.or(match scan.ran {
            Some(RunEnd::Failed(key)) => Some(key),
            _ => None,
        });
        if let Some(key) = failed {
            State::Failed(key)
        } else if let Some((done, total)) = checking {
            State::Checking { done, total }
        } else if matches!(scan.ended(document.generation), Some(Ended::Failed(_))) {
            State::CheckFailed
        } else if scan.current(document.generation).is_some() {
            State::Ready {
                findings: self.scan_rail_displayed(cx).1.len(),
            }
        } else {
            State::Idle
        }
    }

    /// Shows the pages worth a look in the page list, and one of them on the stage.
    fn scan_show_findings(&mut self, cx: &mut Context<Self>) {
        let (_, flagged) = self.scan_rail_displayed(cx);
        self.scan.rail.needs_review_only = true;
        self.scan.rail.followed_page = 0;
        self.record(json!({"event": "scan-rail-filter", "needsReviewOnly": true}));
        if let Some(&first) = flagged.first()
            && !flagged.contains(&self.scan.page)
        {
            self.scan_select_page(first, Modifiers::none(), cx);
        }
        cx.notify();
    }

    fn scan_dismiss_failure(&mut self, cx: &mut Context<Self>) {
        self.scan.refused = None;
        if let Some(shared) = self.shared().cloned() {
            shared.update(cx, |document, cx| {
                if matches!(document.scan.ran, Some(RunEnd::Failed(_))) {
                    document.scan.ran = None;
                    cx.notify();
                }
            });
        }
        cx.notify();
    }

    /// The pressed control is gone once the cleanup starts or ends, so the workspace takes the
    /// keyboard from it.
    fn scan_foot_pressed(&self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(event, ClickEvent::Keyboard(_))
            && let Some(focus) = &self.scan.focus
        {
            window.focus(focus, cx);
        }
    }

    pub(super) fn scan_foot(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let settings = &cx.global::<Settings>().active;
        let (strings, scale) = (settings.strings.clone(), settings.scale());
        let palette = ui::contrast::palette(settings.dark);
        let primary_fg: Hsla = rgba(palette.primary_fg).into();
        let s = |v: f32| px(v * scale);
        let below = self.scan_foot_below(cx);
        let scope = self.scan_scope(cx);
        let state = self.scan_foot_state(cx);
        let loading = self.scan_loading(cx);
        let label = SharedString::from(scope.label(&strings));
        let line = s(tokens::TEXT_SIZE_KICKER * tokens::LINE_HEIGHT_BODY).ceil();

        // The button's own text gives the bar the same place.
        let place = div()
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .w_full()
            .min_h(s(tokens::CONTROL_HEIGHT_MD))
            .px(s(tokens::SPACE_6XL))
            .py(s(tokens::SPACE_SM))
            .gap(s(tokens::SPACE_SM))
            .border_1()
            .text_size(s(tokens::TEXT_SIZE_BODY_SM))
            .font_weight(FontWeight::MEDIUM);
        let icon = svg()
            .path("ph:play")
            .size(s(tokens::ICON_SIZE_XS))
            .flex_none()
            .text_color(primary_fg);
        let words = div().min_w_0().whitespace_normal().text_center();
        let command = if let State::Running { filled, .. } = &state {
            place
                .border_color(gpui::transparent_black())
                .child(icon.invisible())
                .child(words.invisible().child(label))
                .child(
                    div().absolute().inset_0().flex().items_center().child(
                        ui::ProgressBar::new(
                            "scan-progress",
                            text(cx, "scanCleanup.activity.title"),
                        )
                        .value(Some(*filled))
                        .variant(ui::ProgressBarVariant::Wide),
                    ),
                )
                .into_any_element()
        } else {
            let ready = scope.pages > 0 && !loading;
            let hover = theme.primary.opacity(0.90);
            let pressed = ui::pressed(hover, *theme);
            place
                .id("scan-run-button")
                .debug_selector(|| "scan-cleanup".into())
                .role(Role::Button)
                .aria_label(label.clone())
                .rounded(s(tokens::CONTROL_RADIUS))
                .border_color(theme.primary)
                .bg(theme.primary)
                .text_color(primary_fg)
                .when(ready, |el| {
                    el.keyboard_control(*theme)
                        .hover(move |style| style.bg(hover))
                        .active(move |style| style.bg(pressed))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, event, window, cx| {
                            viewer.scan_foot_pressed(event, window, cx);
                            let pages = scope.selected.then(|| viewer.scan_selected_pages());
                            viewer.scan_start_run(pages, cx);
                        }))
                })
                .when(!ready, |el| {
                    el.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .child(icon)
                .child(words.child(label))
                .into_any_element()
        };

        let quiet = |id: &'static str, voice: Voice, color: Hsla, words: String| {
            let words = SharedString::from(words);
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .message(voice, words.clone())
                .min_w_0()
                .text_color(color)
                .whitespace_normal()
                .child(words)
        };
        // A small command below the button, in the words' own size.
        let small = |id: &'static str, words: String| {
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .role(Role::Button)
                .aria_label(SharedString::from(words.clone()))
                .flex_none()
                .rounded(s(tokens::CONTROL_RADIUS))
                .text_color(theme.primary)
                .font_weight(FontWeight::MEDIUM)
                .map(ui::navigation_cursor)
                .keyboard_control(*theme)
                .hover(|style| style.underline())
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .child(words)
        };
        let copy = |voice| {
            quiet(
                "scan-start-copy",
                voice,
                theme.text,
                strings.text("scanCleanup.start.copy").to_owned(),
            )
        };
        let counted = |done: u32, total: u32| {
            fill(
                strings.text("scanCleanup.start.checking"),
                &[
                    ("done", strings.format_uint(done.into())),
                    ("total", strings.format_uint(total.into())),
                ],
            )
        };
        // The longest text of the usual states keeps its room in all of them.
        let total = self.scan_page_count();
        let room = [
            [
                strings.text("scanCleanup.start.copy").to_owned(),
                counted(total, total),
            ],
            [
                strings.text("scanCleanup.start.ready").to_owned(),
                strings.count("scanCleanup.start.worthALook", total as usize),
            ],
        ]
        .map(|words| {
            div()
                .col_start(1)
                .row_start(1)
                .min_w_0()
                .invisible()
                .children(words.map(|words| div().child(words)))
        });
        let lines = div()
            .col_start(1)
            .row_start(1)
            .flex()
            .flex_col()
            .items_start()
            .min_w_0();
        let lines = match state {
            // A quick load never flashes its words; the button waits from the start.
            _ if loading && self.scan_choices_loading.is_shown() => lines.child(quiet(
                "scan-start-loading",
                Voice::Status,
                theme.text,
                strings
                    .text("scanCleanup.runDisabled.loadingChoices")
                    .to_owned(),
            )),
            _ if scope.pages == 0 && !matches!(state, State::Running { .. }) => lines.child(quiet(
                "scan-start-empty",
                Voice::Status,
                theme.text,
                strings
                    .text("scanCleanup.runDisabled.noIncludedPages")
                    .to_owned(),
            )),
            State::Idle => lines.child(copy(Voice::Quiet)),
            State::Checking { done, total } => lines.child(copy(Voice::Quiet)).child(quiet(
                "scan-checking",
                Voice::Quiet,
                theme.muted,
                counted(done, total),
            )),
            State::Ready { findings } => lines
                .child(quiet(
                    "scan-ready",
                    Voice::Status,
                    theme.text,
                    strings.text("scanCleanup.start.ready").to_owned(),
                ))
                .when(findings > 0, |el| {
                    el.child(
                        small(
                            "scan-findings",
                            strings.count("scanCleanup.start.worthALook", findings),
                        )
                        .on_click(cx.listener(
                            |viewer, _: &ClickEvent, _, cx| viewer.scan_show_findings(cx),
                        )),
                    )
                }),
            State::CheckFailed => lines
                .child(quiet(
                    "scan-check-failed",
                    Voice::Alert,
                    theme.error,
                    strings.text("scanCleanup.detectAll.failed").to_owned(),
                ))
                .child(
                    small("scan-retry", strings.text("common.retry").to_owned()).on_click(
                        cx.listener(|viewer, event, window, cx| {
                            viewer.scan_foot_pressed(event, window, cx);
                            viewer.scan_toggle_detection(cx);
                        }),
                    ),
                ),
            State::Failed(key) => lines.child(
                div()
                    .flex()
                    .items_start()
                    .w_full()
                    .gap(s(tokens::SPACE_SM))
                    .child(
                        quiet(
                            "scan-run-failed",
                            Voice::Alert,
                            theme.error,
                            strings.text(key).to_owned(),
                        )
                        .flex_1(),
                    )
                    .child(
                        ui::IconButton::new("scan-dismiss-error", "ph:x", text(cx, "common.close"))
                            .size(s(tokens::CONTROL_HEIGHT_XS))
                            .icon_size(s(tokens::ICON_SIZE_XS))
                            .on_click({
                                let viewer = cx.entity();
                                move |_, _, cx| {
                                    viewer.update(cx, |viewer, cx| viewer.scan_dismiss_failure(cx));
                                }
                            }),
                    ),
            ),
            State::Running {
                serial,
                step,
                counts,
                left,
                stopping,
                ..
            } => {
                let counts = counts.map(|(done, total)| {
                    let counts = fill(
                        strings.text("scanCleanup.runCount"),
                        &[
                            ("completed", strings.format_uint(done.into())),
                            ("total", strings.format_uint(total.into())),
                        ],
                    );
                    eta::with_time(counts, left, &strings)
                });
                let counts = counts.or_else(|| left.map(|left| eta::phrase(left, &strings)));
                let cancel = strings.text("scanCleanup.cancel").to_owned();
                lines.child(
                    div()
                        .flex()
                        .items_start()
                        .justify_between()
                        .w_full()
                        .gap(s(tokens::SPACE_3XL))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                // Only a new step is spoken, never a count.
                                .child(quiet(
                                    "scan-step",
                                    Voice::Status,
                                    theme.text,
                                    strings.text(step).to_owned(),
                                ))
                                .children(counts.map(|counts| {
                                    quiet("scan-counts", Voice::Quiet, theme.muted, counts)
                                })),
                        )
                        .child(
                            div()
                                .id("scan-stoprun")
                                .debug_selector(|| "scan-stoprun".into())
                                .role(Role::Button)
                                .aria_label(SharedString::from(cancel))
                                .flex()
                                .flex_none()
                                .items_center()
                                .h(s(tokens::CONTROL_HEIGHT_SM))
                                .px(s(tokens::SPACE_6XL))
                                .rounded(s(tokens::CONTROL_RADIUS))
                                .border_1()
                                .border_color(theme.strong_border)
                                .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.strong)
                                .when(!stopping, |el| {
                                    let hover = theme.hover;
                                    el.keyboard_control(*theme)
                                        .hover(move |style| style.bg(hover))
                                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                                            window.prevent_default()
                                        })
                                        .on_click(cx.listener(move |viewer, event, window, cx| {
                                            viewer.scan_foot_pressed(event, window, cx);
                                            viewer.scan_stop_run(serial, cx);
                                        }))
                                })
                                .when(stopping, |el| {
                                    el.opacity(tokens::OPACITY_DISABLED)
                                        .a11y_synthetic_children(|tree| {
                                            tree.parent_node().set_disabled()
                                        })
                                })
                                .child(text(cx, "common.cancel")),
                        ),
                )
            }
        };

        let lines = lines.when_some(
            self.shared()
                .and_then(|shared| shared.read(cx).scan.not_stored),
            |lines, reason| {
                let key = match reason {
                    NotStored::FileChanged => "scanCleanup.choicesNotStored.fileChanged",
                    NotStored::TooManyPages => "scanCleanup.choicesNotStored.tooManyPages",
                    NotStored::Failed => "scanCleanup.choicesNotStored.failed",
                };
                let detail = fill(
                    strings.text(key),
                    &[("max", DOCUMENT_MAX_PAGES.to_string())],
                );
                lines.child(
                    quiet(
                        "scan-choices-not-saved",
                        Voice::Status,
                        theme.muted,
                        strings
                            .text("scanCleanup.choicesNotStored.title")
                            .to_owned(),
                    )
                    .app_tooltip(detail, ""),
                )
            },
        );

        let lines = div()
            .grid()
            .grid_cols(1)
            .w_full()
            .min_w_0()
            .text_size(s(tokens::TEXT_SIZE_KICKER))
            .line_height(line)
            .children(room)
            .child(lines);

        div()
            .id("scan-foot")
            .debug_selector(|| "scan-foot".into())
            .flex()
            .flex_none()
            .w_full()
            .min_w_0()
            .px(s(tokens::SPACE_12XL + tokens::SPACE_3XL))
            .py(s(tokens::SPACE_7XL))
            .gap(s(tokens::SPACE_3XL))
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.chrome)
            .map(|el| {
                if below {
                    el.gap(s(tokens::SPACE_7XL))
                        .child(div().flex_1().min_w_0().child(command))
                        .child(div().flex_1().min_w_0().child(lines))
                } else {
                    el.flex_col().child(command).child(lines)
                }
            })
            .into_any_element()
    }
}
