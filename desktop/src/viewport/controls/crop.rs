//! Draw a crop on the visible page, then review four physical margins in points, the
//! pages they apply to, Apply Crop and Remove Crop. Every row takes the keyboard: Tab, Up and Down walk
//! them, digits type a margin, Left and Right step it by one point (ten with Shift), Enter or Space
//! activates a row. D28: margins are points only; Electron also offers millimetres and inches.
mod selection;

use self::selection::Stage;
use super::{Dialog, Panel, Targets, Viewer, numbering::parse_range};
use crate::{
    layout::PageBox,
    pilot_edit::Margins,
    shell::{settings::Settings, theme::Theme},
};
use gpui::{
    AnyElement, App, ClickEvent, Context, KeyDownEvent, MouseButton, MouseDownEvent, Role,
    SharedString, Window, div, prelude::*, px, rgba,
};

const MARGIN_KEYS: [&str; 4] = [
    "crop.marginTop",
    "crop.marginBottom",
    "crop.marginLeft",
    "crop.marginRight",
];
const SCOPE: usize = 4;
const APPLY: usize = 5;
const REMOVE: usize = 6;
const ROWS: usize = 7;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Selected,
    Current,
    All,
    Even,
    Odd,
    Range,
}

pub(in crate::viewport) struct CropDialog {
    stage: Stage,
    /// Top, bottom, left, right as typed, in points.
    margins: [String; 4],
    /// The command's revision and original selection stay fixed while the dialog is open.
    targets: Targets,
    scope: Scope,
    range: String,
    current: usize,
    /// Unrotated physical sizes. The page we draw on gets its full MediaBox from the engine.
    sizes: Vec<(f64, f64)>,
    error: bool,
}

impl CropDialog {
    pub(in crate::viewport) fn new(targets: Targets, current: usize, pages: &[PageBox]) -> Self {
        let (current, scope) = match targets.pages.as_slice() {
            [page] => (*page as usize + 1, Scope::Current),
            _ => (current, Scope::Selected),
        };
        Self {
            stage: Stage::start(),
            margins: Default::default(),
            targets,
            scope,
            range: String::new(),
            current,
            sizes: pages
                .iter()
                .map(|page| {
                    let [x0, y0, x1, y1] = page.view_box;
                    (
                        (x1 - x0).abs() * page.user_unit,
                        (y1 - y0).abs() * page.user_unit,
                    )
                })
                .collect(),
            error: false,
        }
    }

    fn pages(&self) -> Vec<u32> {
        let total = self.sizes.len() as u32;
        match self.scope {
            Scope::Selected => self.targets.pages.clone(),
            Scope::Current => vec![self.current as u32 - 1],
            Scope::All => (0..total).collect(),
            Scope::Even => (1..total).step_by(2).collect(),
            Scope::Odd => (0..total).step_by(2).collect(),
            Scope::Range => parse_range(&self.range, total)
                .map(|(first, last)| (first - 1..last).collect())
                .unwrap_or_default(),
        }
    }

    fn change_scope(&mut self, delta: isize) {
        use Scope::*;
        let choices = [Selected, Current, All, Even, Odd, Range];
        let skip = usize::from(self.targets.pages == [self.current as u32 - 1]);
        let choices = &choices[skip..];
        let index = choices
            .iter()
            .position(|scope| *scope == self.scope)
            .unwrap();
        self.scope = choices[(index as isize + delta).rem_euclid(choices.len() as isize) as usize];
        self.error = false;
    }

    fn value(&self, side: usize) -> f64 {
        self.margins[side].parse().unwrap_or(0.)
    }

    /// The margins, when every page they apply to keeps part of itself visible.
    fn margins(&self) -> Option<Margins> {
        let margins = Margins {
            top: self.value(0),
            bottom: self.value(1),
            left: self.value(2),
            right: self.value(3),
        };
        let fits = self.pages().iter().all(|&page| {
            self.sizes.get(page as usize).is_some_and(|(w, h)| {
                margins.left + margins.right < *w && margins.top + margins.bottom < *h
            })
        });
        (margins.valid() && fits).then_some(margins)
    }

    fn step(&mut self, side: usize, by: f64) {
        let value = (self.value(side) + by).max(0.);
        self.margins[side] = format_points(value);
        self.error = false;
    }

    fn scope_label(&self, cx: &App) -> String {
        let strings = &cx.global::<Settings>().active.strings;
        match self.scope {
            Scope::All => strings
                .text("crop.scopeAll")
                .replace("{count}", &self.sizes.len().to_string()),
            Scope::Selected => strings
                .text("crop.scopeSelected")
                .replace("{count}", &self.targets.pages.len().to_string()),
            Scope::Current => strings
                .text("crop.scopeCurrent")
                .replace("{page}", &self.current.to_string()),
            Scope::Even => text(cx, "crop.scopeEven"),
            Scope::Odd => text(cx, "crop.scopeOdd"),
            Scope::Range => format!(
                "{}  {}",
                strings.text("crop.scopeRange"),
                if self.range.is_empty() {
                    strings.text("crop.rangePlaceholder")
                } else {
                    &self.range
                }
            ),
        }
    }
}

fn format_points(value: f64) -> String {
    if value.fract() == 0. {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

impl Viewer {
    /// The open crop dialog and its selected row.
    fn crop_dialog(&mut self) -> Option<(&mut usize, &mut CropDialog)> {
        let Dialog {
            panel: Panel::Crop(crop),
            selected,
            ..
        } = self.controls.dialog.as_mut()?
        else {
            return None;
        };
        Some((selected, crop))
    }

    /// Enter, Space or a click on row `index`.
    pub(super) fn crop_row(
        &mut self,
        index: usize,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((selected, crop)) = self.crop_dialog() else {
            return;
        };
        *selected = index;
        match index {
            0..SCOPE => crop.step(index, delta as f64),
            SCOPE => crop.change_scope(delta),
            APPLY | REMOVE => {
                let (pages, generation) = (crop.pages(), crop.targets.generation);
                if pages.is_empty() {
                    crop.error = true;
                    cx.notify();
                    return;
                }
                let margins = if index == APPLY {
                    match crop.margins() {
                        Some(margins) => Some(margins),
                        None => {
                            crop.error = true;
                            cx.notify();
                            return;
                        }
                    }
                } else {
                    None
                };
                self.dismiss(window, cx);
                self.crop_pages(pages, margins, generation, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn crop_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        let Some((row, crop)) = self.crop_dialog() else {
            return false;
        };
        if !matches!(crop.stage, Stage::Edit) {
            self.crop_selection_key(event, window, cx);
            return true;
        }
        let selected = *row;
        match key {
            "escape" => self.dismiss(window, cx),
            "tab" | "down" | "up" => {
                let back = key == "up" || (key == "tab" && m.shift);
                *row = if back {
                    (selected + ROWS - 1) % ROWS
                } else {
                    (selected + 1) % ROWS
                };
            }
            "left" | "right" if selected < SCOPE => {
                let by = if m.shift { 10. } else { 1. };
                crop.step(selected, if key == "left" { -by } else { by });
            }
            "left" | "right" if selected == SCOPE => {
                crop.change_scope(if key == "left" { -1 } else { 1 })
            }
            "backspace" if selected == SCOPE && crop.scope == Scope::Range => {
                crop.range.pop();
                crop.error = false;
            }
            "backspace" if selected < SCOPE => {
                crop.margins[selected].pop();
                crop.error = false;
            }
            "enter" | "space" if !event.is_held && selected < SCOPE => *row = selected + 1,
            "enter" | "space" if !event.is_held => self.crop_row(selected, 1, window, cx),
            _ if selected == SCOPE && crop.scope == Scope::Range && !m.modified() => {
                let typed = event.keystroke.key_char.as_deref().unwrap_or_default();
                if typed.chars().all(|c| c.is_ascii_digit() || c == '-') && crop.range.len() < 21 {
                    crop.range.push_str(typed);
                    crop.error = false;
                }
            }
            _ if selected < SCOPE && !m.modified() => {
                let typed = event.keystroke.key_char.as_deref().unwrap_or_default();
                let margin = &mut crop.margins[selected];
                if typed.chars().all(|c| c.is_ascii_digit() || c == '.')
                    && !typed.is_empty()
                    && margin.len() < 7
                    && !(typed == "." && margin.contains('.'))
                {
                    margin.push_str(typed);
                    crop.error = false;
                }
            }
            _ => {}
        }
        cx.notify();
        true
    }

    pub(super) fn crop_overlay(
        &self,
        dialog: &Dialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Panel::Crop(crop) = &dialog.panel else {
            return div().into_any_element();
        };
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        if !matches!(crop.stage, Stage::Edit) {
            return self.crop_selection(dialog, crop, theme, cx);
        }
        let scale = settings.active.scale();
        let title = text(cx, "crop.dialogTitle");
        let points = text(cx, "crop.unitPoints");
        let mut rows: Vec<(String, String, bool)> = MARGIN_KEYS
            .iter()
            .enumerate()
            .map(|(side, key)| {
                let value = if crop.margins[side].is_empty() {
                    "0".to_owned()
                } else {
                    crop.margins[side].clone()
                };
                (text(cx, key), format!("{value} {points}"), true)
            })
            .collect();
        rows.push((text(cx, "crop.applyTo"), crop.scope_label(cx), false));
        rows.push((text(cx, "crop.apply"), String::new(), false));
        rows.push((text(cx, "crop.removeCrop"), String::new(), false));
        let mut list = div()
            .id("crop-rows")
            .role(Role::Group)
            .flex()
            .flex_col()
            .gap_1()
            .track_focus(&dialog.focus);
        for (index, (label, value, stepped)) in rows.into_iter().enumerate() {
            let selected = index == dialog.selected;
            let step = |id: &'static str, glyph: &'static str, by: isize| {
                div()
                    .id((id, index))
                    .role(Role::Button)
                    .aria_label(SharedString::from(format!("{glyph} {label}")))
                    .px_2()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.border))
                    .child(glyph)
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    })
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        viewer.crop_row(index, by, window, cx)
                    }))
            };
            let row = div()
                .id(("crop-row", index))
                .role(Role::Button)
                .aria_label(SharedString::from(format!("{label} {value}")))
                .aria_selected(selected)
                .when(selected, |s| s.bg(theme.selected).aria_active_descendant())
                .flex()
                .justify_between()
                .items_center()
                .rounded_md()
                .px_2()
                .py_2()
                .gap_3()
                .cursor_pointer()
                .hover(move |s| s.bg(theme.selected))
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                    window.prevent_default()
                })
                .child(div().min_w_0().whitespace_normal().child(label.clone()))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_color(theme.primary)
                        .when(stepped, |s| s.child(step("crop-less", "−", -1)))
                        .child(value)
                        .when(stepped, |s| s.child(step("crop-more", "+", 1))),
                )
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    if stepped {
                        if let Some((selected, _)) = viewer.crop_dialog() {
                            *selected = index;
                        }
                        cx.notify();
                    } else {
                        viewer.crop_row(index, 1, window, cx)
                    }
                }));
            list = list.child(row);
        }
        let mut panel = div()
            .id(&dialog.focus)
            .role(Role::Dialog)
            .aria_label(SharedString::from(title.clone()))
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.overlay)
            .shadow_lg()
            .gap_2()
            .p_3()
            .text_size(px(14. * scale))
            .w(px(
                (440. * scale).min(f32::from(window.viewport_size().width) - 24.)
            ))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().text_lg().child(title))
            .child(
                div()
                    .text_sm()
                    .whitespace_normal()
                    .text_color(theme.muted)
                    .child(text(cx, "crop.dialogDescription")),
            )
            .child(list);
        if crop.error {
            let message = if crop.pages().is_empty() {
                text(cx, "crop.invalidRange").replace("{total}", &crop.sizes.len().to_string())
            } else {
                text(cx, "crop.invalidMargins")
            };
            panel = panel.child(
                div()
                    .id("crop-error")
                    .role(Role::Alert)
                    .aria_label(SharedString::from(message.clone()))
                    .text_color(theme.warning)
                    .whitespace_normal()
                    .child(message),
            );
        }
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x141c254f))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    viewer.dismiss(window, cx);
                }),
            )
            .child(panel)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(rotation: u16) -> PageBox {
        PageBox {
            view_box: [0., 0., 200., 100.],
            rotation,
            user_unit: 1.,
        }
    }

    #[test]
    fn margins_must_leave_every_page_visible_and_follow_the_scope() {
        let targets = Targets {
            pages: vec![1],
            generation: 0,
        };
        let mut second = page(90);
        second.user_unit = 2.;
        let mut crop = CropDialog::new(targets, 2, &[page(0), second]);
        crop.margins = ["40".into(), "40".into(), "130".into(), "10".into()];
        // Margins cut the unrotated MediaBox. Page 2 is 400 × 200 physical points.
        assert!(crop.margins().is_some());
        crop.margins[0] = "100".into();
        assert!(crop.margins().is_some());
        crop.scope = Scope::All;
        assert!(crop.margins().is_none(), "page 1 is only 100 high");
        crop.step(0, -100.);
        assert_eq!(crop.margins[0], "0");
        crop.step(0, -5.);
        assert_eq!(crop.margins[0], "0", "a margin never goes below zero");
        assert_eq!(crop.pages(), [0, 1]);
        crop.margins[0] = "60".into();
        assert!(crop.margins().is_none(), "no height left on page 1");
    }

    #[gpui::test]
    fn a_small_crop_drag_stays_armed_until_cancelled(cx: &mut gpui::TestAppContext) {
        use crate::shell::{
            catalog::Command,
            commands::{Action, Origin},
        };
        use gpui::{Modifiers, point};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-drag", cx);
        let start = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(
                    Action::Reader(Command::Crop),
                    Origin::Keyboard,
                    target,
                    window,
                    cx,
                );
                let page = viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .text
                    .placement(1)
                    .unwrap()
                    .bounds;
                page.origin + point(px(12.), px(12.))
            })
        });
        cx.run_until_parked();
        let end = start + point(px(4.), px(50.));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        assert_eq!(
            cx.update(|_, cx| view.read(cx).controls.dialog_kind()),
            Some("crop")
        );
        cx.simulate_keystrokes("escape");
        assert_eq!(
            cx.update(|_, cx| view.read(cx).controls.dialog_kind()),
            None
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn crop_review_keeps_margin_keys_and_closes_without_applying(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, point};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-review", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let mut crop = CropDialog::new(
                    Targets {
                        pages: vec![0],
                        generation: 0,
                    },
                    1,
                    viewer.pages(),
                );
                crop.stage = Stage::Edit;
                viewer.show_panel(Panel::Crop(crop), window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("right shift-right left tab shift-tab");
        let close = cx.update(|window, cx| {
            view.update(cx, |viewer, _| {
                let (selected, crop) = viewer.crop_dialog().unwrap();
                assert_eq!(*selected, 0);
                assert_eq!(crop.value(0), 10.);
                assert!(
                    viewer
                        .controls
                        .dialog
                        .as_ref()
                        .unwrap()
                        .focus
                        .is_focused(window)
                );
                let frame = viewer.sidebar_bounds["reader-dialog"];
                frame.top_right() + point(px(-38.), px(30.))
            })
        });
        cx.simulate_click(close, Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.controls.dialog_kind(), None);
            assert!(!viewer.edit_snapshot().unwrap().1.dirty());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn crop_cycles_even_odd_and_a_bounded_page_range(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            let crop = CropDialog::new(
                Targets {
                    pages: vec![1, 3],
                    generation: 0,
                },
                2,
                viewer.pages(),
            );
            viewer.show_panel(Panel::Crop(crop), window, cx);
            let pages = |viewer: &mut Viewer| viewer.crop_dialog().unwrap().1.pages();
            assert_eq!(pages(viewer), [1, 3]);
            for expected in [vec![1], vec![0, 1, 2, 3], vec![1, 3], vec![0, 2], vec![]] {
                viewer.crop_row(SCOPE, 1, window, cx);
                assert_eq!(pages(viewer), expected);
            }
            let (_, crop) = viewer.crop_dialog().unwrap();
            crop.range = "2-4".into();
            assert_eq!(crop.pages(), [1, 2, 3]);
            crop.range = "4-5".into();
            assert!(crop.pages().is_empty());
            viewer.crop_row(REMOVE, 1, window, cx);
            assert!(viewer.crop_dialog().unwrap().1.error);
        });
    }

    /// The crop dialog took page 2 when it opened. View B moves page 1 to the end while it is open in
    /// view A, which reads the new bytes; Apply in A refuses instead of cropping the page now at place 2.
    #[gpui::test]
    fn crop_refuses_pages_chosen_before_another_views_reorder(cx: &mut gpui::TestAppContext) {
        use crate::{
            shell::{catalog::Command, commands::Action},
            viewport::tab::tests::{linked, logged, operated},
        };
        let (linked, cx) = linked(cx, "crop-stale");
        let (shared, a, log, dir) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            let (shared, a) = (linked.shared.clone(), linked.a.clone());
            (shared, a, linked.log.clone(), linked.dir.clone())
        });
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.page = 2;
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(
                    Action::Reader(Command::Crop),
                    crate::shell::commands::Origin::Keyboard,
                    target,
                    window,
                    cx,
                );
                let (_, crop) = viewer.crop_dialog().expect("the crop dialog is open");
                assert_eq!(crop.pages(), [1]);
                crop.margins = ["10".into(), "10".into(), "10".into(), "10".into()];
            })
        });
        let moved = crate::history::pages::PageMap::move_pages(4, &[0], 4).unwrap();
        cx.update(|_, cx| shared.update(cx, |shared, cx| shared.commit_moved(moved, cx)));
        cx.run_until_parked();
        assert_eq!(logged(&log, "tab-a", "reopened").len(), 1);
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                assert!(viewer.crop_dialog().is_some(), "the dialog stayed open");
                viewer.crop_row(APPLY, 1, window, cx);
                assert!(viewer.controls.dialog.is_none(), "Apply closes it");
            })
        });
        assert!(
            !cx.update(|_, cx| shared.read(cx).paging),
            "nothing is cropped"
        );
        assert_eq!(operated(&log, "tab-a"), [serde_json::json!([2])]);
        let refused = logged(&log, "tab-a", "page-operation-refused");
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0]["code"], "stale");
        let _ = std::fs::remove_dir_all(dir);
    }
}
