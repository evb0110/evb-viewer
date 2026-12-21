//! Settings as a page in a tab (C8, W25, inventory "Settings"), after Stable's
//! `SettingsContent.vue`: searchable sections covering every Stable preference Next keeps in
//! `settings.json`, persisting through the single `Settings` writer.
use super::Viewer;
use crate::{
    application::update,
    assistant,
    field::{self, Field},
    shell::{
        catalog::LANGUAGES,
        settings::{
            DEFAULT_ANNOTATION_COLOR, PenPressure, PerformanceMode, PreferenceEdit, Settings,
            TabMemoryPolicy, ViewMode, ZOOMS,
        },
        theme::{KeyboardControl, Theme},
    },
};
use gpui::{
    AnyElement, ClickEvent, Context, Entity, Focusable, Role, ScrollHandle, SharedString, Window,
    div, prelude::*, px,
};

/// Stable's default annotation color swatches (`app/constants/pdfColors.ts`).
pub(super) const ANNOTATION_SWATCHES: [&str; 6] = [
    "#ffd400", "#a3e635", "#38bdf8", "#f472b6", "#fb923c", "#c084fc",
];

const UI_SCALE_KEYS: [&str; 5] = [
    "settings.uiScaleAuto",
    "settings.uiScaleCompact",
    "settings.uiScaleDefault",
    "settings.uiScaleComfortable",
    "settings.uiScaleLarge",
];

pub(super) struct SettingsPage {
    pub search: Entity<Field>,
    pub author: Entity<Field>,
    pub scroll: ScrollHandle,
    pub section: Option<&'static str>,
}

impl SettingsPage {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Viewer>) -> Self {
        let author_text = cx.global::<Settings>().active.author_name.clone();
        let search = cx.new(|cx| Field::search("", cx));
        let author = cx.new(|cx| Field::sidebar(&author_text, cx));
        window.focus(&search.focus_handle(cx), cx);
        Self {
            search,
            author,
            scroll: ScrollHandle::new(),
            section: None,
        }
    }
}

/// Case-insensitive substring match against any label or keyword in a settings row/section.
pub(super) fn matches_query(query: &str, haystacks: &[&str]) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    haystacks.iter().any(|h| h.to_lowercase().contains(&q))
}

fn text(cx: &gpui::App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

type SwitchHandler = Box<dyn Fn(&mut Viewer, &ClickEvent, &mut Window, &mut Context<Viewer>)>;

impl Viewer {
    pub(crate) fn is_settings_page(&self) -> bool {
        self.controls.settings_page.is_some()
    }

    pub(crate) fn open_settings_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.controls.dialog = None;
        if self.controls.settings_page.is_none() {
            self.controls.settings_page = Some(SettingsPage::new(window, cx));
        } else if let Some(page) = &self.controls.settings_page {
            window.focus(&page.search.focus_handle(cx), cx);
        }
        self.record(serde_json::json!({"event": "settings-page", "open": true}));
        cx.notify();
    }

    pub(super) fn close_settings_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.controls.settings_page.take().is_some() {
            window.focus(&self.focus, cx);
            self.record(serde_json::json!({"event": "settings-page", "open": false}));
            cx.notify();
        }
    }

    fn commit_author_name(&mut self, cx: &mut Context<Self>) {
        let Some(page) = &self.controls.settings_page else {
            return;
        };
        let value = page.author.read(cx).text().to_owned();
        if update::accepting(cx) {
            Settings::set_preference(PreferenceEdit::AuthorName(value), cx);
        }
    }

    pub(super) fn settings_page_element(
        &self,
        page: &SettingsPage,
        theme: Theme,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let settings = cx.global::<Settings>();
        let active = &settings.active;
        let query = page.search.read(cx).text().trim().to_owned();
        let accepting = update::accepting(cx);
        let editable = settings.error.is_none() && accepting;
        let t = |key: &'static str| text(cx, key);

        let choice_chip = |id: SharedString, label: String, selected: bool| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label.clone())
                .aria_selected(selected)
                .keyboard_control(theme)
                .px_3()
                .py_1()
                .rounded_md()
                .text_sm()
                .border_1()
                .border_color(if selected {
                    theme.primary
                } else {
                    theme.border
                })
                .when(selected, |d| {
                    d.bg(theme.selected)
                        .text_color(theme.primary)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                })
                .when(!selected, |d| {
                    d.text_color(theme.text)
                        .hover(move |s| s.bg(theme.selected))
                })
                .cursor_pointer()
                .child(label)
        };

        let switch_row = |id: &'static str,
                          label: String,
                          description: Option<String>,
                          checked: bool,
                          on_toggle: SwitchHandler| {
            let state_label = if checked {
                t("scanCleanup.settingsBadges.values.enabled")
            } else {
                t("scanCleanup.settingsBadges.values.disabled")
            };
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .py_2()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(div().text_sm().text_color(theme.text).child(label.clone()))
                        .children(description.map(|desc| {
                            div()
                                .text_xs()
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(desc)
                        })),
                )
                .child(
                    div()
                        .id(id)
                        .role(Role::Switch)
                        .aria_label(format!("{label}: {state_label}"))
                        .aria_selected(checked)
                        .keyboard_control(theme)
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(if checked { theme.primary } else { theme.border })
                        .when(checked, |d| d.bg(theme.primary).text_color(theme.chrome))
                        .when(!checked, |d| {
                            d.bg(theme.chrome)
                                .text_color(theme.muted)
                                .hover(move |s| s.bg(theme.selected))
                        })
                        .text_sm()
                        .cursor_pointer()
                        .child(state_label)
                        .on_click(cx.listener(move |viewer, ev, window, cx| {
                            on_toggle(viewer, ev, window, cx);
                        })),
                )
                .into_any_element()
        };

        let section_card = |id: &'static str, title: String, rows: Vec<AnyElement>| {
            div()
                .id(id)
                .flex()
                .flex_col()
                .gap_2()
                .p_4()
                .rounded_lg()
                .bg(theme.overlay)
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-heading")))
                        .role(Role::Heading)
                        .aria_label(title.clone())
                        .text_base()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .pb_1()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(title),
                )
                .children(rows)
                .into_any_element()
        };

        let mut sections: Vec<(&'static str, String, AnyElement)> = Vec::new();
        let active_section = if query.is_empty() { page.section } else { None };
        let show_section =
            |id: &'static str| active_section.is_none() || active_section == Some(id);

        // 1. General
        let general_title = t("settings.general");
        let mut general_rows: Vec<AnyElement> = Vec::new();
        let theme_label = t("settings.theme");
        let light_label = t("settings.themeLight");
        let dark_label = t("settings.themeDark");
        if matches_query(
            &query,
            &[&general_title, &theme_label, &light_label, &dark_label],
        ) {
            general_rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .py_1()
                    .child(div().text_sm().text_color(theme.text).child(theme_label))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                choice_chip(
                                    "settings-theme-light".into(),
                                    light_label,
                                    !active.dark,
                                )
                                .on_click(cx.listener(
                                    move |_, _: &ClickEvent, _, cx| {
                                        if editable {
                                            Settings::set_preference(
                                                PreferenceEdit::Dark(false),
                                                cx,
                                            );
                                        }
                                    },
                                )),
                            )
                            .child(
                                choice_chip("settings-theme-dark".into(), dark_label, active.dark)
                                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                        if editable {
                                            Settings::set_preference(
                                                PreferenceEdit::Dark(true),
                                                cx,
                                            );
                                        }
                                    })),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let lang_label = t("settings.language");
        if matches_query(&query, &[&general_title, &lang_label]) {
            let mut row = div().flex().flex_wrap().gap_1();
            for (idx, (code, name)) in LANGUAGES.iter().enumerate() {
                let selected = active.strings.language == idx;
                row = row.child(
                    choice_chip(
                        SharedString::from(format!("settings-lang-{code}")),
                        (*name).to_owned(),
                        selected,
                    )
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        if editable {
                            Settings::set_preference(PreferenceEdit::Locale(idx), cx);
                        }
                    })),
                );
            }
            general_rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .py_1()
                    .child(div().text_sm().text_color(theme.text).child(lang_label))
                    .child(row)
                    .into_any_element(),
            );
        }

        let scale_label = t("settings.uiScale");
        if matches_query(&query, &[&general_title, &scale_label]) {
            let current_scale_id = active.scale_id();
            let mut row = div().flex().flex_wrap().gap_1();
            for (idx, key) in UI_SCALE_KEYS.iter().enumerate() {
                let id_str = match idx {
                    0 => "auto",
                    1 => "compact",
                    2 => "default",
                    3 => "comfortable",
                    _ => "large",
                };
                let selected = current_scale_id == id_str;
                row = row.child(
                    choice_chip(
                        SharedString::from(format!("settings-scale-{id_str}")),
                        t(key),
                        selected,
                    )
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        if editable {
                            Settings::set_preference(PreferenceEdit::UiScale(idx), cx);
                        }
                    })),
                );
            }
            general_rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .py_1()
                    .child(div().text_sm().text_color(theme.text).child(scale_label))
                    .child(row)
                    .into_any_element(),
            );
        }

        let title_bar_label = t("settings.systemTitleBar");
        if matches_query(&query, &[&general_title, &title_bar_label]) {
            let next_val = !active.system_title_bar;
            general_rows.push(switch_row(
                "settings-system-title-bar",
                title_bar_label,
                None,
                active.system_title_bar,
                Box::new(move |_, _, _, cx| {
                    if editable {
                        Settings::set_preference(PreferenceEdit::SystemTitleBar(next_val), cx);
                    }
                }),
            ));
        }

        let author_label = t("settings.author");
        let author_desc = t("settings.authorDescription");
        if matches_query(&query, &[&general_title, &author_label, &author_desc]) {
            let apply_label = t("toolbar.save");
            general_rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .py_1()
                    .on_action(cx.listener(|viewer, _: &field::CommitSearch, _, cx| {
                        viewer.commit_author_name(cx);
                        cx.stop_propagation();
                    }))
                    .child(div().text_sm().text_color(theme.text).child(author_label))
                    .child(div().text_xs().text_color(theme.muted).child(author_desc))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(page.author.clone()))
                            .child(
                                div()
                                    .id("settings-author-save")
                                    .role(Role::Button)
                                    .aria_label(apply_label.clone())
                                    .keyboard_control(theme)
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_sm()
                                    .text_color(theme.text)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(theme.selected))
                                    .child(apply_label)
                                    .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                        viewer.commit_author_name(cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
            );
        }

        if !general_rows.is_empty() {
            sections.push((
                "general",
                general_title.clone(),
                section_card("settings-section-general", general_title, general_rows),
            ));
        }

        // 2. Viewer Defaults
        let viewer_title = t("settings.viewerDefaults");
        let mut viewer_rows: Vec<AnyElement> = Vec::new();

        let zoom_label = t("settings.defaultZoom");
        if matches_query(&query, &[&viewer_title, &zoom_label]) {
            let mut row = div().flex().flex_wrap().gap_1();
            for (idx, preset) in ZOOMS.iter().enumerate() {
                let label = match *preset {
                    "fit-width" => t("zoom.fitWidth"),
                    "fit-height" => t("zoom.fitHeight"),
                    other => format!("{other}%"),
                };
                row = row.child(
                    choice_chip(
                        SharedString::from(format!("settings-zoom-{preset}")),
                        label,
                        active.zoom == idx,
                    )
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        if editable {
                            Settings::set_preference(PreferenceEdit::DefaultZoomPreset(idx), cx);
                        }
                    })),
                );
            }
            viewer_rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .py_1()
                    .child(div().text_sm().text_color(theme.text).child(zoom_label))
                    .child(row)
                    .into_any_element(),
            );
        }

        let view_mode_label = t("settings.defaultViewMode");
        if matches_query(&query, &[&viewer_title, &view_mode_label]) {
            let mut row = div().flex().flex_wrap().gap_1();
            for mode in ViewMode::ALL {
                let label = match mode {
                    ViewMode::Single => t("zoom.singlePage"),
                    ViewMode::Facing => t("zoom.facingPages"),
                    ViewMode::FacingFirstSingle => t("zoom.facingWithFirstSingle"),
                };
                row = row.child(
                    choice_chip(
                        SharedString::from(format!("settings-view-mode-{}", mode.as_str())),
                        label,
                        active.default_view_mode == mode,
                    )
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        if editable {
                            Settings::set_preference(PreferenceEdit::DefaultViewMode(mode), cx);
                        }
                    })),
                );
            }
            viewer_rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .py_1()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.text)
                            .child(view_mode_label),
                    )
                    .child(row)
                    .into_any_element(),
            );
        }

        let scroll_label = t("settings.defaultScrollMode");
        if matches_query(&query, &[&viewer_title, &scroll_label]) {
            viewer_rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .py_1()
                    .child(div().text_sm().text_color(theme.text).child(scroll_label))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .child(
                                choice_chip(
                                    "settings-scroll-continuous".into(),
                                    t("settings.scrollContinuous"),
                                    active.continuous,
                                )
                                .on_click(cx.listener(
                                    move |_, _: &ClickEvent, _, cx| {
                                        if editable {
                                            Settings::set_preference(
                                                PreferenceEdit::DefaultContinuousScroll(true),
                                                cx,
                                            );
                                        }
                                    },
                                )),
                            )
                            .child(
                                choice_chip(
                                    "settings-scroll-paged".into(),
                                    t("settings.scrollPageByPage"),
                                    !active.continuous,
                                )
                                .on_click(cx.listener(
                                    move |_, _: &ClickEvent, _, cx| {
                                        if editable {
                                            Settings::set_preference(
                                                PreferenceEdit::DefaultContinuousScroll(false),
                                                cx,
                                            );
                                        }
                                    },
                                )),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let remember_label = t("settings.rememberDocumentView");
        if matches_query(&query, &[&viewer_title, &remember_label]) {
            let next_val = !active.remember_view;
            viewer_rows.push(switch_row(
                "settings-remember-view",
                remember_label,
                None,
                active.remember_view,
                Box::new(move |_, _, _, cx| {
                    if editable {
                        Settings::set_preference(
                            PreferenceEdit::RememberDocumentView(next_val),
                            cx,
                        );
                    }
                }),
            ));
        }

        let eq_label = t("zoom.equalizePageWidths");
        if matches_query(&query, &[&viewer_title, &eq_label]) {
            let next_val = !active.equalize_page_widths;
            viewer_rows.push(switch_row(
                "settings-equalize-widths",
                eq_label,
                None,
                active.equalize_page_widths,
                Box::new(move |_, _, _, cx| {
                    if editable {
                        Settings::set_preference(PreferenceEdit::EqualizePageWidths(next_val), cx);
                    }
                }),
            ));
        }

        let mem_label = t("settings.tabMemoryPolicy");
        if matches_query(&query, &[&viewer_title, &mem_label]) {
            let mut row = div().flex().flex_wrap().gap_1();
            for policy in TabMemoryPolicy::ALL {
                let label = match policy {
                    TabMemoryPolicy::Conservative => t("settings.tabMemoryConservative"),
                    TabMemoryPolicy::Aggressive => t("settings.tabMemoryAggressive"),
                };
                row = row.child(
                    choice_chip(
                        SharedString::from(format!("settings-tab-mem-{}", policy.as_str())),
                        label,
                        active.tab_memory_policy == policy,
                    )
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        if editable {
                            Settings::set_preference(PreferenceEdit::TabMemoryPolicy(policy), cx);
                        }
                    })),
                );
            }
            viewer_rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .py_1()
                    .child(div().text_sm().text_color(theme.text).child(mem_label))
                    .child(row)
                    .into_any_element(),
            );
        }

        let color_label = t("settings.defaultAnnotationColor");
        if matches_query(&query, &[&viewer_title, &color_label]) {
            let mut row = div().flex().flex_wrap().gap_2();
            for swatch in ANNOTATION_SWATCHES {
                let selected = active.default_annotation_color.eq_ignore_ascii_case(swatch)
                    || (swatch == DEFAULT_ANNOTATION_COLOR
                        && active.default_annotation_color.is_empty());
                let hex_val = u32::from_str_radix(&swatch[1..], 16).unwrap_or(0xffd400);
                let aria = t("settings.annotationColorLabel").replace("{color}", swatch);
                let swatch_str = swatch.to_owned();
                row = row.child(
                    div()
                        .id(SharedString::from(format!(
                            "settings-color-{}",
                            &swatch[1..]
                        )))
                        .role(Role::Button)
                        .aria_label(aria)
                        .aria_selected(selected)
                        .keyboard_control(theme)
                        .w(px(28. * scale))
                        .h(px(28. * scale))
                        .rounded_md()
                        .bg(gpui::rgb(hex_val))
                        .border_2()
                        .border_color(if selected {
                            theme.primary
                        } else {
                            theme.border
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            if editable {
                                Settings::set_preference(
                                    PreferenceEdit::DefaultAnnotationColor(swatch_str.clone()),
                                    cx,
                                );
                            }
                        })),
                );
            }
            viewer_rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .py_1()
                    .child(div().text_sm().text_color(theme.text).child(color_label))
                    .child(row)
                    .into_any_element(),
            );
        }

        if !viewer_rows.is_empty() {
            sections.push((
                "viewer",
                viewer_title.clone(),
                section_card("settings-section-viewer", viewer_title, viewer_rows),
            ));
        }

        // 3. Save
        let save_title = t("settings.pdfSaveAs");
        let mut save_rows: Vec<AnyElement> = Vec::new();
        let opt_label = t("settings.optimizePdfOnSaveAs");
        let opt_desc = t("settings.optimizePdfOnSaveAsDescription");
        if matches_query(&query, &[&save_title, &opt_label, &opt_desc]) {
            let next_val = !active.optimize_pdf_on_save_as;
            save_rows.push(switch_row(
                "settings-optimize-save-as",
                opt_label,
                Some(opt_desc),
                active.optimize_pdf_on_save_as,
                Box::new(move |_, _, _, cx| {
                    if editable {
                        Settings::set_preference(PreferenceEdit::OptimizePdfOnSaveAs(next_val), cx);
                    }
                }),
            ));
        }
        let unenc_label = t("settings.suppressUnencryptedSaveNotice");
        let unenc_desc = t("settings.suppressUnencryptedSaveNoticeDescription");
        if matches_query(&query, &[&save_title, &unenc_label, &unenc_desc]) {
            let next_val = !active.suppress_unencrypted_save_notice;
            save_rows.push(switch_row(
                "settings-suppress-unencrypted",
                unenc_label,
                Some(unenc_desc),
                active.suppress_unencrypted_save_notice,
                Box::new(move |_, _, _, cx| {
                    if editable {
                        Settings::set_preference(
                            PreferenceEdit::SuppressUnencryptedSaveNotice(next_val),
                            cx,
                        );
                    }
                }),
            ));
        }
        if !save_rows.is_empty() {
            sections.push((
                "save",
                save_title.clone(),
                section_card("settings-section-save", save_title, save_rows),
            ));
        }

        // 4. Pen Tablet
        let pen_title = t("settings.penTablet");
        let mut pen_rows: Vec<AnyElement> = Vec::new();
        let pen_mode_label = t("annotations.penTabletMode");
        let pen_mode_desc = t("annotations.penTabletModeDescription");
        if matches_query(&query, &[&pen_title, &pen_mode_label, &pen_mode_desc]) {
            let next_val = !active.pen_tablet_mode;
            pen_rows.push(switch_row(
                "settings-pen-tablet-mode",
                pen_mode_label,
                Some(pen_mode_desc),
                active.pen_tablet_mode,
                Box::new(move |_, _, _, cx| {
                    if editable {
                        Settings::set_preference(PreferenceEdit::PenTabletMode(next_val), cx);
                    }
                }),
            ));
        }
        let pen_pressure_label = t("settings.penPressure");
        if matches_query(&query, &[&pen_title, &pen_pressure_label]) {
            let mut row = div().flex().flex_wrap().gap_1();
            for pressure in PenPressure::ALL {
                let label = match pressure {
                    PenPressure::Off => t("settings.penPressureOff"),
                    PenPressure::Normal => t("settings.penPressureNormal"),
                    PenPressure::Strong => t("settings.penPressureStrong"),
                };
                row = row.child(
                    choice_chip(
                        SharedString::from(format!("settings-pen-pressure-{}", pressure.as_str())),
                        label,
                        active.pen_pressure == pressure,
                    )
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        if editable {
                            Settings::set_preference(PreferenceEdit::PenPressure(pressure), cx);
                        }
                    })),
                );
            }
            pen_rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .py_1()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.text)
                            .child(pen_pressure_label),
                    )
                    .child(row)
                    .into_any_element(),
            );
        }
        if !pen_rows.is_empty() {
            sections.push((
                "pen",
                pen_title.clone(),
                section_card("settings-section-pen", pen_title, pen_rows),
            ));
        }

        // 5. Performance
        let perf_title = t("settings.performance");
        let perf_label = t("settings.performanceMode");
        let perf_desc = t("settings.performanceModeDescription");
        if matches_query(&query, &[&perf_title, &perf_label, &perf_desc]) {
            let mut row = div().flex().flex_wrap().gap_1();
            for mode in PerformanceMode::ALL {
                let label = match mode {
                    PerformanceMode::Auto => t("settings.performanceModeAuto"),
                    PerformanceMode::Low => t("settings.performanceModeLow"),
                    PerformanceMode::Medium => t("settings.performanceModeMedium"),
                    PerformanceMode::High => t("settings.performanceModeHigh"),
                };
                row = row.child(
                    choice_chip(
                        SharedString::from(format!("settings-perf-{}", mode.as_str())),
                        label,
                        active.performance_mode == mode,
                    )
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        if editable {
                            Settings::set_preference(PreferenceEdit::PerformanceMode(mode), cx);
                        }
                    })),
                );
            }
            let perf_card = section_card(
                "settings-section-performance",
                perf_title.clone(),
                vec![
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .py_1()
                        .child(div().text_sm().text_color(theme.text).child(perf_label))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(perf_desc),
                        )
                        .child(row)
                        .into_any_element(),
                ],
            );
            sections.push(("performance", perf_title, perf_card));
        }

        // 6. Assistant & External MCP
        let asst_title = t("settings.assistantPanel");
        let asst_desc = t("settings.assistantPanelDescription");
        let mcp_label = t("settings.agentMcp");
        let mcp_desc = t("settings.agentMcpDescription");
        let guide_label = t("settings.agentMcpSetupGuide");
        if matches_query(
            &query,
            &[&asst_title, &asst_desc, &mcp_label, &mcp_desc, &guide_label],
        ) {
            let next_asst = !active.assistant;
            let asst_rows = vec![
                switch_row(
                    "settings-assistant-panel",
                    t("settings.assistantPanelToggle"),
                    Some(asst_desc),
                    active.assistant,
                    Box::new(move |_, _, _, cx| {
                        if editable {
                            Settings::set_preference(
                                PreferenceEdit::AssistantPanelEnabled(next_asst),
                                cx,
                            );
                        }
                    }),
                ),
                switch_row(
                    "settings-agent-mcp",
                    mcp_label,
                    Some(mcp_desc),
                    active.agent_mcp,
                    Box::new(move |_, _, _, cx| {
                        if editable {
                            let next = !cx.global::<Settings>().active.agent_mcp;
                            Settings::set_agent_mcp(next, cx);
                        }
                    }),
                ),
                div()
                    .pt_1()
                    .child(
                        div()
                            .id("settings-mcp-guide")
                            .role(Role::Button)
                            .aria_label(guide_label.clone())
                            .keyboard_control(theme)
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .text_sm()
                            .text_color(theme.primary)
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.selected))
                            .child(guide_label)
                            .on_click(cx.listener(|_, _: &ClickEvent, window, cx| {
                                assistant::panel::open_guide(window, cx);
                            })),
                    )
                    .into_any_element(),
            ];
            sections.push((
                "assistant",
                asst_title.clone(),
                section_card("settings-section-assistant", asst_title, asst_rows),
            ));
        }

        // 7. Updates (direct distribution builds only)
        let updates_title = t("settings.updates");
        let check_updates_label = t("settings.checkForUpdates");
        if update::supported(cx) && matches_query(&query, &[&updates_title, &check_updates_label]) {
            let updates_card = section_card(
                "settings-section-updates",
                updates_title.clone(),
                vec![
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .py_1()
                        .child(div().text_sm().text_color(theme.muted).child(
                            t("about.version").replace("{version}", evb_updater::APP_VERSION),
                        ))
                        .child(
                            div()
                                .id("settings-open-updates")
                                .role(Role::Button)
                                .aria_label(check_updates_label.clone())
                                .keyboard_control(theme)
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .border_1()
                                .border_color(theme.border)
                                .text_sm()
                                .text_color(theme.primary)
                                .cursor_pointer()
                                .hover(move |s| s.bg(theme.selected))
                                .child(check_updates_label)
                                .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                    viewer.show_panel(super::Panel::Updates, window, cx);
                                })),
                        )
                        .into_any_element(),
                ],
            );
            sections.push(("updates", updates_title, updates_card));
        }

        // 8. About
        let about_title = t("settings.aboutTitle");
        let about_desc = t("settings.aboutDescription");
        if matches_query(&query, &[&about_title, &about_desc]) {
            let about_card = section_card(
                "settings-section-about",
                about_title.clone(),
                vec![
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .py_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child(
                                    t("about.version")
                                        .replace("{version}", evb_updater::APP_VERSION),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(about_desc),
                        )
                        .into_any_element(),
                ],
            );
            sections.push(("about", about_title, about_card));
        }

        let title = t("settings.title");
        let close_label = t("settings.close");
        let search_label = t("settings.search");
        let error_banner = settings.error.map(|key| {
            div()
                .id("settings-page-error")
                .role(Role::Alert)
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(theme.warning)
                .text_sm()
                .text_color(theme.warning)
                .child(t(key))
        });

        let mut content = div()
            .flex()
            .flex_col()
            .gap_4()
            .w_full()
            .max_w(px(760. * scale))
            .mx_auto()
            .p_5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .id("settings-page-title")
                            .role(Role::Heading)
                            .aria_label(title.clone())
                            .text_xl()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child(title),
                    )
                    .child(
                        div()
                            .id("settings-page-close")
                            .role(Role::Button)
                            .aria_label(close_label.clone())
                            .keyboard_control(theme)
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .text_sm()
                            .text_color(theme.text)
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.selected))
                            .child(close_label)
                            .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                viewer.close_settings_page(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("settings-search-wrap")
                    .aria_label(search_label)
                    .w_full()
                    .child(page.search.clone()),
            )
            .when(query.is_empty() && sections.len() > 1, |d| {
                let mut nav = div().id("settings-section-nav").flex().flex_wrap().gap_1();
                for (id, label, _) in &sections {
                    let section_id = *id;
                    let selected = active_section == Some(section_id);
                    nav = nav.child(
                        choice_chip(
                            SharedString::from(format!("settings-nav-{section_id}")),
                            label.clone(),
                            selected,
                        )
                        .on_click(cx.listener(
                            move |viewer, _: &ClickEvent, _, cx| {
                                if let Some(page) = viewer.controls.settings_page.as_mut() {
                                    page.section = if page.section == Some(section_id) {
                                        None
                                    } else {
                                        Some(section_id)
                                    };
                                }
                                cx.notify();
                            },
                        )),
                    );
                }
                d.child(nav)
            })
            .children(error_banner);

        let visible_sections: Vec<AnyElement> = sections
            .into_iter()
            .filter(|(id, _, _)| show_section(id))
            .map(|(_, _, el)| el)
            .collect();

        if visible_sections.is_empty() {
            content = content.child(
                div()
                    .id("settings-no-results")
                    .role(Role::Status)
                    .p_4()
                    .text_sm()
                    .text_color(theme.muted)
                    .child(t("searchResults.noResults")),
            );
        } else {
            content = content.children(visible_sections);
        }

        let (top_inset, bottom_inset) = super::status_bar::settings_page_vertical_insets(scale);
        div()
            .id("settings-page")
            .absolute()
            .inset_0()
            .top(px(top_inset))
            .bottom(px(bottom_inset))
            .bg(theme.chrome)
            .overflow_y_scroll()
            .track_scroll(&page.scroll)
            .child(content)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::catalog::Strings;

    #[test]
    fn settings_query_filter_matches_case_insensitively() {
        assert!(matches_query("", &["Theme"]));
        assert!(matches_query("   ", &["Theme"]));
        assert!(matches_query("dark", &["Theme", "Dark", "Light"]));
        assert!(matches_query("MEMORY", &["Tab Memory Saving"]));
        assert!(!matches_query("whiteboard", &["Theme", "Language"]));
    }

    #[test]
    fn every_settings_and_start_page_key_exists_in_all_nine_locales() {
        let keys = [
            "settings.title",
            "settings.search",
            "settings.close",
            "settings.general",
            "settings.theme",
            "settings.themeLight",
            "settings.themeDark",
            "settings.language",
            "settings.uiScale",
            "settings.uiScaleAuto",
            "settings.uiScaleCompact",
            "settings.uiScaleDefault",
            "settings.uiScaleComfortable",
            "settings.uiScaleLarge",
            "settings.systemTitleBar",
            "settings.author",
            "settings.authorDescription",
            "settings.viewerDefaults",
            "settings.defaultZoom",
            "settings.defaultViewMode",
            "settings.defaultScrollMode",
            "settings.scrollContinuous",
            "settings.scrollPageByPage",
            "settings.rememberDocumentView",
            "settings.tabMemoryPolicy",
            "settings.tabMemoryConservative",
            "settings.tabMemoryAggressive",
            "settings.defaultAnnotationColor",
            "settings.annotationColorLabel",
            "settings.pdfSaveAs",
            "settings.optimizePdfOnSaveAs",
            "settings.optimizePdfOnSaveAsDescription",
            "settings.suppressUnencryptedSaveNotice",
            "settings.suppressUnencryptedSaveNoticeDescription",
            "settings.penTablet",
            "settings.penPressure",
            "settings.penPressureOff",
            "settings.penPressureNormal",
            "settings.penPressureStrong",
            "settings.performance",
            "settings.performanceMode",
            "settings.performanceModeDescription",
            "settings.performanceModeAuto",
            "settings.performanceModeLow",
            "settings.performanceModeMedium",
            "settings.performanceModeHigh",
            "settings.assistantPanel",
            "settings.assistantPanelDescription",
            "settings.assistantPanelToggle",
            "settings.agentMcp",
            "settings.agentMcpDescription",
            "settings.agentMcpSetupGuide",
            "settings.updates",
            "settings.checkForUpdates",
            "settings.aboutTitle",
            "settings.aboutDescription",
            "annotations.penTabletMode",
            "annotations.penTabletModeDescription",
            "zoom.fitWidth",
            "zoom.fitHeight",
            "zoom.singlePage",
            "zoom.facingPages",
            "zoom.facingWithFirstSingle",
            "zoom.equalizePageWidths",
            "toolbar.save",
            "toolbar.settings",
            "menu.combineFiles",
            "about.version",
            "searchResults.noResults",
            "emptyState.recentFiles",
            "emptyState.clearHistory",
            "emptyState.searchRecentFiles",
            "emptyState.removeFromRecent",
            "emptyState.noRecentFiles",
            "emptyState.noSearchResults",
            "emptyState.columnName",
            "emptyState.columnLocation",
            "emptyState.columnOpened",
            "errors.recent.load",
            "common.retry",
            "relativeTime.justNow",
            "relativeTime.oneMinuteAgo",
            "relativeTime.oneHourAgo",
            "relativeTime.yesterday",
        ];
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            for key in keys {
                let text = strings.text(key);
                assert!(
                    text != key && !text.trim().is_empty(),
                    "{code} missing {key}"
                );
            }
        }
    }
}
