//! A page number typed over the pages. A small mark shows its digits until Enter goes there, or Escape
//! or a pause drops them.
use super::Viewer;
use crate::{
    shell::{
        settings::Settings,
        status::{Message as _, Voice},
        theme::Theme,
    },
    ui::tokens,
};
use evb_ui::Look;
use gpui::{AnyElement, App, Context, FontFeatures, IntoElement, Task, div, prelude::*, px};
use std::{sync::Arc, time::Duration};

/// How long the digits wait for the next key.
const STAYS: Duration = Duration::from_secs(3);
const LONGEST: usize = 6;

#[derive(Default)]
pub(super) struct PageEntry {
    digits: String,
    ends: Option<Task<()>>,
}

impl PageEntry {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

impl Viewer {
    /// A key of the page number: a digit, and once there is one, Backspace, Enter and Escape.
    pub(super) fn page_entry_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        match key.parse::<char>().map(crate::ui::number_field::digit) {
            Ok(digit) if digit.is_ascii_digit() => {
                if self.entry.digits.len() < LONGEST {
                    self.entry.digits.push(digit);
                }
            }
            _ if self.entry.digits.is_empty() => return false,
            _ if key == "backspace" => {
                self.entry.digits.pop();
            }
            _ if key == "enter" => {
                let page = self.entry_target(&self.entry.digits);
                self.entry.clear();
                if let Some(page) = page {
                    self.explicit_jump(page, cx);
                }
            }
            _ => return false,
        }
        self.entry.ends = (!self.entry.digits.is_empty()).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(STAYS).await;
                let _ = this.update(cx, |viewer, cx| viewer.drop_page_entry(cx));
            })
        });
        cx.notify();
        true
    }

    /// Takes the typed digits away. Returns whether there were any.
    pub(crate) fn drop_page_entry(&mut self, cx: &mut Context<Self>) -> bool {
        let typed = !self.entry.digits.is_empty();
        if typed {
            self.entry.clear();
            cx.notify();
        }
        typed
    }

    pub(super) fn page_entry_mark(&self, window: &gpui::Window, cx: &App) -> Option<AnyElement> {
        let digits = &self.entry.digits;
        if digits.is_empty() {
            return None;
        }
        let digits = match self.entry_target(digits) {
            Some(page) => {
                let (label, ordinal) = self.page_indicator(page);
                format!("{label}{ordinal}")
            }
            None => digits.clone(),
        };
        let active = &cx.global::<Settings>().active;
        let (theme, scale) = (Theme::new(active.dark), Look::of(cx).scale(window));
        let count = self.pages().len().to_string();
        let label = active
            .strings
            .text("documentSourceSidebar.goToPage")
            .replace("{page}", &digits);
        // Keep a stable slot for ordinary digits while allowing wider printed labels.
        let padding = "0".repeat(count.len().saturating_sub(digits.chars().count()));
        let tabular = FontFeatures(Arc::new(vec![("tnum".into(), 1)]));
        Some(
            div()
                .absolute()
                .bottom(px(24.0 * scale))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("page-entry")
                        .message(Voice::Status, label)
                        .debug_selector(|| "page-entry".into())
                        .flex()
                        .px(px(14.0 * scale))
                        .py(px(6.0 * scale))
                        .rounded_full()
                        .bg(theme.overlay)
                        .border_1()
                        .border_color(theme.border)
                        .text_size(px(tokens::FONT_SIZE_SM * scale))
                        .text_color(theme.text)
                        .font_features(tabular)
                        .whitespace_nowrap()
                        .child(div().opacity(0.0).child(padding))
                        .child(div().truncate().child(digits))
                        .child(div().text_color(theme.muted).child(format!(" / {count}"))),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::tab::tests::editable_tab;
    use super::*;

    #[gpui::test]
    fn typed_jumps_follow_printed_numbers_after_a_preface(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("printed-jump", cx);
        view.update_in(cx, |viewer, window, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.labels = crate::page_labels::PageLabels::from_report(
                serde_json::json!([
                    {"pageIndex": 0, "style": "r"},
                    {"pageIndex": 2, "style": "D"}
                ]),
                doc.pages.len(),
            );
            window.activate_window();
            window.focus(&viewer.focus, cx);
        });
        for (keys, page) in [
            ("1 enter", 3),
            ("0 enter", 3),
            ("9 enter", 3),
            ("4 enter", 4),
        ] {
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            assert_eq!(cx.read(|cx| view.read(cx).page), page, "{keys}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn nearby_explicit_jumps_return_to_the_reading_page(cx: &mut gpui::TestAppContext) {
        use crate::workspace::navigation::Step;
        let (dir, view, cx) = editable_tab("nearby-jump", cx);
        cx.update(|window, cx| {
            window.activate_window();
            window.focus(&view.read(cx).focus.clone(), cx);
        });
        for assistant in [false, true] {
            if assistant {
                view.update(cx, |viewer, cx| assert!(viewer.agent_go_to_page(2, cx)));
            } else {
                cx.simulate_keystrokes("2 enter");
            }
            cx.run_until_parked();
            view.update(cx, |viewer, cx| {
                assert_eq!(viewer.page, 2);
                viewer.navigate(Step::Back, cx);
                assert_eq!(viewer.page, 1);
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn leaving_the_reader_cancels_a_pending_jump(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("page-entry-blur", cx);
        cx.update(|window, cx| {
            window.activate_window();
            window.focus(&view.read(cx).focus.clone(), cx);
        });
        cx.simulate_keystrokes("3");
        cx.run_until_parked();
        assert!(cx.debug_bounds("page-entry").is_some());
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.focus(&view.read(cx).focus.clone(), cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view.read(cx).page), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn typed_digits_show_and_go_away_by_themselves(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("page-entry", cx);
        cx.update(|window, cx| {
            window.activate_window();
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        for fullscreen in [false, true] {
            cx.update(|window, _| {
                if window.is_fullscreen() != fullscreen {
                    window.toggle_fullscreen();
                }
            });
            let press = |keys: &str, cx: &mut gpui::VisualTestContext| {
                cx.simulate_keystrokes(keys);
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                (
                    cx.debug_bounds("page-entry").is_some(),
                    cx.read(|cx| view.read(cx).page),
                )
            };
            press("home", cx);
            assert_eq!(press("3", cx), (true, 1), "fullscreen: {fullscreen}");
            let area = cx.read(|cx| view.read(cx).page_hitbox.as_ref().unwrap().bounds);
            let mark = cx.debug_bounds("page-entry").unwrap();
            assert!(area.contains(&mark.origin) && area.contains(&mark.bottom_right()));
            assert_eq!(press("enter", cx), (false, 3), "Enter goes there");

            // Backspace takes digits, and no longer anything else.
            assert_eq!(press("1 2 backspace", cx), (true, 3));
            assert_eq!(press("backspace", cx), (false, 3));
            assert_eq!(press("2 escape", cx), (false, 3), "Escape cancels");
            assert_eq!(press("enter", cx), (false, 3), "nothing is left to go to");

            // Each digit starts the wait again.
            press("2", cx);
            cx.executor().advance_clock(STAYS / 2);
            press("1", cx);
            cx.executor().advance_clock(STAYS / 2);
            assert!(press("shift", cx).0);
            cx.executor().advance_clock(STAYS / 2);
            assert_eq!(press("enter", cx), (false, 3), "a pause drops the digits");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
