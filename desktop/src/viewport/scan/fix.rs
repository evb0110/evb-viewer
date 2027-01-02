//! Repairs on one source scan. The preview supplies the original and its geometry.
use super::{FixTool, PageLayout, PreviewViewMode, SettingsTab, Viewer, ZoneKind};
use crate::{
    shell::{
        settings::Settings,
        theme::{KeyboardControl as _, Theme},
    },
    ui::{ControlStates as _, tokens},
};
use evb_ui::Look;
use gpui::{AnyElement, ClickEvent, Context, Modifiers, Role, SharedString, div, prelude::*, px};

impl FixTool {
    pub(super) fn zone(self) -> Option<ZoneKind> {
        match self {
            Self::Picture => Some(ZoneKind::Picture),
            Self::Fill => Some(ZoneKind::Fill),
            _ => None,
        }
    }
}

impl Viewer {
    pub(super) fn scan_fix_page(&mut self, page: u32, cx: &mut Context<Self>) {
        if self.scan.selected.contains(&page) {
            self.scan_commit_active_numbers(cx);
            self.scan_finish_selection(page, cx);
        } else {
            self.scan_select_page(page, Modifiers::none(), cx);
        }
        self.scan.settings_tab = SettingsTab::Page;
        self.scan.advanced_open = false;
        self.scan_set_preview_view_mode(PreviewViewMode::Original, cx);
    }

    pub(super) fn scan_done(&mut self, cx: &mut Context<Self>) {
        self.scan_commit_active_numbers(cx);
        self.scan.settings_tab = SettingsTab::Document;
        self.scan.advanced_open = false;
        self.scan_set_preview_view_mode(PreviewViewMode::Cleaned, cx);
    }

    pub(super) fn scan_fix_controls(
        &self,
        theme: &Theme,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use FixTool::*;
        let active = &cx.global::<Settings>().active;
        let scale = Look::of(cx).scale(window);
        let strings = active.strings.clone();
        let options = self.scan_options(cx);
        let page = options.page(self.scan.page);
        let tool = self.scan.fix_tool;
        let held = self.scan_stage_held(cx);
        let button = |id: &'static str, key: &'static str, selected: bool, disabled: bool| {
            let label = SharedString::from(strings.text(key).to_owned());
            div()
                .id(id)
                .debug_selector(move || id.into())
                .keyboard_control_when(Role::Button, !disabled, *theme)
                .aria_label(label.clone())
                .flex_none()
                .flex()
                .items_center()
                .h(px(tokens::CONTROL_HEIGHT_SM * scale))
                .px(px(tokens::SPACE_LG * scale))
                .rounded(px(tokens::RADIUS_XS * scale))
                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                .text_color(theme.text)
                .whitespace_nowrap()
                .child(label)
                .when(disabled, |el| {
                    el.opacity(tokens::OPACITY_DISABLED)
                        .a11y_synthetic_children(|t| t.parent_node().set_disabled())
                })
                .when(!disabled, |el| el.control_states(theme.bar, selected))
        };
        let mut row = div()
            .id("scan-fix-controls")
            .debug_selector(|| "scan-fix-controls".into())
            .role(Role::Toolbar)
            .aria_label(SharedString::from(
                strings.text("scanCleanup.pages.fix").to_owned(),
            ))
            .flex()
            .flex_none()
            .w_full()
            .flex_wrap()
            .justify_center()
            .items_center()
            .bg(theme.chrome)
            .p(px(tokens::SPACE_SM * scale))
            .gap(px(tokens::SPACE_XS * scale));
        for (mode, id, key) in [
            (Crop, "scan-fix-crop", "scanCleanup.pages.repair.crop"),
            (Fold, "scan-fix-fold", "scanCleanup.pages.repair.fold"),
            (
                Picture,
                "scan-fix-picture",
                "scanCleanup.pages.repair.picture",
            ),
            (Fill, "scan-fix-erase", "scanCleanup.pages.repair.erase"),
        ] {
            let disabled = held
                || (mode.zone().is_some() && options.preserve_original_quality)
                || (mode == Crop && !options.crop && !options.preserve_original_quality);
            row = row.child(
                button(id, key, tool == mode, disabled).when(!disabled, |el| {
                    el.on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        v.scan_set_preview_view_mode(PreviewViewMode::Original, cx);
                        v.scan.fix_tool = mode;
                    }))
                }),
            );
            if mode == Fold {
                let disabled = held || tool != Fold;
                let spread = self
                    .scan_cutter_x(
                        options.layout_mode,
                        self.scan_current_preview(cx),
                        &page,
                        cx,
                    )
                    .is_some();
                for (layout, id, key) in [
                    (
                        PageLayout::Single,
                        "scan-fix-single",
                        "scanCleanup.pages.repair.single",
                    ),
                    (
                        PageLayout::Spread,
                        "scan-fix-spread",
                        "scanCleanup.pages.repair.spread",
                    ),
                ] {
                    row =
                        row.child(
                            button(id, key, spread == (layout == PageLayout::Spread), disabled)
                                .when(!disabled, |el| {
                                    el.on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                                        v.scan_edit_page(|p| p.choose_layout(layout), cx)
                                    }))
                                }),
                        );
                }
            }
        }
        let delete = !held && self.scan_selected_zone(cx).is_some();
        row = row.child(
            button(
                "scan-fix-delete",
                "scanCleanup.zones.delete",
                false,
                !delete,
            )
            .when(delete, |el| {
                el.on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.scan_delete_zone(cx)))
            }),
        );
        let undo = !held && self.scan_history_available(cx).0;
        let (mut face, mut other) = (
            "scanCleanup.pages.repair.result",
            "scanCleanup.preview.original",
        );
        if self.scan.preview_view_mode == PreviewViewMode::Cleaned {
            std::mem::swap(&mut face, &mut other);
        }
        row.child(
            button(
                "scan-fix-rotate",
                "scanCleanup.pages.repair.rotate",
                false,
                held,
            )
            .when(!held, |el| {
                el.on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                    v.scan_edit_selection(|p| p.rotate_to(p.rotation_degrees + 90), cx)
                }))
            }),
        )
        .child(
            button(
                "scan-fix-skip",
                if page.excluded {
                    "scanCleanup.pages.includeInOutput"
                } else {
                    "scanCleanup.pages.skip"
                },
                page.excluded,
                held,
            )
            .when(!held, |el| {
                el.on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                    let skip = !v.scan_options(cx).page_ref(v.scan.page).excluded;
                    v.scan_edit_selection(|p| p.excluded = skip, cx)
                }))
            }),
        )
        .child(
            button(
                "scan-fix-settings",
                "scanCleanup.pages.repair.settings",
                self.scan.advanced_open,
                false,
            )
            .on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                v.scan_commit_active_numbers(cx);
                v.scan.advanced_open = !v.scan.advanced_open;
                cx.notify();
            })),
        )
        .child(
            button(
                "scan-fix-result",
                face,
                false,
                options.preserve_original_quality,
            )
            // As wide as either name, so that changing it moves no other button.
            .flex_col()
            .justify_center()
            .child(
                div()
                    .h_0()
                    .invisible()
                    .child(SharedString::from(strings.text(other).to_owned())),
            )
            .when(!options.preserve_original_quality, |el| {
                el.on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                    let mode = if v.scan.preview_view_mode == PreviewViewMode::Cleaned {
                        PreviewViewMode::Original
                    } else {
                        PreviewViewMode::Cleaned
                    };
                    v.scan_set_preview_view_mode(mode, cx);
                }))
            }),
        )
        .child(
            button("scan-fix-undo", "toolbar.undo", false, !undo).when(undo, |el| {
                el.on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.scan_step(false, cx)))
            }),
        )
        .child(
            button("scan-fix-done", "ocr.done", false, false)
                .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.scan_done(cx))),
        )
        .into_any_element()
    }
}
