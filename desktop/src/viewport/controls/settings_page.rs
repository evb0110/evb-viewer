//! Unified Start & Settings page shell (C8, W10, W25, inventory "Settings" & "Empty / welcome"),
//! matching Stable's `PdfEmptyState.vue`, `SettingsPage.vue`, `SettingsContent.vue`, and
//! `SettingsFormField.vue`: one left navigation rail shared by Recent Files, Combine Files and
//! Settings, flat hairline-divided sections with serif display headings, and two-column
//! label/control rows persisting through the single `Settings` writer.
use super::{Action, Origin, Viewer, status_bar::settings_page_vertical_insets};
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
    ui::{self, tokens},
    workspace::session,
};
use gpui::{
    AnyElement, ClickEvent, Context, Entity, Focusable, FontWeight, Hsla, Role, ScrollHandle,
    SharedString, Window, div, prelude::*, px, relative, rgba, svg,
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

/// Stable's `--app-start-shell-rail-width: 15rem` (`PdfEmptyState.vue:484`).
const START_RAIL_WIDTH: f32 = 240.0;
/// Stable's `--app-content-width-2xl: 80rem` (`PdfEmptyState.vue:482`).
const START_SHELL_MAX_WIDTH: f32 = 1280.0;
/// Stable's `--app-start-rail-item-height: 2.4rem` (`PdfEmptyState.vue:489`).
const START_RAIL_ITEM_HEIGHT: f32 = 38.4;
/// Stable's `@container (max-width: 880px)` rail-collapse threshold (`PdfEmptyState.vue:725`).
const START_RAIL_COLLAPSE_WIDTH: f32 = 880.0;
/// Stable's `@container (max-width: 34rem)` single-column settings-row threshold
/// (`settings-panel-shared.css:98`).
const SETTINGS_TWO_COL_MIN_WIDTH: f32 = 544.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StartRailSection {
    Recent,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StartLayout {
    /// True when the rail sits on the left; false when it collapses into a top row.
    pub side_rail: bool,
    /// True when Settings form rows split into 34% label + control columns.
    pub two_column_rows: bool,
}

/// Responsive layout breakpoints matching `PdfEmptyState.vue` (`880px`) and
/// `settings-panel-shared.css` (`34rem` = `544px`).
pub(super) fn start_layout(viewport_width: f32, scale: f32) -> StartLayout {
    let side_rail = viewport_width >= START_RAIL_COLLAPSE_WIDTH * scale;
    let rail_overhead = if side_rail {
        (START_RAIL_WIDTH + tokens::SPACE_16XL * 3.0) * scale
    } else {
        (tokens::SPACE_9XL * 2.0) * scale
    };
    let main_width = (viewport_width - rail_overhead).max(0.0);
    StartLayout {
        side_rail,
        two_column_rows: main_width >= SETTINGS_TWO_COL_MIN_WIDTH * scale,
    }
}

/// Stable's `--app-start-bg` surface colour in light and dark modes.
pub(super) fn start_bg(dark: bool) -> Hsla {
    let palette = if dark { tokens::DARK } else { tokens::LIGHT };
    rgba(palette.start_bg).into()
}

pub(super) struct SettingsPage {
    pub search: Entity<Field>,
    pub author: Entity<Field>,
    pub scroll: ScrollHandle,
}

impl SettingsPage {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Viewer>) -> Self {
        let author_text = cx.global::<Settings>().active.author_name.clone();
        let search_label = text(cx, "settings.search");
        let author_label = text(cx, "settings.author");
        let search = cx.new(|cx| {
            let mut field = Field::range(search_label, cx);
            field.width = tokens::CONTENT_WIDTH_SM - 16.0;
            field
        });
        let author = cx.new(|cx| {
            let mut field = Field::range(author_label, cx);
            field.width = 280.0;
            field.set_text(&author_text, window, cx);
            field
        });
        window.focus(&search.focus_handle(cx), cx);
        Self {
            search,
            author,
            scroll: ScrollHandle::new(),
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

    /// Unified Start / Settings shell matching Stable's `PdfEmptyState.vue`: one left navigation
    /// rail (`Recent Files`, `Combine Files`, `Settings`) wrapping whichever section is active.
    pub(super) fn start_shell(
        &self,
        active: StartRailSection,
        main_content: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let root_id = match active {
            StartRailSection::Recent => "start-page",
            StartRailSection::Settings => "settings-page",
        };
        let settings = &cx.global::<Settings>().active;
        let dark = settings.dark;
        let theme = Theme::new(dark);
        let scale = settings.scale();
        let viewport_width = f32::from(window.viewport_size().width);
        let layout = start_layout(viewport_width, scale);
        let (top_inset, bottom_inset) = settings_page_vertical_insets(scale);
        let recent_count = session::recent_entries(cx).len();

        let recent_label = text(cx, "emptyState.recentFiles");
        let combine_label = text(cx, "dialogs.combineFiles");
        let settings_label = text(cx, "toolbar.settings");
        let rail_item_fg = theme.text.opacity(0.84);

        let rail_item = |id: &'static str,
                         icon: &'static str,
                         label: String,
                         badge: Option<usize>,
                         is_active: bool| {
            let icon_color = if is_active {
                theme.primary
            } else {
                rail_item_fg
            };
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label.clone())
                .aria_selected(is_active)
                .keyboard_control(theme)
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_8XL * scale))
                .when(layout.side_rail, |d| d.w_full())
                .h(px(START_RAIL_ITEM_HEIGHT * scale))
                .px(px(tokens::SPACE_5XL * scale))
                .rounded(px(tokens::CONTROL_RADIUS))
                .text_size(px(tokens::TEXT_SIZE_UI * scale))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(is_active, |d| {
                    d.bg(theme.selected).text_color(theme.primary)
                })
                .when(!is_active, |d| {
                    d.text_color(rail_item_fg)
                        .hover(move |s| s.bg(theme.hover).text_color(theme.text))
                })
                .child(
                    svg()
                        .path(icon)
                        .size(px(tokens::ICON_SIZE_LG * scale))
                        .flex_none()
                        .text_color(icon_color),
                )
                .child(div().min_w_0().flex_1().truncate().child(label))
                .children(badge.filter(|&count| count > 0).map(|count| {
                    div()
                        .flex_none()
                        .px(px(tokens::SPACE_MD * scale))
                        .text_size(px(tokens::TEXT_SIZE_BADGE * scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted)
                        .child(count.to_string())
                }))
        };

        let recent_btn = rail_item(
            "start-rail-recent",
            "ph:clock",
            recent_label,
            Some(recent_count),
            active == StartRailSection::Recent,
        )
        .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
            viewer.close_settings_page(window, cx);
        }));

        let combine_btn = rail_item(
            "start-rail-combine",
            "ph:stack-plus",
            combine_label,
            None,
            false,
        )
        .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
            viewer.dispatch(Action::CombineFiles, Origin::Toolbar, None, window, cx);
        }));

        let settings_btn = rail_item(
            "start-rail-settings",
            "ph:gear",
            settings_label,
            None,
            active == StartRailSection::Settings,
        )
        .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
            viewer.open_settings_page(window, cx);
        }));

        let rail = div()
            .id("start-rail")
            .role(Role::Navigation)
            .aria_label(text(cx, "emptyState.start"))
            .flex()
            .flex_none()
            .when(layout.side_rail, |d| {
                d.flex_col()
                    .w(px(START_RAIL_WIDTH * scale))
                    .gap(px(tokens::SPACE_SM * scale))
                    .pr(px(tokens::SPACE_12XL * scale))
                    .border_r_1()
                    .border_color(theme.border)
            })
            .when(!layout.side_rail, |d| {
                d.flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(tokens::SPACE_XL * scale))
                    .pb(px(tokens::SPACE_3XL * scale))
                    .border_b_1()
                    .border_color(theme.border)
            })
            .child(recent_btn)
            .child(combine_btn)
            .child(settings_btn);

        let shell = div()
            .id("start-shell")
            .flex()
            .when(layout.side_rail, |d| {
                d.flex_row()
                    .gap(px(tokens::SPACE_16XL * scale))
                    .px(px(tokens::SPACE_16XL * scale))
            })
            .when(!layout.side_rail, |d| {
                d.flex_col()
                    .gap(px(tokens::SPACE_9XL * scale))
                    .px(px(tokens::SPACE_9XL * scale))
            })
            .w_full()
            .max_w(px(START_SHELL_MAX_WIDTH * scale))
            .h_full()
            .min_h_0()
            .mx_auto()
            .pt(px(tokens::SPACE_10XL * scale))
            .pb(px(tokens::SPACE_12XL * scale))
            .child(rail)
            .child(
                div()
                    .id("start-main")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .child(main_content),
            );

        div()
            .id(root_id)
            .absolute()
            .inset_0()
            .top(px(top_inset))
            .bottom(px(bottom_inset))
            .overflow_hidden()
            .bg(start_bg(dark))
            .child(shell)
            .into_any_element()
    }

    pub(super) fn settings_page_element(
        &self,
        page: &SettingsPage,
        theme: Theme,
        scale: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let settings = cx.global::<Settings>();
        let active = &settings.active;
        let query = page.search.read(cx).text().trim().to_owned();
        let accepting = update::accepting(cx);
        let editable = settings.error.is_none() && accepting;
        let t = |key: &'static str| text(cx, key);
        let layout = start_layout(f32::from(window.viewport_size().width), scale);
        let two_col = layout.two_column_rows;
        let display_font = ui::display_font(cx);

        let choice_chip = |id: SharedString, label: String, selected: bool| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label.clone())
                .aria_selected(selected)
                .keyboard_control(theme)
                .px(px(tokens::SPACE_5XL * scale))
                .py(px(tokens::SPACE_MD * scale))
                .rounded(px(tokens::CONTROL_RADIUS))
                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                .border_1()
                .border_color(if selected {
                    theme.primary
                } else {
                    theme.border
                })
                .when(selected, |d| {
                    d.bg(theme.selected)
                        .text_color(theme.primary)
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!selected, |d| {
                    d.text_color(theme.text).hover(move |s| s.bg(theme.hover))
                })
                .cursor_pointer()
                .child(label)
        };

        // Two-column row matching Stable's `SettingsFormField.vue` & `.app-inspector-row`:
        // 34% label column on the left, full-width control + optional help text on the right.
        let form_row = |label: String, control: AnyElement, help: Option<String>| {
            let label_el = div()
                .when(two_col, |d| {
                    d.w(relative(0.34))
                        .flex_none()
                        .min_h(px(32.0 * scale))
                        .flex()
                        .items_center()
                })
                .min_w_0()
                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text)
                .whitespace_normal()
                .child(label);
            let control_col = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(tokens::SPACE_SM * scale))
                .child(control)
                .children(help.map(|desc| {
                    div()
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(desc)
                }));
            div()
                .flex()
                .when(two_col, |d| {
                    d.flex_row()
                        .items_start()
                        .gap(px(tokens::SPACE_9XL * scale))
                })
                .when(!two_col, |d| d.flex_col().gap(px(tokens::SPACE_SM * scale)))
                .w_full()
                .min_w_0()
                .child(label_el)
                .child(control_col)
                .into_any_element()
        };

        // Toggle row matching Stable's `AppSwitch` rows (until Track E's `ui::Switch` lands):
        // `offset = true` aligns into the right control column (General / Viewer Defaults);
        // `offset = false` sits flush-left with optional help text underneath (Save / Pen / Assistant).
        let switch_row = |id: &'static str,
                          label: String,
                          description: Option<String>,
                          checked: bool,
                          offset: bool,
                          on_toggle: SwitchHandler| {
            let state_label = if checked {
                t("scanCleanup.settingsBadges.values.enabled")
            } else {
                t("scanCleanup.settingsBadges.values.disabled")
            };
            let control = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(tokens::SPACE_XS * scale))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(tokens::SPACE_3XL * scale))
                        .child(
                            div()
                                .id(id)
                                .role(Role::Switch)
                                .aria_label(format!("{label}: {state_label}"))
                                .aria_selected(checked)
                                .keyboard_control(theme)
                                .flex_none()
                                .px(px(tokens::SPACE_5XL * scale))
                                .py(px(tokens::SPACE_SM * scale))
                                .rounded(px(tokens::CONTROL_RADIUS))
                                .border_1()
                                .border_color(if checked { theme.primary } else { theme.border })
                                .when(checked, |d| d.bg(theme.primary).text_color(theme.chrome))
                                .when(!checked, |d| {
                                    d.bg(theme.chrome)
                                        .text_color(theme.muted)
                                        .hover(move |s| s.bg(theme.hover))
                                })
                                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                .cursor_pointer()
                                .child(state_label)
                                .on_click(cx.listener(move |viewer, ev, window, cx| {
                                    on_toggle(viewer, ev, window, cx);
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .whitespace_normal()
                                .child(label),
                        ),
                )
                .children(description.map(|desc| {
                    div()
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(desc)
                }));

            if offset && two_col {
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(tokens::SPACE_9XL * scale))
                    .w_full()
                    .min_w_0()
                    .child(div().w(relative(0.34)).flex_none())
                    .child(control)
                    .into_any_element()
            } else {
                control.into_any_element()
            }
        };

        // Flat hairline-divided section matching `.app-inspector-section.settings-band`
        // (`settings-panel-shared.css` & `main.css:1154`).
        let section_band = |id: &'static str, title: String, rows: Vec<AnyElement>| {
            div()
                .id(id)
                .flex()
                .flex_col()
                .gap(px(tokens::SPACE_9XL * scale))
                .w_full()
                .max_w(px(tokens::CONTENT_WIDTH_LG * scale))
                .py(px(tokens::SPACE_15XL * scale))
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-heading")))
                        .role(Role::Heading)
                        .aria_label(title.clone())
                        .font_family(display_font)
                        .text_size(px(tokens::TEXT_SIZE_TITLE_LG * scale))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme.strong)
                        .child(title),
                )
                .children(rows)
                .into_any_element()
        };

        let mut sections: Vec<AnyElement> = Vec::new();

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
            let control =
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(tokens::SPACE_SM * scale))
                    .child(
                        choice_chip("settings-theme-light".into(), light_label, !active.dark)
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                if editable {
                                    Settings::set_preference(PreferenceEdit::Dark(false), cx);
                                }
                            })),
                    )
                    .child(
                        choice_chip("settings-theme-dark".into(), dark_label, active.dark)
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                if editable {
                                    Settings::set_preference(PreferenceEdit::Dark(true), cx);
                                }
                            })),
                    )
                    .into_any_element();
            general_rows.push(form_row(theme_label, control, None));
        }

        let lang_label = t("settings.language");
        if matches_query(&query, &[&general_title, &lang_label]) {
            let mut row = div().flex().flex_wrap().gap(px(tokens::SPACE_SM * scale));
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
            general_rows.push(form_row(lang_label, row.into_any_element(), None));
        }

        let scale_label = t("settings.uiScale");
        if matches_query(&query, &[&general_title, &scale_label]) {
            let current_scale_id = active.scale_id();
            let mut row = div().flex().flex_wrap().gap(px(tokens::SPACE_SM * scale));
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
            general_rows.push(form_row(scale_label, row.into_any_element(), None));
        }

        let title_bar_label = t("settings.systemTitleBar");
        if matches_query(&query, &[&general_title, &title_bar_label]) {
            let next_val = !active.system_title_bar;
            general_rows.push(switch_row(
                "settings-system-title-bar",
                title_bar_label,
                None,
                active.system_title_bar,
                true,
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
            let author_control = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::SPACE_3XL * scale))
                .on_action(cx.listener(|viewer, _: &field::CommitSearch, _, cx| {
                    viewer.commit_author_name(cx);
                    cx.stop_propagation();
                }))
                .child(div().min_w_0().child(page.author.clone()))
                .child(
                    div()
                        .id("settings-author-save")
                        .role(Role::Button)
                        .aria_label(apply_label.clone())
                        .keyboard_control(theme)
                        .px(px(tokens::SPACE_5XL * scale))
                        .py(px(tokens::SPACE_MD * scale))
                        .rounded(px(tokens::CONTROL_RADIUS))
                        .border_1()
                        .border_color(theme.border)
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .text_color(theme.text)
                        .cursor_pointer()
                        .hover(move |s| s.bg(theme.hover))
                        .child(apply_label)
                        .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                            viewer.commit_author_name(cx);
                        })),
                )
                .into_any_element();
            general_rows.push(form_row(author_label, author_control, Some(author_desc)));
        }

        if !general_rows.is_empty() {
            sections.push(section_band(
                "settings-section-general",
                general_title,
                general_rows,
            ));
        }

        // 2. Viewer Defaults
        let viewer_title = t("settings.viewerDefaults");
        let mut viewer_rows: Vec<AnyElement> = Vec::new();

        let zoom_label = t("settings.defaultZoom");
        if matches_query(&query, &[&viewer_title, &zoom_label]) {
            let mut row = div().flex().flex_wrap().gap(px(tokens::SPACE_SM * scale));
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
            viewer_rows.push(form_row(zoom_label, row.into_any_element(), None));
        }

        let view_mode_label = t("settings.defaultViewMode");
        if matches_query(&query, &[&viewer_title, &view_mode_label]) {
            let mut row = div().flex().flex_wrap().gap(px(tokens::SPACE_SM * scale));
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
            viewer_rows.push(form_row(view_mode_label, row.into_any_element(), None));
        }

        let scroll_label = t("settings.defaultScrollMode");
        if matches_query(&query, &[&viewer_title, &scroll_label]) {
            let control = div()
                .flex()
                .flex_wrap()
                .gap(px(tokens::SPACE_SM * scale))
                .child(
                    choice_chip(
                        "settings-scroll-continuous".into(),
                        t("settings.scrollContinuous"),
                        active.continuous,
                    )
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        if editable {
                            Settings::set_preference(
                                PreferenceEdit::DefaultContinuousScroll(true),
                                cx,
                            );
                        }
                    })),
                )
                .child(
                    choice_chip(
                        "settings-scroll-paged".into(),
                        t("settings.scrollPageByPage"),
                        !active.continuous,
                    )
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        if editable {
                            Settings::set_preference(
                                PreferenceEdit::DefaultContinuousScroll(false),
                                cx,
                            );
                        }
                    })),
                )
                .into_any_element();
            viewer_rows.push(form_row(scroll_label, control, None));
        }

        let remember_label = t("settings.rememberDocumentView");
        if matches_query(&query, &[&viewer_title, &remember_label]) {
            let next_val = !active.remember_view;
            viewer_rows.push(switch_row(
                "settings-remember-view",
                remember_label,
                None,
                active.remember_view,
                true,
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
                true,
                Box::new(move |_, _, _, cx| {
                    if editable {
                        Settings::set_preference(PreferenceEdit::EqualizePageWidths(next_val), cx);
                    }
                }),
            ));
        }

        let color_label = t("settings.defaultAnnotationColor");
        if matches_query(&query, &[&viewer_title, &color_label]) {
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .min_h(px(32.0 * scale))
                .gap(px(tokens::SPACE_3XL * scale));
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
                        .keyboard_swatch(theme)
                        .w(px(tokens::SPACE_16XL * scale))
                        .h(px(tokens::SPACE_16XL * scale))
                        .rounded_full()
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
            viewer_rows.push(form_row(color_label, row.into_any_element(), None));
        }

        let mem_label = t("settings.tabMemoryPolicy");
        if matches_query(&query, &[&viewer_title, &mem_label]) {
            let mut row = div().flex().flex_wrap().gap(px(tokens::SPACE_SM * scale));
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
            viewer_rows.push(form_row(mem_label, row.into_any_element(), None));
        }

        if !viewer_rows.is_empty() {
            sections.push(section_band(
                "settings-section-viewer",
                viewer_title,
                viewer_rows,
            ));
        }

        // 3. PDF Save As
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
                false,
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
                false,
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
            sections.push(section_band("settings-section-save", save_title, save_rows));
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
                false,
                Box::new(move |_, _, _, cx| {
                    if editable {
                        Settings::set_preference(PreferenceEdit::PenTabletMode(next_val), cx);
                    }
                }),
            ));
        }
        let pen_pressure_label = t("settings.penPressure");
        if matches_query(&query, &[&pen_title, &pen_pressure_label]) {
            let mut row = div().flex().flex_wrap().gap(px(tokens::SPACE_SM * scale));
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
            pen_rows.push(form_row(pen_pressure_label, row.into_any_element(), None));
        }
        if !pen_rows.is_empty() {
            sections.push(section_band("settings-section-pen", pen_title, pen_rows));
        }

        // 5. Performance
        let perf_title = t("settings.performance");
        let perf_intro = t("settings.performanceDescription");
        let perf_label = t("settings.performanceMode");
        let perf_desc = t("settings.performanceModeDescription");
        if matches_query(&query, &[&perf_title, &perf_intro, &perf_label, &perf_desc]) {
            let mut row = div().flex().flex_wrap().gap(px(tokens::SPACE_SM * scale));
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
            sections.push(section_band(
                "settings-section-performance",
                perf_title,
                vec![
                    div()
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(perf_intro)
                        .into_any_element(),
                    form_row(perf_label, row.into_any_element(), Some(perf_desc)),
                ],
            ));
        }

        // 6. Updates (direct distribution builds only; matches Stable's order before Assistant)
        let updates_title = t("settings.updates");
        let check_updates_label = t("settings.checkForUpdates");
        if update::supported(cx) && matches_query(&query, &[&updates_title, &check_updates_label]) {
            sections.push(section_band(
                "settings-section-updates",
                updates_title,
                vec![
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(tokens::SPACE_9XL * scale))
                        .child(
                            div()
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                .text_color(theme.muted)
                                .child(
                                    t("about.version")
                                        .replace("{version}", evb_updater::APP_VERSION),
                                ),
                        )
                        .child(
                            div()
                                .id("settings-open-updates")
                                .role(Role::Button)
                                .aria_label(check_updates_label.clone())
                                .keyboard_control(theme)
                                .px(px(tokens::SPACE_9XL * scale))
                                .py(px(tokens::SPACE_MD * scale))
                                .rounded(px(tokens::CONTROL_RADIUS))
                                .border_1()
                                .border_color(theme.border)
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .cursor_pointer()
                                .hover(move |s| s.bg(theme.hover))
                                .child(check_updates_label)
                                .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                    viewer.show_panel(super::Panel::Updates, window, cx);
                                })),
                        )
                        .into_any_element(),
                ],
            ));
        }

        // 7. EVB Assistant & External MCP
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
                    false,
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
                    false,
                    Box::new(move |_, _, _, cx| {
                        if editable {
                            let next = !cx.global::<Settings>().active.agent_mcp;
                            Settings::set_agent_mcp(next, cx);
                        }
                    }),
                ),
                div()
                    .pt(px(tokens::SPACE_SM * scale))
                    .child(
                        div()
                            .id("settings-mcp-guide")
                            .role(Role::Button)
                            .aria_label(guide_label.clone())
                            .keyboard_control(theme)
                            .px(px(tokens::SPACE_9XL * scale))
                            .py(px(tokens::SPACE_MD * scale))
                            .rounded(px(tokens::CONTROL_RADIUS))
                            .border_1()
                            .border_color(theme.border)
                            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.hover))
                            .child(guide_label)
                            .on_click(cx.listener(|_, _: &ClickEvent, window, cx| {
                                assistant::panel::open_guide(window, cx);
                            })),
                    )
                    .into_any_element(),
            ];
            sections.push(section_band(
                "settings-section-assistant",
                asst_title,
                asst_rows,
            ));
        }

        // 8. About
        let about_title = t("settings.aboutTitle");
        let about_desc = t("settings.aboutDescription");
        if matches_query(&query, &[&about_title, &about_desc]) {
            sections.push(section_band(
                "settings-section-about",
                about_title,
                vec![
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(tokens::SPACE_SM * scale))
                        .child(
                            div()
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(
                                    t("about.version")
                                        .replace("{version}", evb_updater::APP_VERSION),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(about_desc),
                        )
                        .into_any_element(),
                ],
            ));
        }

        let search_label = t("settings.search");
        let error_banner = settings.error.map(|key| {
            div()
                .id("settings-page-error")
                .role(Role::Alert)
                .p_3()
                .mt(px(tokens::SPACE_9XL * scale))
                .rounded(px(tokens::CONTROL_RADIUS))
                .border_1()
                .border_color(theme.error)
                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                .text_color(theme.error)
                .child(t(key))
        });

        let search_band = div()
            .id("settings-filter")
            .flex_none()
            .w_full()
            .pb(px(tokens::SPACE_9XL * scale))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("settings-search-wrap")
                    .aria_label(search_label)
                    .w_full()
                    .max_w(px(tokens::CONTENT_WIDTH_SM * scale))
                    .child(page.search.clone()),
            );

        let mut bands = div()
            .id("settings-grid")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&page.scroll)
            .children(error_banner);

        if sections.is_empty() {
            bands = bands.child(
                div()
                    .id("settings-no-results")
                    .role(Role::Status)
                    .pt(px(tokens::SPACE_12XL * scale))
                    .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                    .text_color(theme.muted)
                    .child(t("searchResults.noResults")),
            );
        } else {
            for (index, section) in sections.into_iter().enumerate() {
                bands = bands.child(
                    div()
                        .w_full()
                        .when(index > 0, |d| d.border_t_1().border_color(theme.border))
                        .child(section),
                );
            }
        }

        let main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                let had_text = viewer
                    .controls
                    .settings_page
                    .as_ref()
                    .is_some_and(|p| !p.search.read(cx).text().is_empty());
                if had_text {
                    if let Some(page) = &viewer.controls.settings_page {
                        page.search.update(cx, Field::clear_text);
                    }
                    cx.notify();
                } else {
                    viewer.close_settings_page(window, cx);
                }
                cx.stop_propagation();
            }))
            .child(search_band)
            .child(bands)
            .into_any_element();

        self.start_shell(StartRailSection::Settings, main, window, cx)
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
    fn start_layout_matches_stable_rail_and_column_breakpoints() {
        // 1024px macOS reference window: side rail + two-column settings rows.
        let mac = start_layout(1024.0, 1.0);
        assert!(mac.side_rail);
        assert!(mac.two_column_rows);

        // 800px window (< 880px): rail collapses to top row, main stays wide enough for 2 cols.
        let medium = start_layout(800.0, 1.0);
        assert!(!medium.side_rail);
        assert!(medium.two_column_rows);

        // 500px narrow window: rail collapsed and settings rows stack to 1 column.
        let narrow = start_layout(500.0, 1.0);
        assert!(!narrow.side_rail);
        assert!(!narrow.two_column_rows);
    }

    #[gpui::test]
    fn settings_page_opens_renders_and_closes_back_to_start_page(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            // Reset to an empty tab so the unified Start page shell renders.
            viewer.document = None;
            viewer.status = crate::viewport::Status::Empty;
            assert!(!viewer.is_settings_page());
            assert!(viewer.overlay(window, cx).is_some());

            // Opening Settings renders the settings shell and focuses search.
            viewer.open_settings_page(window, cx);
            assert!(viewer.is_settings_page());
            assert!(viewer.overlay(window, cx).is_some());

            // Non-empty search clears cleanly via Field::clear_text; Escape closes back to Start page.
            let search = viewer
                .controls
                .settings_page
                .as_ref()
                .unwrap()
                .search
                .clone();
            search.update(cx, |field, cx| field.set_text("dark", window, cx));
            assert_eq!(search.read(cx).text(), "dark");
            search.update(cx, Field::clear_text);
            assert_eq!(search.read(cx).text(), "");

            let esc = gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse("escape").unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            viewer.on_key(&esc, window, cx);
            assert!(
                !viewer.is_settings_page(),
                "Escape on Settings closes back to Start page"
            );
            assert!(
                viewer.overlay(window, cx).is_some(),
                "closing Settings returns to the unified Start page shell"
            );
        });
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
            "settings.performanceDescription",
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
            "dialogs.combineFiles",
            "menu.combineFiles",
            "about.version",
            "searchResults.noResults",
            "emptyState.start",
            "emptyState.openFileEllipsis",
            "emptyState.openSubtitle",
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
