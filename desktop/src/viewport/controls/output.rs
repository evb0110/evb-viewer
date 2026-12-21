//! One-based physical pages for offline output. A printed page label is never a page index.
use super::{Action, Command, Dialog, Panel, Viewer};
use crate::{
    field::{self, Field},
    layout::ViewMode,
    ocr::chooser::{self, Pages},
    output::{Conversion, Export, Format, Orientation, Print},
    shell::{catalog::Strings, settings::Settings, theme::Theme},
};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, Role, SharedString, Window, div, prelude::*, px, rgba,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Row {
    All,
    Current,
    Selected,
    Range,
    Format,
    Layout,
    Orientation,
    Conversion,
    Bookmarks,
    Apply,
    Cancel,
}

impl Row {
    fn cycles(self) -> bool {
        matches!(
            self,
            Self::Format | Self::Conversion | Self::Layout | Self::Orientation
        )
    }
}

#[derive(Clone, Copy)]
enum Target {
    File(Format),
    Print(Print),
}

pub(super) struct OutputDialog {
    target: Target,
    scope: Row,
    total: u32,
    current: u32,
    selection: Vec<u32>,
    /// The generation of the bytes the pages above were chosen on (T3).
    generation: u64,
    field: Entity<Field>,
    conversion: Conversion,
    bookmarks: bool,
    error: bool,
    _range_change: gpui::Subscription,
}

fn typed_pages(text: &str, total: u32) -> Option<Vec<u32>> {
    let text = text.replace('–', "-");
    if chooser::custom_problem(&text, total) {
        return None;
    }
    let ranges = chooser::custom_pages(&text, total)?;
    if ranges.count() > 100_000 {
        return None;
    }
    let Pages::Ranges(ranges) = ranges else {
        return None;
    };
    Some(
        ranges
            .into_iter()
            .flat_map(|(first, last)| first..=last)
            .collect(),
    )
}

impl OutputDialog {
    fn rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::All, Row::Current];
        if !self.selection.is_empty() {
            rows.push(Row::Selected)
        }
        rows.push(Row::Range);
        match self.target {
            Target::File(Format::Pdf) => rows.extend([Row::Conversion, Row::Bookmarks]),
            Target::File(Format::MultipageTiff) => {}
            Target::Print(_) => rows.extend([Row::Layout, Row::Orientation]),
            _ => rows.push(Row::Format),
        }
        rows.extend([Row::Apply, Row::Cancel]);
        rows
    }

    pub(super) fn ids(&self) -> Vec<String> {
        self.rows().into_iter().map(|r| format!("{r:?}")).collect()
    }

    fn title(&self) -> &'static str {
        match self.target {
            Target::File(Format::Pdf) => "djvu.convertDialog.title",
            Target::File(Format::MultipageTiff) => "menu.exportMultiPageTiff",
            Target::Print(_) => "print.title",
            _ => "menu.exportImages",
        }
    }

    fn caption(&self, row: Row, s: &Strings) -> String {
        let print = matches!(self.target, Target::Print(_));
        match row {
            Row::All => s
                .text(if print {
                    "print.scopeAll"
                } else {
                    "export.scopeAll"
                })
                .replace("{count}", &self.total.to_string()),
            Row::Current => s
                .text(if print {
                    "print.scopeCurrent"
                } else {
                    "export.scopeCurrent"
                })
                .replace("{page}", &self.current.to_string()),
            Row::Selected => s
                .text(if print {
                    "print.scopeSelected"
                } else {
                    "export.scopeSelected"
                })
                .replace("{count}", &self.selection.len().to_string()),
            Row::Range => s
                .text(if print {
                    "print.scopeRange"
                } else {
                    "export.scopeRange"
                })
                .to_owned(),
            Row::Format => match self.target {
                Target::File(Format::Png) => "PNG",
                Target::File(Format::Jpeg) => "JPEG",
                _ => "TIFF",
            }
            .to_owned(),
            Row::Layout | Row::Orientation => {
                let Target::Print(options) = self.target else {
                    unreachable!()
                };
                let (label, choice) = if row == Row::Layout {
                    (
                        "print.layoutLabel",
                        match options.layout {
                            ViewMode::Single => "print.layoutSingle",
                            ViewMode::Facing => "print.layoutFacing",
                            ViewMode::FacingFirstSingle => "print.layoutFacingFirstSingle",
                        },
                    )
                } else {
                    (
                        "print.orientationLabel",
                        match options.orientation {
                            Orientation::Auto => "print.orientationAuto",
                            Orientation::Portrait => "print.orientationPortrait",
                            Orientation::Landscape => "print.orientationLandscape",
                        },
                    )
                };
                format!("{} · {}", s.text(label), s.text(choice))
            }
            Row::Conversion => s.text(self.conversion.label()).to_owned(),
            Row::Bookmarks => s.text("djvu.convertDialog.preserveBookmarks").to_owned(),
            Row::Apply => s
                .text(match self.target {
                    Target::File(Format::MultipageTiff) => "export.exportTiffAction",
                    Target::File(Format::Pdf) => "djvu.convertToPdf",
                    Target::Print(_) => "print.action",
                    _ => "export.exportImagesAction",
                })
                .to_owned(),
            Row::Cancel => s.text("common.cancel").to_owned(),
        }
    }

    fn pages(&self, cx: &App) -> Option<Vec<u32>> {
        match self.scope {
            Row::Current => Some(vec![self.current]),
            Row::Selected => Some(self.selection.clone()),
            Row::All if self.total <= 100_000 => Some((1..=self.total).collect()),
            Row::Range => typed_pages(self.field.read(cx).text(), self.total),
            _ => None,
        }
    }
}

impl Viewer {
    pub(super) fn open_output(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match action {
            Action::Reader(Command::Print) => Target::Print(Print::default()),
            Action::ExportTiff => Target::File(Format::MultipageTiff),
            Action::ExportImages => Target::File(Format::Png),
            Action::ConvertDjvu => Target::File(Format::Pdf),
            _ => return,
        };
        let total = self.pages().len() as u32;
        if total == 0 {
            return;
        }
        let selection: Vec<_> = self
            .rail
            .selection
            .pages
            .iter()
            .copied()
            .filter(|p| (1..=total as usize).contains(p))
            .map(|p| p as u32)
            .collect();
        let print = matches!(target, Target::Print(_));
        let label = cx
            .global::<Settings>()
            .active
            .strings
            .text(if print {
                "print.scopeRange"
            } else {
                "export.scopeRange"
            })
            .to_owned();
        let field = cx.new(|cx| Field::range(label, cx));
        let range_change = cx.observe(&field, |viewer, _, cx| {
            if let Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) = &mut viewer.controls.dialog
                && dialog.error
                && dialog.pages(cx).is_some()
            {
                dialog.error = false;
                cx.notify();
            }
        });
        let scope = if selection.is_empty() {
            Row::All
        } else {
            Row::Selected
        };
        let dialog = OutputDialog {
            target,
            scope,
            selection,
            generation: self.shown_generation(),
            field,
            total,
            current: self.page.clamp(1, total as usize) as u32,
            conversion: Conversion::default(),
            bookmarks: true,
            error: false,
            _range_change: range_change,
        };
        self.show_panel(Panel::Output(Box::new(dialog)), window, cx);
    }

    fn choose_row(&mut self, row: Row, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog {
            panel: Panel::Output(d),
            focus,
            selected,
            ..
        }) = &mut self.controls.dialog
        else {
            return;
        };
        let rows = d.rows();
        let Some(index) = rows.iter().position(|r| *r == row) else {
            return;
        };
        *selected = index;
        d.error = false;
        window.focus(focus, cx);
        match row {
            Row::All | Row::Current | Row::Selected | Row::Range => {
                d.scope = row;
                if row == Row::Range {
                    window.focus(&d.field.focus_handle(cx), cx);
                }
            }
            Row::Format => {
                let Target::File(format) = &mut d.target else {
                    unreachable!()
                };
                *format = chooser::step(&[Format::Png, Format::Jpeg, Format::Tiff], *format, delta);
            }
            Row::Layout | Row::Orientation => {
                let Target::Print(options) = &mut d.target else {
                    unreachable!()
                };
                if row == Row::Layout {
                    options.layout = chooser::step(
                        &[
                            ViewMode::Single,
                            ViewMode::Facing,
                            ViewMode::FacingFirstSingle,
                        ],
                        options.layout,
                        delta,
                    );
                } else {
                    options.orientation = chooser::step(
                        &[
                            Orientation::Auto,
                            Orientation::Portrait,
                            Orientation::Landscape,
                        ],
                        options.orientation,
                        delta,
                    );
                }
            }
            Row::Conversion => {
                d.conversion = chooser::step(
                    &[
                        Conversion::Compact,
                        Conversion::Original,
                        Conversion::Half,
                        Conversion::Quarter,
                    ],
                    d.conversion,
                    delta,
                )
            }
            Row::Bookmarks => d.bookmarks = !d.bookmarks,
            Row::Cancel => self.dismiss(window, cx),
            Row::Apply => {
                let Some(pages) = d.pages(cx) else {
                    d.error = true;
                    if d.scope == Row::Range {
                        window.focus(&d.field.focus_handle(cx), cx)
                    }
                    cx.notify();
                    return;
                };
                let (target, conversion, bookmarks) = (d.target, d.conversion, d.bookmarks);
                let generation = d.generation;
                self.dismiss(window, cx);
                match target {
                    Target::File(format) => self.choose_output(
                        Export {
                            format,
                            pages,
                            conversion,
                            bookmarks,
                        },
                        generation,
                        window,
                        cx,
                    ),
                    Target::Print(print) => self.start_print(print, pages, generation, window, cx),
                }
            }
        }
        cx.notify();
    }

    pub(super) fn output_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(Dialog {
            panel: Panel::Output(d),
            focus,
            selected,
            scroll,
            ..
        }) = &mut self.controls.dialog
        else {
            return false;
        };
        let rows = d.rows();
        let key = event.keystroke.key.as_str();
        let in_field = d.field.focus_handle(cx).is_focused(window);
        let row = rows[*selected];
        match key {
            "escape" => self.dismiss(window, cx),
            "tab" | "down" | "up" if !in_field || key == "tab" => {
                let back = key == "up" || (key == "tab" && event.keystroke.modifiers.shift);
                *selected = (*selected + if back { rows.len() - 1 } else { 1 }) % rows.len();
                scroll.scroll_to_item(*selected);
                window.focus(focus, cx);
            }
            "left" | "right" if !in_field && row.cycles() => {
                self.choose_row(row, if key == "left" { -1 } else { 1 }, window, cx)
            }
            "enter" | "space" if !in_field && !event.is_held => self.choose_row(row, 1, window, cx),
            _ => {}
        }
        cx.notify();
        true
    }

    pub(super) fn output_overlay(
        &self,
        dialog: &Dialog,
        d: &OutputDialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let s = settings.active.strings.clone();
        let scale = settings.active.scale();
        let title = s.text(d.title()).to_owned();
        let print = matches!(d.target, Target::Print(_));
        let mut list = div()
            .id("output-rows")
            .role(Role::Group)
            .flex()
            .flex_col()
            .gap_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&dialog.scroll)
            .track_focus(&dialog.focus);
        for (i, row) in d.rows().into_iter().enumerate() {
            let checked = d.scope == row || (row == Row::Bookmarks && d.bookmarks);
            let stepped = row.cycles();
            let label = d.caption(row, &s);
            let glyph = if checked {
                "✓"
            } else if stepped {
                "›"
            } else {
                ""
            };
            let button = div()
                .id(("output-row", i))
                .role(Role::Button)
                .aria_label(SharedString::from(label.clone()))
                .aria_selected(checked)
                .when(dialog.selected == i, |s| {
                    s.bg(theme.selected).aria_active_descendant()
                })
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .rounded_md()
                .px_3()
                .py_2()
                .gap_2()
                .cursor_pointer()
                .hover(move |s| s.bg(theme.selected))
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                    window.prevent_default()
                })
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.choose_row(row, 1, window, cx)
                }))
                .child(
                    div()
                        .min_w_0()
                        .whitespace_normal()
                        .when(row == Row::Apply, |s| s.text_color(theme.primary))
                        .child(label),
                )
                .child(div().text_color(theme.primary).child(glyph));
            list = list.child(button);
            if row == Row::Range && d.scope == Row::Range {
                list = list
                    .child(div().flex_none().pl_3().child(d.field.clone()))
                    .child(
                        div().pl_3().text_sm().text_color(theme.muted).child(
                            s.text(if print {
                                "print.rangePlaceholder"
                            } else {
                                "export.rangePlaceholder"
                            })
                            .to_owned(),
                        ),
                    );
                if d.error {
                    let error = s
                        .text(if print {
                            "print.invalidRange"
                        } else {
                            "export.invalidRange"
                        })
                        .to_owned();
                    list = list.child(
                        div()
                            .id("output-error")
                            .role(Role::Alert)
                            .aria_label(SharedString::from(error.clone()))
                            .text_color(theme.warning)
                            .child(error),
                    );
                }
            }
            if row == Row::Conversion {
                let key = match d.conversion {
                    Conversion::Compact => "djvu.convertDialog.sourceDetailCompactDescription",
                    Conversion::Original => "djvu.convertDialog.original",
                    Conversion::Half => "djvu.convertDialog.halfResolution",
                    Conversion::Quarter => "djvu.convertDialog.quarterResolution",
                };
                list = list.child(
                    div()
                        .flex_none()
                        .pl_3()
                        .text_sm()
                        .whitespace_normal()
                        .text_color(theme.muted)
                        .child(s.text(key).to_owned()),
                );
            }
        }
        let panel =
            div()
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
                .max_h(px(f32::from(window.viewport_size().height) - 24.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_action(cx.listener(|viewer, _: &field::CommitSearch, window, cx| {
                    viewer.choose_row(Row::Apply, 1, window, cx)
                }))
                .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                    viewer.dismiss(window, cx)
                }))
                .child(div().text_lg().whitespace_normal().child(title))
                .child(list);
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
                    viewer.dismiss(window, cx)
                }),
            )
            .child(panel)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_selection_is_sorted_deduplicated_and_strictly_in_bounds() {
        assert_eq!(
            typed_pages(" 7, 2–4, 3-5, 2 ", 8),
            Some(vec![2, 3, 4, 5, 7])
        );
        for bad in [
            "",
            "0",
            "1,",
            "7-2",
            "4, 9",
            "2--3",
            "1-999999999999999999999999",
        ] {
            assert!(typed_pages(bad, 8).is_none(), "{bad}");
        }
        assert!(typed_pages("1-100001", 100001).is_none());
    }

    /// The print and image export dialogs chose their pages by place. View B moves page 1 to the end
    /// while they are open in view A, which reads the new bytes; Apply in A then refuses instead of
    /// printing or writing the pages that now sit at those places, and the dialog closes.
    #[gpui::test]
    fn print_and_export_refuse_pages_chosen_before_another_views_reorder(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::tab::tests::{linked, logged};
        let (linked, cx) = linked(cx, "output-stale");
        let (shared, a, log, dir) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            let (shared, a) = (linked.shared.clone(), linked.a.clone());
            (shared, a, linked.log.clone(), linked.dir.clone())
        });
        let mut moves = 0;
        for action in [Action::Reader(Command::Print), Action::ExportImages] {
            cx.update(|window, cx| {
                a.update(cx, |viewer, cx| {
                    viewer.page = 2;
                    viewer.open_output(action, window, cx);
                    let Some(Dialog {
                        panel: Panel::Output(dialog),
                        ..
                    }) = &mut viewer.controls.dialog
                    else {
                        panic!("the dialog is open");
                    };
                    dialog.scope = Row::Current;
                })
            });
            let moved = crate::history::pages::PageMap::move_pages(4, &[0], 4).unwrap();
            cx.update(|_, cx| shared.update(cx, |shared, cx| shared.commit_moved(moved, cx)));
            cx.run_until_parked();
            moves += 1;
            assert_eq!(logged(&log, "tab-a", "reopened").len(), moves);
            cx.update(|window, cx| {
                a.update(cx, |viewer, cx| {
                    assert!(viewer.controls.dialog.is_some(), "the dialog stayed open");
                    viewer.choose_row(Row::Apply, 1, window, cx);
                    assert!(viewer.controls.dialog.is_none(), "Apply closes it");
                    assert!(!viewer.controls.picking(), "no file is asked for");
                    assert!(!viewer.exporting(), "nothing is printed");
                })
            });
            assert_eq!(logged(&log, "tab-a", "pages-changed-refused").len(), moves);
        }
        assert!(logged(&log, "tab-a", "print-started").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
