//! Save Log period-picker dialog: lets the reader choose how much of the
//! diagnostic log to export while computing sizes in the background without
//! holding up opening the dialog.

use super::{Dialog, Panel, Viewer};
use crate::{
    app_log::{self, Period, PeriodOverview},
    local_time,
    shell::{
        catalog::{LANGUAGES, Strings},
        settings::Settings,
        theme::Theme,
    },
    ui::{self, DialogButton, Kept, RadioCard, RadioCardGroup, RadioCardVariant, tokens},
    workspace::session,
};
use gpui::{
    AnyElement, App, Context, Hsla, KeyDownEvent, SharedString, Window, div, prelude::*, px,
    relative, rgba, svg,
};

pub(super) struct SaveLogDialog {
    pub(super) period: Period,
    pub(super) now: jiff::Timestamp,
    pub(super) started_at: jiff::Timestamp,
    pub(super) measured: Kept<u64, Option<PeriodOverview>>,
    pub(super) footer_selected: Option<usize>,
    scroll: gpui::ScrollHandle,
}

impl SaveLogDialog {
    pub(super) fn new(now: jiff::Timestamp, started_at: jiff::Timestamp) -> Self {
        Self {
            period: Period::Session,
            now,
            started_at,
            measured: Kept::new(),
            footer_selected: None,
            scroll: gpui::ScrollHandle::new(),
        }
    }

    pub(super) fn overview(&self) -> Option<&PeriodOverview> {
        self.measured.shown().and_then(Option::as_ref)
    }

    #[cfg(test)]
    pub(super) fn set_overview_for_test(&mut self, overview: PeriodOverview) {
        self.measured.set_ready(1, Some(overview));
    }
}

fn format_timestamp(ts: jiff::Timestamp, language: usize) -> String {
    match local_time::local_datetime(ts.as_millisecond()) {
        Some(dt) => local_time::format(dt, language),
        None => ts.to_string(),
    }
}

/// Colours for the 20 MB limit warning note: amber accent in standard themes
/// (never red `theme.error`) and solid 1.0-opacity surfaces/borders in High Contrast.
pub(super) fn limit_note_colors(dark: bool, high_contrast: bool) -> (Hsla, Hsla, Hsla, Hsla) {
    let theme = Theme::new(dark);
    let palette = crate::ui::contrast::palette(dark);
    if high_contrast {
        (theme.overlay, theme.border, theme.text, theme.text)
    } else {
        let amber: Hsla = rgba(palette.warning).into();
        (amber.opacity(0.10), amber.opacity(0.35), amber, theme.text)
    }
}

fn period_card(
    period: Period,
    now: jiff::Timestamp,
    started_at: jiff::Timestamp,
    overview: Option<&PeriodOverview>,
    waiting_shown: bool,
    strings: &Strings,
) -> RadioCard<Period> {
    let summary = overview.map(|o| o.get(period));
    let lang = strings.language;
    let (title, description) = match period {
        Period::Session => (
            strings.text("saveLog.sinceStart").to_owned(),
            strings
                .text("saveLog.sinceDate")
                .replace("{date}", &format_timestamp(started_at, lang)),
        ),
        Period::Last24Hours => {
            let cutoff = period.cutoff(now).expect("Last24Hours has cutoff");
            (
                strings.text("saveLog.last24Hours").to_owned(),
                strings
                    .text("saveLog.fromDate")
                    .replace("{date}", &format_timestamp(cutoff, lang)),
            )
        }
        Period::Last7Days => {
            let cutoff = period.cutoff(now).expect("Last7Days has cutoff");
            (
                strings.text("saveLog.last7Days").to_owned(),
                strings
                    .text("saveLog.fromDate")
                    .replace("{date}", &format_timestamp(cutoff, lang)),
            )
        }
        Period::All => {
            if summary.is_some_and(|s| s.truncated) {
                let desc = match summary.and_then(|s| s.written_from) {
                    Some(ts) => strings
                        .text("saveLog.fromDate")
                        .replace("{date}", &format_timestamp(ts, lang)),
                    None => strings.text("saveLog.limitNote").to_owned(),
                };
                (strings.text("saveLog.newest20Mb").to_owned(), desc)
            } else {
                let desc = match summary.and_then(|s| s.earliest) {
                    Some(ts) => strings
                        .text("saveLog.fromDate")
                        .replace("{date}", &format_timestamp(ts, lang)),
                    None => strings.text("saveLog.everythingKeptHint").to_owned(),
                };
                (strings.text("saveLog.everythingKept").to_owned(), desc)
            }
        }
    };

    let mut card = RadioCard::new(period, title).description(description);
    if let Some(summary) = summary {
        card = card.size_text(strings.format_log_bytes(summary.text.len() as u64));
    } else if waiting_shown {
        card = card.size_text(strings.text("saveLog.calculatingSize").to_owned());
    }
    card
}

impl Viewer {
    pub(crate) fn open_save_log_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.controls.dialog.is_some() || self.converting() {
            return;
        }
        let now = app_log::now_millis();
        let started_at = app_log::started_at();
        let gpu = crate::task_manager::gpu_info(window);
        let graphics = format!("adapter={:?} driver={:?}", gpu.0, gpu.1);
        let language = LANGUAGES[cx.global::<Settings>().active.strings.language].0;
        #[cfg(test)]
        let test_log = session::test_log(cx);
        self.show_panel(
            Panel::SaveLog(Box::new(SaveLogDialog::new(now, started_at))),
            window,
            cx,
        );
        if let Some(Dialog {
            panel: Panel::SaveLog(dialog),
            ..
        }) = &mut self.controls.dialog
        {
            let _ = dialog.measured.load(
                1,
                cx,
                |viewer| match viewer.controls.dialog.as_mut().map(|d| &mut d.panel) {
                    Some(Panel::SaveLog(dialog)) => Some(&mut dialog.measured),
                    _ => None,
                },
                move || {
                    #[cfg(test)]
                    if let Some((dir, session_pid)) = &test_log {
                        return app_log::measure_periods_for_dir(
                            dir,
                            *session_pid,
                            language,
                            &graphics,
                            now,
                        );
                    }
                    app_log::measure_periods(language, &graphics, now)
                },
                |_, _, result, _| result.ok(),
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn set_save_log_overview_for_test(
        &mut self,
        overview: PeriodOverview,
        cx: &mut Context<Self>,
    ) {
        if let Some(Dialog {
            panel: Panel::SaveLog(dialog),
            ..
        }) = &mut self.controls.dialog
        {
            dialog.set_overview_for_test(overview);
            cx.notify();
        }
    }

    pub(super) fn save_log_select_period(&mut self, period: Period, cx: &mut Context<Self>) {
        if let Some(Dialog {
            panel: Panel::SaveLog(dialog),
            ..
        }) = &mut self.controls.dialog
        {
            dialog.period = period;
            dialog.footer_selected = None;
            cx.notify();
        }
    }

    pub(super) fn submit_save_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(
            self.controls.dialog.as_ref().map(|d| &d.panel),
            Some(Panel::SaveLog(_))
        ) {
            return;
        }
        if let Some(Dialog {
            panel: Panel::SaveLog(dialog),
            previous,
            ..
        }) = self.controls.dialog.take()
        {
            window.focus(&previous, cx);
            let period = dialog.period;
            let measured = dialog
                .measured
                .current()
                .and_then(Option::as_ref)
                .map(|overview| overview.get(period).text.clone());
            cx.notify();
            session::save_log_for_period(period, dialog.now, measured, cx);
        }
    }

    pub(super) fn save_log_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        if m.control || m.platform || m.alt {
            return true;
        }
        let Some(Dialog {
            panel: Panel::SaveLog(dialog),
            ..
        }) = &mut self.controls.dialog
        else {
            return true;
        };
        match key {
            "escape" if !event.is_held && !m.modified() => {
                self.dismiss(window, cx);
            }
            "up" | "down" if !m.modified() => {
                let len = Period::ALL.len();
                let current = Period::ALL
                    .iter()
                    .position(|p| *p == dialog.period)
                    .unwrap_or(0);
                let next = if key == "up" {
                    (current + len - 1) % len
                } else {
                    (current + 1) % len
                };
                dialog.period = Period::ALL[next];
                dialog.footer_selected = None;
                cx.notify();
            }
            "home" | "end" if !m.modified() => {
                dialog.period = if key == "home" {
                    Period::ALL[0]
                } else {
                    Period::ALL[Period::ALL.len() - 1]
                };
                dialog.footer_selected = None;
                cx.notify();
            }
            "left" | "right" if !m.modified() => {
                if let Some(selected) = dialog.footer_selected {
                    dialog.footer_selected = Some(if selected == 0 { 1 } else { 0 });
                } else {
                    let len = Period::ALL.len();
                    let current = Period::ALL
                        .iter()
                        .position(|p| *p == dialog.period)
                        .unwrap_or(0);
                    let next = if key == "left" {
                        (current + len - 1) % len
                    } else {
                        (current + 1) % len
                    };
                    dialog.period = Period::ALL[next];
                }
                cx.notify();
            }
            "tab" => {
                dialog.footer_selected = match (dialog.footer_selected, m.shift) {
                    (None, false) => Some(0),
                    (Some(0), false) => Some(1),
                    (Some(1), false) => None,
                    (None, true) => Some(1),
                    (Some(1), true) => Some(0),
                    (Some(0), true) => None,
                    _ => None,
                };
                dialog
                    .scroll
                    .scroll_to_item(if dialog.footer_selected.is_some() {
                        ui::dialog::FOOTER
                    } else {
                        0
                    });
                cx.notify();
            }
            "enter" if !event.is_held && !m.modified() => {
                if dialog.footer_selected == Some(0) {
                    self.dismiss(window, cx);
                } else {
                    self.submit_save_log(window, cx);
                }
            }
            "space" if !event.is_held && !m.modified() => match dialog.footer_selected {
                Some(0) => self.dismiss(window, cx),
                Some(1) => self.submit_save_log(window, cx),
                _ => {}
            },
            _ => {}
        }
        true
    }

    pub(super) fn save_log_overlay(
        &self,
        dialog: &Dialog,
        state: &SaveLogDialog,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let s = |v: f32| px(v * scale);
        let strings = active.strings.clone();
        let overview = state.overview();
        let waiting_shown = state.measured.waiting_shown();
        let entity = cx.entity();

        let cards: Vec<RadioCard<Period>> = Period::ALL
            .into_iter()
            .map(|period| {
                period_card(
                    period,
                    state.now,
                    state.started_at,
                    overview,
                    waiting_shown,
                    &strings,
                )
            })
            .collect();

        let select_entity = entity.clone();
        let period_group = RadioCardGroup::new(
            "save-log-periods",
            strings.text("saveLog.periodLabel").to_owned(),
            cards,
            Some(state.period),
        )
        .variant(RadioCardVariant::Table)
        .controlled_focus(dialog.focus.clone(), state.footer_selected.is_none())
        .on_change(move |period, _, cx| {
            select_entity.update(cx, |viewer, cx| {
                viewer.save_log_select_period(period, cx);
            });
        });

        let selected_summary = overview.map(|o| o.get(state.period));
        let (note_bg, note_border, note_icon, note_text) =
            limit_note_colors(active.dark, crate::ui::contrast::active());
        let mut description = strings.text("saveLog.privacyNotice").to_owned();
        let limit_note = selected_summary.filter(|s| s.truncated).map(|summary| {
            let text = match summary.written_from {
                Some(ts) => strings
                    .text("saveLog.limitNoteFrom")
                    .replace("{date}", &format_timestamp(ts, strings.language)),
                None => strings.text("saveLog.limitNote").to_owned(),
            };
            description.push(' ');
            description.push_str(&text);
            div()
                .id("save-log-limit-note")
                .debug_selector(|| "save-log-limit-note".into())
                .flex()
                .items_start()
                .gap(s(tokens::SPACE_SM))
                .p(s(tokens::SPACE_6XL))
                .rounded(s(tokens::CONTROL_RADIUS))
                .border_1()
                .border_color(note_border)
                .bg(note_bg)
                .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                .line_height(relative(tokens::LINE_HEIGHT_SM))
                .text_color(note_text)
                .child(
                    svg()
                        .path("ph:warning-circle")
                        .size(s(tokens::CONTROL_ICON_SM))
                        .mt(s(2.0))
                        .flex_none()
                        .text_color(note_icon),
                )
                .child(div().min_w_0().whitespace_normal().child(text))
        });

        let privacy_note = div()
            .id("save-log-privacy")
            .debug_selector(|| "save-log-privacy".into())
            .flex()
            .items_start()
            .gap(s(tokens::SPACE_SM))
            .text_size(s(tokens::TEXT_SIZE_KICKER))
            .line_height(relative(tokens::LINE_HEIGHT_BODY))
            .text_color(theme.muted)
            .child(
                svg()
                    .path("ph:info")
                    .size(s(tokens::ICON_SIZE_XS))
                    .mt(s(2.0))
                    .flex_none()
                    .text_color(theme.dimmed),
            )
            .child(
                div()
                    .min_w_0()
                    .whitespace_normal()
                    .child(SharedString::from(
                        strings.text("saveLog.privacyNotice").to_owned(),
                    )),
            );

        let body = div()
            .id("save-log-body")
            .debug_selector(|| "save-log-body".into())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_9XL))
            .child(period_group)
            .when_some(limit_note, |el, note| el.child(note))
            .child(privacy_note);

        let dismiss_header = {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity.update(cx, |viewer, cx| viewer.dismiss(window, cx));
            }
        };
        let dismiss_footer = {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity.update(cx, |viewer, cx| viewer.dismiss(window, cx));
            }
        };
        let submit = {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity.update(cx, |viewer, cx| viewer.submit_save_log(window, cx));
            }
        };
        let track_bounds = {
            let entity = entity.clone();
            move |bounds, cx: &mut App| {
                entity.update(cx, |viewer, _| {
                    viewer.sidebar_bounds.insert("reader-dialog", bounds);
                });
            }
        };

        ui::Dialog::new(&dialog.focus, strings.text("saveLog.title").to_owned())
            .body_scroll(&state.scroll)
            .accessible_description(description)
            .keyboard(false)
            .close_ring(false)
            .selected(state.footer_selected)
            .on_dismiss(strings.text("common.close").to_owned(), dismiss_header)
            .on_bounds(track_bounds)
            .child(body)
            .button(DialogButton::ghost(
                strings.text("common.cancel").to_owned(),
                dismiss_footer,
            ))
            .button(
                DialogButton::primary(strings.text("saveLog.saveAction").to_owned(), submit)
                    .icon("ph:floppy-disk"),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::limit_note_colors;
    use crate::shell::theme::Theme;
    use gpui::{Hsla, rgba};

    #[test]
    fn limit_note_uses_amber_in_standard_themes_and_solid_colors_in_high_contrast() {
        for dark in [false, true] {
            let theme = Theme::new(dark);
            let palette = crate::ui::contrast::palette(dark);
            let amber: Hsla = rgba(palette.warning).into();
            let (bg, border, icon, text) = limit_note_colors(dark, false);
            assert_eq!(icon, amber, "dark={dark}: icon must use amber warning");
            assert_ne!(
                icon, theme.error,
                "dark={dark}: warning note must not use error red"
            );
            assert_eq!(text, theme.text);
            assert!(bg.a < 1.0 && border.a < 1.0);

            let (hc_bg, hc_border, hc_icon, hc_text) = limit_note_colors(dark, true);
            for (name, color) in [
                ("bg", hc_bg),
                ("border", hc_border),
                ("icon", hc_icon),
                ("text", hc_text),
            ] {
                assert_eq!(
                    color.a, 1.0,
                    "dark={dark}: high-contrast {name} must be opaque"
                );
            }
        }
    }
}
