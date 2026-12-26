//! The single top toolbar of Scan Cleanup: Back, title, honest middle state, the
//! Original / Cleaned switch, the one primary action (replaced in place by Stop while
//! running), and a hairline progress bar along the lower edge.
//!
//! Only shows what the review owns (`Review::detecting`, `queued_run`, and `run`).
//! The primary button keeps its exact width and slot across idle, checking, and running
//! so nothing shifts when cleanup starts or ends.
use super::{super::Viewer, PreviewViewMode, text};
use crate::{
    jobs::eta,
    ocr::session::fill,
    scan::review::{Ended, RunEnd},
    shell::{
        catalog::Strings,
        settings::Settings,
        status::{Message as _, Voice},
        theme::{KeyboardControl as _, Theme},
    },
    ui::{
        self, ControlStates as _, ProgressBar, ProgressBarVariant, SegmentOption, SegmentedControl,
        TooltipExt as _, tokens,
    },
};
use gpui::{
    AnyElement, App, ClickEvent, Context, FontWeight, Hsla, Modifiers, MouseButton, Pixels, Role,
    SharedString, TextStyle, Window, div, prelude::*, px, relative, rgba, svg,
};
use serde_json::json;

/// What the primary button cleans: every included page, or the included pages chosen in the rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Scope {
    pub(super) selected: bool,
    /// The included pages among them.
    pub(super) pages: usize,
}

impl Scope {
    pub(super) fn label(self, strings: &Strings) -> String {
        let key = if self.selected {
            "scanCleanup.cleanUpSelected"
        } else {
            "scanCleanup.cleanUpAll"
        };
        strings.count(key, self.pages)
    }
}

/// What the top toolbar reports, read from the review.
enum TopBarState {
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
        counts: Option<String>,
        left: Option<u64>,
        stopping: bool,
    },
}

fn measure_text(
    window: &Window,
    text: &str,
    font_family: impl Into<SharedString>,
    font_size: Pixels,
    weight: FontWeight,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let style = TextStyle {
        font_family: font_family.into(),
        font_weight: weight,
        ..Default::default()
    };
    let run = style.to_run(text.len());
    f32::from(
        window
            .text_system()
            .shape_line(text.to_owned().into(), font_size, &[run], None)
            .width,
    )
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

    fn scan_top_bar_state(&self, strings: &Strings, cx: &App) -> TopBarState {
        let Some(shared) = self.shared() else {
            return TopBarState::Idle;
        };
        let document = shared.read(cx);
        let scan = &document.scan;
        let pages = |(done, total): (u32, u32)| {
            fill(
                strings.text("scanCleanup.runCount"),
                &[
                    ("completed", strings.format_uint(done.into())),
                    ("total", strings.format_uint(total.into())),
                ],
            )
        };
        if let Some(run) = &scan.run {
            let (step, counts) = if run.stop.stopped() {
                ("scanCleanup.detectAll.canceling", None)
            } else if !run.converts() {
                let counts = if run.copying() {
                    strings.format_percent(run.done.into())
                } else {
                    pages((run.done, run.total))
                };
                ("scanCleanup.activity.detail.normalizing", Some(counts))
            } else if run.done < run.total {
                (
                    "scanCleanup.activity.detail.rendering",
                    Some(pages((run.done, run.total))),
                )
            } else {
                ("scanCleanup.activity.detail.assembling", None)
            };
            return TopBarState::Running {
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
            return TopBarState::Running {
                serial: run.serial,
                filled: scan.run_filled(),
                step: "scanCleanup.start.step",
                counts: checking.map(pages),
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
            TopBarState::Failed(key)
        } else if let Some((done, total)) = checking {
            TopBarState::Checking { done, total }
        } else if matches!(scan.ended(document.generation), Some(Ended::Failed(_))) {
            TopBarState::CheckFailed
        } else if scan.current(document.generation).is_some() {
            TopBarState::Ready {
                findings: self.scan_rail_displayed(cx).1.len(),
            }
        } else {
            TopBarState::Idle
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
    fn scan_action_pressed(&self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(event, ClickEvent::Keyboard(_))
            && let Some(focus) = &self.scan.focus
        {
            window.focus(focus, cx);
        }
    }

    pub(super) fn scan_toolbar(
        &mut self,
        width: Pixels,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Keep the switch in the toolbar and the stage in the workspace in lockstep on the frame
        // the initial preview settles.
        self.scan_maybe_auto_switch_to_cleaned(cx);

        let settings = &cx.global::<Settings>().active;
        let (strings, scale, dark) = (settings.strings.clone(), settings.scale(), settings.dark);
        let palette = ui::contrast::palette(dark);
        let primary_fg: Hsla = rgba(palette.primary_fg).into();
        let s = |v: f32| px(v * scale);

        let options = self.scan_options(cx);
        let scope = self.scan_scope(cx);
        let state = self.scan_top_bar_state(&strings, cx);
        let loading = self.scan_loading(cx);

        let back_label = strings.text("common.back").to_owned();
        let title_text = strings.text("scanCleanup.workspaceTitle").to_owned();
        let primary_label = SharedString::from(scope.label(&strings));
        let stop_label = SharedString::from(strings.text("scanCleanup.stop").to_owned());
        let orig_label = strings.text("scanCleanup.preview.original").to_owned();
        let cleaned_label = strings.text("scanCleanup.preview.cleaned").to_owned();

        // Measure exact localized widths so the middle status gives way first, then the title,
        // while Back, Original | Cleaned, and the primary button remain visible and unclipped.
        let avail_w = {
            let w = f32::from(width);
            if w > 0.0 {
                w
            } else {
                let pane = f32::from(self.pane.width);
                if pane > 0.0 { pane } else { 1400.0 * scale }
            }
        };
        let ui_font = SharedString::from(ui::FONT);
        let display_font = ui::display_font(cx);
        let body_sm = s(tokens::TEXT_SIZE_BODY_SM);
        let title_sz = s(tokens::TEXT_SIZE_TITLE_LG);

        let back_icon_w = tokens::CONTROL_HEIGHT_SM * scale;
        let back_full_w = tokens::SPACE_3XL * scale * 2.0
            + tokens::CONTROL_ICON_SM * scale
            + tokens::SPACE_SM * scale
            + measure_text(
                window,
                &back_label,
                ui_font.clone(),
                body_sm,
                FontWeight::MEDIUM,
            )
            + 6.0 * scale;
        let title_w = measure_text(
            window,
            &title_text,
            display_font,
            title_sz,
            FontWeight::NORMAL,
        ) + 6.0 * scale;
        let seg_pad = tokens::SPACE_3XL * scale * 2.0 + 8.0 * scale;
        let switch_w = if options.preserve_original_quality {
            0.0
        } else {
            measure_text(
                window,
                &orig_label,
                ui_font.clone(),
                body_sm,
                FontWeight::SEMIBOLD,
            ) + seg_pad
                + measure_text(
                    window,
                    &cleaned_label,
                    ui_font.clone(),
                    body_sm,
                    FontWeight::SEMIBOLD,
                )
                + seg_pad
                + 4.0
        };
        let primary_btn_w = tokens::SPACE_6XL * scale * 2.0
            + tokens::ICON_SIZE_XS * scale
            + tokens::SPACE_SM * scale
            + measure_text(
                window,
                &primary_label,
                ui_font.clone(),
                body_sm,
                FontWeight::MEDIUM,
            )
            + 8.0 * scale;
        let stop_btn_w = tokens::SPACE_6XL * scale * 2.0
            + measure_text(window, &stop_label, ui_font, body_sm, FontWeight::MEDIUM)
            + 8.0 * scale;
        let action_w = primary_btn_w.max(stop_btn_w);

        let bar_px = tokens::SPACE_7XL * scale;
        let gap = tokens::SPACE_5XL * scale;
        let right_full_w = if switch_w > 0.0 {
            switch_w + gap + action_w
        } else {
            action_w
        };
        let compact_back = bar_px * 2.0 + back_full_w + 2.0 * gap + right_full_w > avail_w;
        let back_w = if compact_back {
            back_icon_w
        } else {
            back_full_w
        };
        let show_switch = !options.preserve_original_quality
            && (bar_px * 2.0 + back_w + 2.0 * gap + switch_w + gap + action_w <= avail_w);
        let right_w = if show_switch {
            switch_w + gap + action_w
        } else {
            action_w
        };
        let show_title = !compact_back
            && (bar_px * 2.0 + back_w + gap + title_w + 2.0 * gap + right_w <= avail_w);
        let middle_min_w = 120.0 * scale;
        let show_middle = show_title
            && (bar_px * 2.0 + back_w + gap + title_w + 2.0 * gap + middle_min_w + right_w
                <= avail_w);

        // Left group: Back + title (when room allows).
        let back_btn = div()
            .id("scan-back")
            .debug_selector(|| "scan-back".into())
            .role(Role::Button)
            .aria_label(SharedString::from(back_label.clone()))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(s(tokens::CONTROL_HEIGHT_SM))
            .when(compact_back, |el| {
                el.w(s(tokens::CONTROL_HEIGHT_SM))
                    .app_tooltip(back_label.clone(), "")
            })
            .when(!compact_back, |el| {
                el.px(s(tokens::SPACE_3XL)).gap(s(tokens::SPACE_SM))
            })
            .rounded(s(tokens::TOOLBAR_BUTTON_RADIUS))
            .border_1()
            .border_color(gpui::transparent_black())
            .text_size(body_sm)
            .line_height(relative(tokens::LINE_HEIGHT_TEXT))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text)
            .whitespace_nowrap()
            .map(ui::navigation_cursor)
            .keyboard_control(*theme)
            .control_states(theme.bar, false)
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                viewer.close_scan(window, cx);
            }))
            .child(
                svg()
                    .path("ph:caret-left")
                    .size(s(tokens::CONTROL_ICON_SM))
                    .flex_none()
                    .text_color(theme.muted),
            )
            .when(!compact_back, |el| el.child(back_label));

        let left_group = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(s(tokens::SPACE_5XL))
            .child(back_btn)
            .when(show_title, |el| {
                el.child(
                    div()
                        .id("scan-title")
                        .debug_selector(|| "scan-title".into())
                        .flex_none()
                        .font_family(display_font)
                        .text_size(title_sz)
                        .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme.text)
                        .whitespace_nowrap()
                        .child(title_text),
                )
            });

        // Middle status: honest progress, exact page count, findings link, or refusal/error.
        // Interactive middle actions carry `tab_index(1)` inside the toolbar's `tab_group()` so
        // Tab always visits Back -> Original | Cleaned -> primary button first.
        let quiet = |id: &'static str, voice: Voice, color: Hsla, words: String| {
            let full = words.clone();
            let words = SharedString::from(words);
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .message(voice, words.clone())
                .min_w_0()
                .text_color(color)
                .truncate()
                .app_tooltip(full, "")
                .child(words)
        };
        let middle_action = |id: &'static str, words: String| {
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .role(Role::Button)
                .aria_label(SharedString::from(words.clone()))
                .flex_none()
                .rounded(s(tokens::CONTROL_RADIUS))
                .text_color(theme.primary)
                .font_weight(FontWeight::MEDIUM)
                .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                .whitespace_nowrap()
                .map(ui::navigation_cursor)
                .keyboard_control(*theme)
                .tab_index(1)
                .hover(|style| style.underline())
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .child(words)
        };

        let exact_count = self.scan_exact_output_counts(cx).map(|(input, output)| {
            fill(
                strings.text("scanCleanup.estimateExact"),
                &[
                    ("input", strings.format_uint(input.into())),
                    ("output", strings.format_uint(output.into())),
                ],
            )
        });

        let middle_content: Option<AnyElement> = if !show_middle {
            None
        } else if loading && self.scan_choices_loading.is_shown() {
            Some(
                quiet(
                    "scan-start-loading",
                    Voice::Status,
                    theme.muted,
                    strings
                        .text("scanCleanup.runDisabled.loadingChoices")
                        .to_owned(),
                )
                .into_any_element(),
            )
        } else {
            match &state {
                TopBarState::Failed(key) => Some(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .min_w_0()
                        .max_w_full()
                        .gap(s(tokens::SPACE_SM))
                        .child(quiet(
                            "scan-run-failed",
                            Voice::Alert,
                            theme.error,
                            strings.text(key).to_owned(),
                        ))
                        .child(
                            div()
                                .flex_none()
                                .tab_group()
                                .tab_index(1)
                                .tab_stop(false)
                                .child(
                                    ui::IconButton::new(
                                        "scan-dismiss-error",
                                        "ph:x",
                                        text(cx, "common.close"),
                                    )
                                    .size(s(tokens::CONTROL_HEIGHT_XS))
                                    .icon_size(s(tokens::ICON_SIZE_XS))
                                    .on_click({
                                        let viewer = cx.entity();
                                        move |_, _, cx| {
                                            viewer.update(cx, |viewer, cx| {
                                                viewer.scan_dismiss_failure(cx);
                                            });
                                        }
                                    }),
                                ),
                        )
                        .into_any_element(),
                ),
                TopBarState::Running {
                    step, counts, left, ..
                } => {
                    let counts = counts
                        .clone()
                        .map(|counts| eta::with_time(counts, *left, &strings))
                        .or_else(|| left.map(|left| eta::phrase(left, &strings)));
                    let step_text = strings.text(step).to_owned();
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .min_w_0()
                            .max_w_full()
                            .gap(s(tokens::SPACE_SM))
                            .child(quiet("scan-step", Voice::Status, theme.text, step_text))
                            .when_some(counts, |el, counts| {
                                el.child(div().flex_none().text_color(theme.dimmed).child("·"))
                                    .child(quiet("scan-counts", Voice::Quiet, theme.muted, counts))
                            })
                            .into_any_element(),
                    )
                }
                TopBarState::CheckFailed => Some(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .min_w_0()
                        .max_w_full()
                        .gap(s(tokens::SPACE_SM))
                        .child(quiet(
                            "scan-check-failed",
                            Voice::Alert,
                            theme.error,
                            strings.text("scanCleanup.detectAll.failed").to_owned(),
                        ))
                        .child(
                            middle_action("scan-retry", strings.text("common.retry").to_owned())
                                .on_click(cx.listener(|viewer, event, window, cx| {
                                    viewer.scan_action_pressed(event, window, cx);
                                    viewer.scan_toggle_detection(cx);
                                })),
                        )
                        .into_any_element(),
                ),
                _ if scope.pages == 0 => Some(
                    quiet(
                        "scan-start-empty",
                        Voice::Status,
                        theme.muted,
                        strings
                            .text("scanCleanup.runDisabled.noIncludedPages")
                            .to_owned(),
                    )
                    .into_any_element(),
                ),
                TopBarState::Checking { done, total } => {
                    let checking = fill(
                        strings.text("scanCleanup.start.checking"),
                        &[
                            ("done", strings.format_uint((*done).into())),
                            ("total", strings.format_uint((*total).into())),
                        ],
                    );
                    Some(
                        quiet("scan-checking", Voice::Quiet, theme.muted, checking)
                            .into_any_element(),
                    )
                }
                TopBarState::Ready { findings } => {
                    if exact_count.is_none() && *findings == 0 {
                        None
                    } else {
                        let has_count = exact_count.is_some();
                        Some(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .min_w_0()
                                .max_w_full()
                                .gap(s(tokens::SPACE_SM))
                                .when_some(exact_count, |el, count| {
                                    el.child(quiet("scan-status", Voice::Quiet, theme.muted, count))
                                })
                                .when(*findings > 0, |el| {
                                    el.when(has_count, |el| {
                                        el.child(
                                            div().flex_none().text_color(theme.dimmed).child("·"),
                                        )
                                    })
                                    .child(
                                        middle_action(
                                            "scan-findings",
                                            strings
                                                .count("scanCleanup.start.worthALook", *findings),
                                        )
                                        .on_click(
                                            cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                                viewer.scan_show_findings(cx);
                                            }),
                                        ),
                                    )
                                })
                                .into_any_element(),
                        )
                    }
                }
                TopBarState::Idle => exact_count.map(|count| {
                    quiet("scan-status", Voice::Quiet, theme.muted, count).into_any_element()
                }),
            }
        };

        let middle_slot = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .text_size(s(tokens::TEXT_SIZE_KICKER))
            .line_height(relative(tokens::LINE_HEIGHT_TEXT))
            .children(middle_content);

        // Right cluster: Original | Cleaned switch + stable-width primary button / Stop slot.
        let effective_view_mode = if self.scan_showing_original(&options) {
            PreviewViewMode::Original
        } else {
            self.scan.preview_view_mode
        };
        let mode_entity = cx.entity();
        let switch = show_switch.then(|| {
            div()
                .id("scan-preview-comparison")
                .debug_selector(|| "scan-preview-comparison".into())
                .flex_none()
                .app_tooltip(
                    strings
                        .text("scanCleanup.preview.comparisonHint")
                        .to_owned(),
                    "",
                )
                .child(
                    SegmentedControl::new(
                        "scan-preview-view-mode",
                        strings.text("scanCleanup.preview.comparison").to_owned(),
                        vec![
                            SegmentOption::new(PreviewViewMode::Original, orig_label),
                            SegmentOption::new(PreviewViewMode::Cleaned, cleaned_label),
                        ],
                        effective_view_mode,
                    )
                    .on_change(move |mode, _, cx| {
                        mode_entity.update(cx, |viewer, cx| {
                            viewer.scan.auto_switch_to_cleaned = false;
                            viewer.scan_cancel_drag();
                            viewer.scan.preview_view_mode = mode;
                            viewer.scan.crop_focus = None;
                            if mode == PreviewViewMode::Original {
                                viewer.scan.compare_original_held = false;
                            }
                            cx.notify();
                        });
                    }),
                )
        });

        let action_sizer = |with_icon: bool, label: SharedString| {
            div()
                .col_start(1)
                .row_start(1)
                .flex()
                .items_center()
                .justify_center()
                .h(s(tokens::CONTROL_HEIGHT_SM))
                .px(s(tokens::SPACE_6XL))
                .gap(s(tokens::SPACE_SM))
                .border_1()
                .border_color(gpui::transparent_black())
                .text_size(body_sm)
                .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                .font_weight(FontWeight::MEDIUM)
                .whitespace_nowrap()
                .invisible()
                .when(with_icon, |el| {
                    el.child(
                        svg()
                            .path("ph:play")
                            .size(s(tokens::ICON_SIZE_XS))
                            .flex_none(),
                    )
                })
                .child(label)
        };

        let action_button: AnyElement = if let TopBarState::Running {
            serial, stopping, ..
        } = state
        {
            let cancel = strings.text("scanCleanup.cancel").to_owned();
            div()
                .col_start(1)
                .row_start(1)
                .id("scan-stoprun")
                .debug_selector(|| "scan-stoprun".into())
                .role(Role::Button)
                .aria_label(SharedString::from(cancel))
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .h(s(tokens::CONTROL_HEIGHT_SM))
                .px(s(tokens::SPACE_6XL))
                .rounded(s(tokens::CONTROL_RADIUS))
                .border_1()
                .border_color(theme.strong_border)
                .bg(theme.chrome)
                .text_size(body_sm)
                .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.strong)
                .whitespace_nowrap()
                .when(!stopping, |el| {
                    el.keyboard_control(*theme)
                        .control_states(theme.raised, false)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, event, window, cx| {
                            viewer.scan_action_pressed(event, window, cx);
                            viewer.scan_stop_run(serial, cx);
                        }))
                })
                .when(stopping, |el| {
                    el.opacity(tokens::OPACITY_DISABLED)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .child(stop_label.clone())
                .into_any_element()
        } else {
            let ready = scope.pages > 0 && !loading;
            let hover = theme.primary.opacity(0.90);
            div()
                .col_start(1)
                .row_start(1)
                .id("scan-run-button")
                .debug_selector(|| "scan-cleanup".into())
                .role(Role::Button)
                .aria_label(primary_label.clone())
                .app_tooltip(strings.text("scanCleanup.start.copy").to_owned(), "")
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .h(s(tokens::CONTROL_HEIGHT_SM))
                .px(s(tokens::SPACE_6XL))
                .gap(s(tokens::SPACE_SM))
                .rounded(s(tokens::CONTROL_RADIUS))
                .border_1()
                .border_color(theme.primary)
                .bg(theme.primary)
                .text_color(primary_fg)
                .text_size(body_sm)
                .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                .font_weight(FontWeight::MEDIUM)
                .whitespace_nowrap()
                .when(ready, |el| {
                    el.keyboard_control(*theme)
                        .hover(move |style| style.bg(hover))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, event, window, cx| {
                            viewer.scan_action_pressed(event, window, cx);
                            let pages = scope.selected.then(|| viewer.scan_selected_pages());
                            viewer.scan_start_run(pages, cx);
                        }))
                })
                .when(!ready, |el| {
                    el.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .child(
                    svg()
                        .path("ph:play")
                        .size(s(tokens::ICON_SIZE_XS))
                        .flex_none()
                        .text_color(primary_fg),
                )
                .child(primary_label.clone())
                .into_any_element()
        };

        let action_slot = div()
            .grid()
            .grid_cols(1)
            .flex_none()
            .child(action_sizer(true, primary_label))
            .child(action_sizer(false, stop_label))
            .child(action_button);

        let right_group = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(s(tokens::SPACE_5XL))
            .children(switch)
            .child(action_slot);

        let edge_progress: Option<AnyElement> = match state {
            TopBarState::Running { filled, .. } => Some(
                div()
                    .id("scan-progress-edge")
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .child(
                        ProgressBar::new("scan-progress", text(cx, "scanCleanup.activity.title"))
                            .value(Some(filled))
                            .variant(ProgressBarVariant::Edge),
                    )
                    .into_any_element(),
            ),
            TopBarState::Checking { done, total } => {
                let ratio = if total == 0 {
                    0.0
                } else {
                    (done as f32 / total as f32).clamp(0.0, 1.0)
                };
                Some(
                    div()
                        .id("scan-check-progress-edge")
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .child(
                            ProgressBar::new(
                                "scan-check-progress",
                                strings.text("scanCleanup.activity.step.detect").to_owned(),
                            )
                            .value(Some(ratio))
                            .variant(ProgressBarVariant::Edge),
                        )
                        .into_any_element(),
                )
            }
            _ => None,
        };

        div()
            .id("scan-toolbar")
            .debug_selector(|| "scan-toolbar".to_owned())
            .role(Role::Toolbar)
            .aria_label(SharedString::from(
                strings.text("scanCleanup.workspaceTitle").to_owned(),
            ))
            .tab_group()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(s(tokens::SPACE_5XL))
            .h(px((crate::viewport::TOOLBAR * scale).round()))
            .px(s(tokens::SPACE_7XL))
            .bg(theme.chrome)
            .border_b_1()
            .border_color(theme.border)
            .child(left_group)
            .child(middle_slot)
            .child(right_group)
            .children(edge_progress)
            .into_any_element()
    }
}
