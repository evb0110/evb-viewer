//! The OCR dialog (A12, section 11.1 items 2 and 4), after Electron's `OcrPopup.vue`,
//! `OcrLanguagePicker.vue` and `useOcrPopupPresenter.ts`. It edits the document's OCR settings and
//! shows the document's run; the run itself belongs to the shared document, so closing the dialog,
//! switching tabs or opening another book leaves it going.
//!
//! Everything the dialog offers is one list of rows that the keyboard walks with Tab, Up and Down
//! and activates with Enter or Space; Left and Right step a row that has values. The language search
//! field takes the text and Enter adds its first match, as in Electron.
use super::{Dialog, Panel, Viewer};
use crate::{
    field::{self, Field},
    ocr::{
        chooser::{
            self, Display, Group, PageRange, Policy, Preprocessing, Quality, Segmentation,
            Settings as Choice,
        },
        models::State,
        registry,
        session::{self, Outcome, Status},
    },
    shell::{
        settings::Settings,
        status,
        theme::{KeyboardControl, Theme},
    },
    workspace::document::SharedDocument,
};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable, KeyDownEvent,
    MouseButton, MouseDownEvent, Role, SharedString, Subscription, Window, div, prelude::*, px,
    relative,
};
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Main,
    Languages,
    Options,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    PageRange,
    Languages,
    Policy,
    Options,
    Start,
    Close,
    Promote(&'static str),
    Remove(&'static str),
    Toggle(&'static str),
    Quality,
    Preprocessing,
    Segmentation,
    Defaults,
    EditorCancel,
    EditorDone,
    Stop,
    Hide,
    Acknowledge,
    ExportDocx,
}

impl Act {
    fn id(self) -> SharedString {
        match self {
            Self::Promote(code) => format!("ocr-promote-{code}").into(),
            Self::Remove(code) => format!("ocr-remove-{code}").into(),
            Self::Toggle(code) => format!("ocr-language-{code}").into(),
            other => format!("ocr-{other:?}").to_lowercase().into(),
        }
    }
}

struct Row {
    act: Act,
    label: String,
    value: String,
    help: Option<String>,
    enabled: bool,
    toggled: Option<bool>,
}

enum Item {
    Row(Row),
    Heading(String),
    Note { text: String, alert: bool },
    Outcome { title: String, warn: bool },
    Field(Entity<Field>),
    Progress(String, Option<f32>),
}

pub(in crate::viewport) struct OcrDialog {
    page: Page,
    /// What the languages or options page stages until Done (`useOcrPopupEditor`).
    draft: Option<Choice>,
    search: Entity<Field>,
    custom: Entity<Field>,
    /// Each model's state; `None` while it is being read.
    states: Option<HashMap<&'static str, State>>,
    /// The session generation `states` was read at.
    read_at: Option<u64>,
    /// A run finished while this panel was open. Returning to old results is silent.
    announce_result: bool,
    /// A refusal to start, as a message key.
    refusal: Option<&'static str>,
    _changes: Vec<Subscription>,
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

impl Viewer {
    fn ocr_document(&self) -> Option<Entity<SharedDocument>> {
        self.shared().cloned()
    }

    /// A12: opens the dialog on the document's settings and run.
    pub(in crate::viewport) fn open_ocr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.ocr_document() else {
            return;
        };
        let custom_text = document.read(cx).ocr.settings.custom.clone();
        let search = cx.new(|cx| Field::search("", cx));
        let custom = cx.new(|cx| Field::search(&custom_text, cx));
        let changes = vec![
            cx.observe(&search, |viewer, _, cx| {
                if let Some(dialog) = &mut viewer.controls.dialog {
                    dialog.selected = 0;
                }
                cx.notify();
            }),
            cx.observe(&custom, |viewer, field, cx| {
                let text = field.read(cx).text().replace('–', "-");
                if let Some(document) = viewer.ocr_document() {
                    document.update(cx, |document, cx| {
                        if !document.ocr.active() && document.ocr.settings.custom != text {
                            document.ocr.settings.custom = text;
                            cx.notify();
                        }
                    });
                }
            }),
            cx.observe(&document, |viewer, _, cx| viewer.refresh_ocr_states(cx)),
        ];
        self.show_panel(
            Panel::Ocr(Box::new(OcrDialog {
                page: Page::Main,
                draft: None,
                search,
                custom,
                states: None,
                read_at: None,
                announce_result: false,
                refusal: None,
                _changes: changes,
            })),
            window,
            cx,
        );
        self.refresh_ocr_states(cx);
    }

    /// Reads every model's state off the interface thread, again after each run.
    fn refresh_ocr_states(&mut self, cx: &mut Context<Self>) {
        let Some(document) = self.ocr_document() else {
            return;
        };
        let generation = document.read(cx).ocr.generation;
        let Some(dialog) = self.ocr_dialog_mut() else {
            return;
        };
        if dialog.read_at == Some(generation) {
            return;
        }
        dialog.announce_result = dialog.read_at.replace(generation).is_some();
        // An outcome displayed in this dialog does not need a second
        // announcement from the status bar when the dialog closes.
        if document.read(cx).ocr.unseen {
            document.update(cx, |document, cx| {
                document.ocr.unseen = false;
                cx.notify();
            });
        }
        let models = session::models(cx);
        let task = cx
            .background_executor()
            .spawn(async move { session::states(&models) });
        cx.spawn(async move |viewer, cx| {
            let states = task.await;
            let _ = viewer.update(cx, |viewer, cx| {
                if let Some(dialog) = viewer.ocr_dialog_mut()
                    && dialog.read_at == Some(generation)
                {
                    dialog.states = Some(states);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn ocr_dialog_mut(&mut self) -> Option<&mut OcrDialog> {
        match &mut self.controls.dialog {
            Some(Dialog {
                panel: Panel::Ocr(dialog),
                ..
            }) => Some(dialog),
            _ => None,
        }
    }

    fn ocr_dialog(&self) -> Option<&OcrDialog> {
        match &self.controls.dialog {
            Some(Dialog {
                panel: Panel::Ocr(dialog),
                ..
            }) => Some(dialog),
            _ => None,
        }
    }

    fn ocr_items(&self, dialog: &OcrDialog, cx: &App) -> (String, Vec<Item>) {
        let Some(document) = self.shared() else {
            return (String::new(), Vec::new());
        };
        let document = document.read(cx);
        let strings = &cx.global::<Settings>().active.strings;
        let session = &document.ocr;
        let form = dialog.draft.as_ref().unwrap_or(&session.settings);
        let failed = session.failed_models();
        let states = dialog.states.as_ref();
        let state = |code: &'static str| {
            states
                .and_then(|states| states.get(code).copied())
                .unwrap_or(State::Missing)
        };
        let t = |key: &'static str| strings.text(key).to_owned();
        let mut items = Vec::new();
        let row = |act, label: String, value: String, enabled: bool| {
            Item::Row(Row {
                act,
                label,
                value,
                help: None,
                enabled,
                toggled: None,
            })
        };
        let total = self.pages().len() as u32;
        match (&session.status, dialog.page) {
            (Status::Running(_) | Status::Applying, _) => {
                let (line, percent) = session::progress(&session.status, strings);
                items.push(Item::Progress(line, percent));
                items.push(row(
                    Act::Stop,
                    t("ocr.cancel"),
                    String::new(),
                    !session.stopping,
                ));
                items.push(row(Act::Hide, t("common.hide"), String::new(), true));
                (t("ocr.runTitle"), items)
            }
            (
                Status::Finished(outcome @ (Outcome::Applied { .. } | Outcome::NothingToDo { .. })),
                _,
            ) => {
                let (title, warn, lines) = session::outcome(outcome, strings);
                items.push(Item::Outcome { title, warn });
                for line in lines {
                    items.push(Item::Note {
                        text: line,
                        alert: warn,
                    });
                }
                items.push(row(
                    Act::Acknowledge,
                    t("common.close"),
                    String::new(),
                    true,
                ));
                items.push(row(
                    Act::ExportDocx,
                    t("ocr.exportDocx"),
                    String::new(),
                    !self.exporting(),
                ));
                (t("ocr.runTitle"), items)
            }
            (_, Page::Main) => {
                if let Status::Finished(outcome) = &session.status {
                    let (title, warn, lines) = session::outcome(outcome, strings);
                    items.push(Item::Outcome { title, warn });
                    for text in lines {
                        items.push(Item::Note { text, alert: warn });
                    }
                }
                if let Some(key) = dialog.refusal {
                    items.push(Item::Note {
                        text: t(key),
                        alert: true,
                    });
                }
                let range = match form.page_range {
                    PageRange::All => strings.count("ocr.allPages", total as usize),
                    PageRange::Current => session::fill(
                        strings.text("ocr.currentPage"),
                        &[("page", self.page.to_string())],
                    ),
                    PageRange::Custom => t("ocr.customRange"),
                };
                items.push(row(Act::PageRange, t("ocr.pages"), range, true));
                if form.page_range == PageRange::Custom {
                    items.push(Item::Field(dialog.custom.clone()));
                    if !form.custom.trim().is_empty()
                        && chooser::custom_problem(&form.custom, total)
                    {
                        items.push(Item::Note {
                            text: session::fill(
                                strings.text("ocr.invalidRange"),
                                &[("total", total.to_string())],
                            ),
                            alert: true,
                        });
                    }
                }
                items.push(row(
                    Act::Languages,
                    t("ocr.languages"),
                    format!("{} ›", form.summary(strings)),
                    true,
                ));
                if states.is_none() {
                    items.push(Item::Note {
                        text: t("ocr.languagePicker.inventoryLoading"),
                        alert: false,
                    });
                }
                let (label, help) = form.policy.label();
                items.push(Item::Row(Row {
                    act: Act::Policy,
                    label: t("ocr.supersession.label"),
                    value: t(label),
                    help: Some(t(help)),
                    enabled: true,
                    toggled: None,
                }));
                items.push(row(
                    Act::Options,
                    t("ocr.options"),
                    format!("{} ›", form.options_summary(strings)),
                    true,
                ));
                let downloads = form.download_count(&state);
                if states.is_some() && downloads > 0 {
                    items.push(Item::Note {
                        text: strings.count("ocr.languagePicker.packs", downloads),
                        alert: false,
                    });
                }
                items.push(row(Act::Close, t("common.cancel"), String::new(), true));
                let start = if downloads > 0 {
                    "ocr.languagePicker.downloadAndStart"
                } else {
                    "ocr.languagePicker.startWithoutDownload"
                };
                let valid = (1..=registry::MAX_LANGUAGES_PER_PAGE).contains(&form.languages.len());
                items.push(row(
                    Act::Start,
                    t(start),
                    String::new(),
                    states.is_some() && valid && !document.saving,
                ));
                (t("ocr.runTitle"), items)
            }
            (_, Page::Languages) => {
                let query = dialog.search.read(cx).text().to_owned();
                items.push(Item::Field(dialog.search.clone()));
                let Some(_) = states else {
                    items.push(Item::Note {
                        text: t("ocr.languagePicker.inventoryLoading"),
                        alert: false,
                    });
                    items.push(row(
                        Act::EditorCancel,
                        t("common.cancel"),
                        String::new(),
                        true,
                    ));
                    return (t("ocr.recognitionLanguages"), items);
                };
                let all = chooser::items(form, &state, &failed, &query, strings);
                items.push(Item::Heading(format!(
                    "{}  {}",
                    t("ocr.languagePicker.groups.selected"),
                    session::fill(
                        strings.text("ocr.languagePicker.selectionCount"),
                        &[
                            ("selected", form.languages.len().to_string()),
                            ("max", registry::MAX_LANGUAGES_PER_PAGE.to_string()),
                        ],
                    )
                )));
                let shown = |item: &chooser::Item| {
                    let mut label = item.label.clone();
                    if matches!(item.display, Display::Error | Display::Downloading) {
                        label = format!("{label} · {}", strings.text(item.display.key()));
                    }
                    label
                };
                for item in all.iter().filter(|item| item.group == Group::Selected) {
                    let label = shown(item);
                    if item.primary {
                        items.push(Item::Note {
                            text: format!("{label} · {}", t("ocr.languagePicker.primaryBadge")),
                            alert: false,
                        });
                    } else {
                        items.push(row(
                            Act::Promote(item.code),
                            session::fill(
                                strings.text("ocr.languagePicker.makePrimaryAria"),
                                &[("language", item.label.clone())],
                            ),
                            t("ocr.languagePicker.makePrimary"),
                            true,
                        ));
                    }
                    if !item.last {
                        items.push(row(
                            Act::Remove(item.code),
                            session::fill(
                                strings.text("ocr.languagePicker.removeAria"),
                                &[("language", label)],
                            ),
                            "×".to_owned(),
                            true,
                        ));
                    }
                }
                let at_limit = form.languages.len() >= registry::MAX_LANGUAGES_PER_PAGE;
                if at_limit {
                    items.push(Item::Note {
                        text: t("ocr.languagePicker.atLimit"),
                        alert: false,
                    });
                }
                let mut any = false;
                for (group, heading) in [
                    (Group::Installed, "ocr.languagePicker.groups.installed"),
                    (Group::Missing, "ocr.languageModelState.missing"),
                ] {
                    let members: Vec<_> = all.iter().filter(|item| item.group == group).collect();
                    if members.is_empty() {
                        continue;
                    }
                    any = true;
                    items.push(Item::Heading(t(heading)));
                    for item in members {
                        items.push(Item::Row(Row {
                            act: Act::Toggle(item.code),
                            label: shown(item),
                            value: item.code.to_owned(),
                            help: None,
                            enabled: !item.disabled,
                            toggled: Some(false),
                        }));
                    }
                }
                if !any {
                    items.push(Item::Note {
                        text: t("ocr.languagePicker.noResults"),
                        alert: false,
                    });
                }
                if form.languages.len() > 1 {
                    items.push(Item::Note {
                        text: t("ocr.languagePicker.multiLanguageNote"),
                        alert: false,
                    });
                }
                items.push(row(
                    Act::EditorCancel,
                    t("common.cancel"),
                    String::new(),
                    true,
                ));
                items.push(row(Act::EditorDone, t("ocr.done"), String::new(), true));
                (t("ocr.recognitionLanguages"), items)
            }
            (_, Page::Options) => {
                for (act, label, (value, help)) in [
                    (
                        Act::Quality,
                        "ocr.qualityProfile.label",
                        form.quality.label(),
                    ),
                    (
                        Act::Preprocessing,
                        "ocr.preprocessing.label",
                        form.preprocessing.label(),
                    ),
                    (
                        Act::Segmentation,
                        "ocr.pageSegmentation.label",
                        form.segmentation.label(),
                    ),
                ] {
                    items.push(Item::Row(Row {
                        act,
                        label: t(label),
                        value: t(value),
                        help: Some(t(help)),
                        enabled: true,
                        toggled: None,
                    }));
                }
                items.push(row(
                    Act::Defaults,
                    t("ocr.useDefaults"),
                    String::new(),
                    true,
                ));
                items.push(row(Act::EditorDone, t("ocr.done"), String::new(), true));
                (t("ocr.recognitionOptions"), items)
            }
        }
    }

    /// The enabled rows, in order: what the keyboard walks.
    /// The ids of the rows the keyboard walks, in order, for the diagnostic log.
    pub(super) fn ocr_row_ids(&self, cx: &App) -> Vec<String> {
        self.ocr_targets(cx)
            .into_iter()
            .map(|act| act.id().to_string())
            .collect()
    }

    fn ocr_targets(&self, cx: &App) -> Vec<Act> {
        let Some(dialog) = self.ocr_dialog() else {
            return Vec::new();
        };
        self.ocr_items(dialog, cx)
            .1
            .into_iter()
            .filter_map(|item| match item {
                Item::Row(row) if row.enabled => Some(row.act),
                _ => None,
            })
            .collect()
    }

    fn edit_ocr(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Choice)) {
        if let Some(dialog) = self.ocr_dialog_mut()
            && let Some(draft) = &mut dialog.draft
        {
            change(draft);
            cx.notify();
            return;
        }
        if let Some(document) = self.ocr_document() {
            document.update(cx, |document, cx| {
                if !document.ocr.active() {
                    change(&mut document.ocr.settings);
                    cx.notify();
                }
            });
        }
    }

    fn ocr_editor(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self
            .ocr_document()
            .map(|document| document.read(cx).ocr.settings.clone())
            .unwrap_or_default();
        let Some(dialog) = self.ocr_dialog_mut() else {
            return;
        };
        dialog.page = page;
        dialog.announce_result = false;
        dialog.draft = (page != Page::Main).then_some(settings);
        let search = dialog.search.clone();
        search.update(cx, |field, cx| {
            field.clear_text(cx);
        });
        if let Some(dialog) = &mut self.controls.dialog {
            dialog.selected = 0;
            dialog.scroll = Default::default();
            if page == Page::Languages {
                window.focus(&search.focus_handle(cx), cx);
            } else {
                window.focus(&dialog.focus, cx);
            }
        }
        cx.notify();
    }

    fn close_ocr_editor(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (draft, page) = match self.ocr_dialog_mut() {
            Some(dialog) => (dialog.draft.take(), dialog.page),
            None => return,
        };
        if save && let Some(draft) = draft {
            self.edit_ocr(cx, |settings| *settings = draft);
        }
        self.ocr_editor(Page::Main, window, cx);
        // Focus returns to the row that opened the page.
        let opener = if page == Page::Options {
            Act::Options
        } else {
            Act::Languages
        };
        let at = self.ocr_targets(cx).iter().position(|act| *act == opener);
        if let (Some(at), Some(dialog)) = (at, &mut self.controls.dialog) {
            dialog.selected = at;
        }
    }

    fn ocr_activate(
        &mut self,
        act: Act,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input(
            "ocr",
            serde_json::json!({"act": act.id().to_string(), "delta": delta}),
        );
        match act {
            Act::PageRange => {
                self.edit_ocr(cx, |s| {
                    s.page_range = chooser::step(
                        &[PageRange::All, PageRange::Current, PageRange::Custom],
                        s.page_range,
                        delta,
                    )
                });
                // `focusCustomRange`: a custom range is typed next.
                let custom = self
                    .ocr_document()
                    .is_some_and(|d| d.read(cx).ocr.settings.page_range == PageRange::Custom);
                if custom && let Some(dialog) = self.ocr_dialog() {
                    window.focus(&dialog.custom.focus_handle(cx), cx);
                }
            }
            Act::Policy => self.edit_ocr(cx, |s| {
                s.policy = chooser::step(&Policy::ALL, s.policy, delta)
            }),
            Act::Quality => self.edit_ocr(cx, |s| {
                s.set_quality(chooser::step(&Quality::ALL, s.quality, delta))
            }),
            Act::Preprocessing => self.edit_ocr(cx, |s| {
                s.preprocessing = chooser::step(&Preprocessing::ALL, s.preprocessing, delta)
            }),
            Act::Segmentation => self.edit_ocr(cx, |s| {
                s.segmentation = chooser::step(&Segmentation::ALL, s.segmentation, delta)
            }),
            Act::Defaults => self.edit_ocr(cx, Choice::reset_options),
            Act::Promote(_) | Act::Remove(_) | Act::Toggle(_) => {
                self.edit_ocr(cx, |s| match act {
                    Act::Promote(code) => s.promote(code),
                    Act::Remove(code) | Act::Toggle(code) => s.toggle(code),
                    _ => {}
                });
                // `changeLanguage`: the query clears and the search takes the keyboard for the next choice.
                if let Some(dialog) = self.ocr_dialog_mut() {
                    let search = dialog.search.clone();
                    search.update(cx, |field, cx| {
                        field.clear_text(cx);
                    });
                    window.focus(&search.focus_handle(cx), cx);
                }
            }
            Act::Languages => self.ocr_editor(Page::Languages, window, cx),
            Act::Options => self.ocr_editor(Page::Options, window, cx),
            Act::EditorCancel => self.close_ocr_editor(false, window, cx),
            Act::EditorDone => self.close_ocr_editor(true, window, cx),
            Act::Start => self.start_ocr(cx),
            Act::Stop => {
                if let Some(document) = self.ocr_document() {
                    document.update(cx, |document, cx| document.cancel_ocr(cx));
                }
            }
            Act::Acknowledge => {
                if let Some(document) = self.ocr_document() {
                    document.update(cx, |document, cx| {
                        document.ocr.status = Status::Idle;
                        cx.notify();
                    });
                }
                self.dismiss(window, cx);
            }
            Act::ExportDocx => {
                self.dismiss(window, cx);
                self.open_output(
                    crate::shell::commands::Action::Reader(
                        crate::shell::catalog::Command::ExportDocx,
                    ),
                    window,
                    cx,
                );
            }
            Act::Close | Act::Hide => self.dismiss(window, cx),
        }
        cx.notify();
    }

    fn start_ocr(&mut self, cx: &mut Context<Self>) {
        let Some(document) = self.ocr_document() else {
            return;
        };
        let total = self.pages().len() as u32;
        let current = self.page as u32;
        let shown = self.shown_generation();
        let refusal = document.update(cx, |document, cx| {
            // The current page and the selection are where this view shows them (T3).
            if document.current(shown).is_err() {
                return Some("errors.pageOps.changed");
            }
            let Some(pages) = document.ocr.settings.pages(current, total) else {
                return Some("errors.ocr.noValidPages");
            };
            document.start_ocr(pages, cx).err()
        });
        if let Some(dialog) = self.ocr_dialog_mut() {
            dialog.refusal = refusal;
        }
        if let Some(dialog) = &mut self.controls.dialog {
            dialog.selected = 0;
        }
    }

    /// Keys while the dialog is open. Returns whether the dialog took the key.
    pub(super) fn ocr_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(dialog) = self.ocr_dialog() else {
            return false;
        };
        let key = event.keystroke.key.as_str();
        let shift = event.keystroke.modifiers.shift;
        let in_field = dialog.search.focus_handle(cx).is_focused(window)
            || dialog.custom.focus_handle(cx).is_focused(window);
        let page = dialog.page;
        let targets = self.ocr_targets(cx);
        let Some(state) = &mut self.controls.dialog else {
            return false;
        };
        let len = targets.len();
        match key {
            "escape" if !in_field => {
                if page == Page::Main {
                    self.dismiss(window, cx);
                } else {
                    self.close_ocr_editor(false, window, cx);
                }
            }
            "tab" | "down" | "up" if len > 0 && !(in_field && key != "tab") => {
                let back = key == "up" || (key == "tab" && shift);
                state.selected = if in_field {
                    if back { len - 1 } else { 0 }
                } else if back {
                    (state.selected + len - 1) % len
                } else {
                    (state.selected + 1) % len
                };
                state.scroll.scroll_to_item(state.selected);
                window.focus(&state.focus, cx);
                cx.notify();
            }
            "left" | "right" if !in_field => {
                if let Some(&act) = targets.get(state.selected)
                    && matches!(
                        act,
                        Act::PageRange
                            | Act::Policy
                            | Act::Quality
                            | Act::Preprocessing
                            | Act::Segmentation
                    )
                {
                    self.ocr_activate(act, if key == "left" { -1 } else { 1 }, window, cx);
                }
            }
            "space" | "enter" if !in_field && !event.is_held => {
                if let Some(&act) = targets.get(state.selected) {
                    self.ocr_activate(act, 1, window, cx);
                }
            }
            _ => {}
        }
        true
    }

    /// Enter in the language search adds its first match (`selectFirstResult`).
    fn ocr_commit_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.ocr_dialog() else {
            return;
        };
        if !dialog.search.focus_handle(cx).is_focused(window) {
            return;
        }
        let first = self
            .ocr_targets(cx)
            .into_iter()
            .find(|act| matches!(act, Act::Toggle(_)));
        if let Some(act) = first {
            self.ocr_activate(act, 1, window, cx);
        }
    }

    /// Escape in a field: a query clears first, then the page closes (`dismissEditor`).
    fn ocr_cancel_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.ocr_dialog() else {
            return;
        };
        let search = dialog.search.clone();
        if dialog.page == Page::Main {
            self.dismiss(window, cx);
        } else if !search.read(cx).text().is_empty() {
            search.update(cx, |field, cx| {
                field.clear_text(cx);
            });
        } else {
            self.close_ocr_editor(false, window, cx);
        }
    }

    pub(super) fn ocr_overlay(
        &self,
        dialog: &Dialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Panel::Ocr(ocr) = &dialog.panel else {
            return div().into_any_element();
        };
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let (title, items) = self.ocr_items(ocr, cx);
        let modal_focused = dialog.focus.is_focused(window);
        let max_body_height = (f32::from(window.viewport_size().height) - 160.0).max(160.0);
        let mut list = div()
            .id("ocr-rows")
            .role(Role::Group)
            .flex()
            .flex_col()
            .gap_1()
            .min_h_0()
            .max_h(px(max_body_height))
            .overflow_y_scroll()
            .track_scroll(&dialog.scroll)
            .on_action(cx.listener(|viewer, _: &field::CommitSearch, window, cx| {
                viewer.ocr_commit_search(window, cx)
            }))
            .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                viewer.ocr_cancel_search(window, cx)
            }));
        let mut target = 0;
        let mut footer_buttons: Vec<(Option<usize>, crate::ui::dialog::ButtonKind, Row)> =
            Vec::new();
        for (index, item) in items.into_iter().enumerate() {
            if let Item::Row(row) = item {
                let footer_kind = match row.act {
                    Act::Start | Act::EditorDone | Act::Acknowledge => {
                        Some(crate::ui::dialog::ButtonKind::Primary)
                    }
                    Act::Close | Act::EditorCancel | Act::Hide | Act::Defaults => {
                        Some(crate::ui::dialog::ButtonKind::Secondary)
                    }
                    Act::Stop => Some(crate::ui::dialog::ButtonKind::Danger),
                    _ => None,
                };
                if let Some(kind) = footer_kind {
                    let position = row.enabled.then(|| {
                        let p = target;
                        target += 1;
                        p
                    });
                    footer_buttons.push((position, kind, row));
                    continue;
                }
                let position = target;
                if row.enabled {
                    target += 1;
                }
                let selected = row.enabled && modal_focused && position == dialog.selected;
                let act = row.act;
                let aria =
                    if row.value.is_empty() || matches!(act, Act::Promote(_) | Act::Remove(_)) {
                        row.label.clone()
                    } else {
                        format!("{} {}", row.label, row.value)
                    };
                let mut element = div()
                    .id(act.id())
                    .role(if row.toggled.is_some() {
                        Role::CheckBox
                    } else {
                        Role::Button
                    })
                    .aria_label(SharedString::from(aria))
                    .aria_selected(selected)
                    .when_some(row.toggled, |s, toggled| {
                        s.aria_toggled(if toggled {
                            accesskit::Toggled::True
                        } else {
                            accesskit::Toggled::False
                        })
                    })
                    .when_some(row.help.clone(), |s, help| s.aria_description(help))
                    .when(selected, |s| s.bg(theme.selected).aria_active_descendant())
                    .flex()
                    .flex_col()
                    .flex_none()
                    .rounded_md()
                    .px_2()
                    .py_2()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .items_center()
                            .gap_3()
                            .child(div().min_w_0().whitespace_normal().child(row.label))
                            .child(
                                div()
                                    .text_color(theme.primary)
                                    .min_w_0()
                                    .whitespace_normal()
                                    .child(row.value),
                            ),
                    )
                    .when_some(row.help, |s, help| {
                        s.child(
                            div()
                                .text_sm()
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(help),
                        )
                    })
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    });
                if !row.enabled {
                    element = element
                        .aria_description(text(cx, "scanCleanup.settingsBadges.values.disabled"));
                }
                element = if row.enabled {
                    element
                        .cursor_pointer()
                        .hover(move |s| s.bg(theme.selected))
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                            viewer.ocr_activate(act, 1, window, cx)
                        }))
                } else {
                    element.opacity(0.45)
                };
                list = list.child(element.into_any_element());
                continue;
            }
            list = list.child(match item {
                Item::Heading(heading) => div()
                    .id(("ocr-heading", index))
                    .role(Role::Heading)
                    .aria_label(SharedString::from(heading.clone()))
                    .pt_2()
                    .text_sm()
                    .text_color(theme.muted)
                    .child(heading)
                    .into_any_element(),
                Item::Note { text, alert } => div()
                    .id(("ocr-note", index))
                    .role(if alert { Role::Alert } else { Role::Note })
                    .aria_label(SharedString::from(text.clone()))
                    .whitespace_normal()
                    .text_sm()
                    .text_color(if alert { theme.warning } else { theme.muted })
                    .child(text)
                    .into_any_element(),
                Item::Field(field) => div().py_1().child(field).into_any_element(),
                Item::Outcome { title, warn } => if ocr.announce_result {
                    status::outcome("ocr-result", title.clone(), warn)
                } else {
                    div()
                        .id("ocr-result")
                        .role(Role::Status)
                        .aria_label(title.clone())
                }
                .whitespace_normal()
                .text_sm()
                .text_color(if warn { theme.warning } else { theme.muted })
                .child(title)
                .into_any_element(),
                Item::Progress(line, percent) => status::progress(
                    "ocr-progress",
                    line.clone(),
                    percent.map(|p| (f64::from(p), 100.)),
                )
                .flex()
                .flex_col()
                .gap_1()
                .whitespace_normal()
                .text_sm()
                .text_color(theme.muted)
                .child(
                    div()
                        .h(px(6.))
                        .w_full()
                        .rounded_full()
                        .bg(theme.border)
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(theme.primary)
                                .w(relative(percent.unwrap_or(15.) / 100.)),
                        ),
                )
                .child(line)
                .into_any_element(),
                Item::Row(_) => unreachable!("handled above"),
            });
        }
        footer_buttons.sort_by_key(|(pos, kind, _)| {
            (matches!(kind, crate::ui::dialog::ButtonKind::Primary), *pos)
        });
        let footer_selected = modal_focused
            .then(|| {
                footer_buttons
                    .iter()
                    .position(|(pos, _, _)| *pos == Some(dialog.selected))
            })
            .flatten();
        let entity = cx.entity();
        let on_dismiss = entity.clone();
        let mut modal = crate::ui::Dialog::new(&dialog.focus, title)
            .width(460.)
            .keyboard(false)
            .selected(footer_selected)
            .on_dismiss(text(cx, "common.close"), move |window, cx| {
                on_dismiss.update(cx, |viewer, cx| viewer.dismiss(window, cx))
            });
        for (_, kind, row) in footer_buttons {
            let act = row.act;
            let entity = entity.clone();
            modal = modal.button(
                crate::ui::DialogButton::new(kind, row.label, move |window, cx| {
                    entity.update(cx, |viewer, cx| viewer.ocr_activate(act, 1, window, cx))
                })
                .disabled(!row.enabled),
            );
        }
        if let Some(name) = self.shared().map(|d| d.read(cx).name()) {
            modal = modal.description(name);
        }
        modal.child(list).into_any_element()
    }

    /// The run's state while no dialog shows it: progress, or an outcome not seen yet.
    pub(in crate::viewport) fn ocr_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.ocr_dialog().is_some() {
            return None;
        }
        let document = self.shared()?.read(cx);
        let session = &document.ocr;
        let strings = &cx.global::<Settings>().active.strings;
        let (message, warn) = match &session.status {
            Status::Running(_) | Status::Applying => {
                let (line, percent) = session::progress(&session.status, strings);
                (
                    status::progress(
                        "ocr-status",
                        line.clone(),
                        percent.map(|p| (f64::from(p), 100.)),
                    )
                    .child(line),
                    false,
                )
            }
            Status::Finished(outcome) if session.unseen => {
                let (title, warn, lines) = session::outcome(outcome, strings);
                let line = match lines.first() {
                    Some(first) => format!("{title} · {first}"),
                    None => title,
                };
                (
                    status::outcome("ocr-status", line.clone(), warn).child(line),
                    warn,
                )
            }
            _ => return None,
        };
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        let running = session.active();
        Some(
            div()
                .flex()
                .flex_none()
                .px_3()
                .py_1()
                .gap_3()
                .items_center()
                .bg(theme.overlay)
                .text_sm()
                .text_color(if warn { theme.warning } else { theme.muted })
                .child(message.flex_1().min_w_0().whitespace_normal())
                .child(
                    div()
                        .id("ocr-status-open")
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .aria_label(text(cx, "textReview.open"))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .cursor_pointer()
                        .text_color(theme.primary)
                        .child(text(cx, "textReview.open"))
                        .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                            viewer.open_ocr(window, cx)
                        })),
                )
                .when(!running, |s| {
                    s.child(
                        div()
                            .id("ocr-status-dismiss")
                            .role(Role::Button)
                            .keyboard_control(theme)
                            .aria_label(text(cx, "common.dismiss"))
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                            .cursor_pointer()
                            .child(text(cx, "common.dismiss"))
                            .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                if let Some(document) = viewer.ocr_document() {
                                    document.update(cx, |document, cx| {
                                        document.ocr.unseen = false;
                                        cx.notify();
                                    });
                                }
                            })),
                    )
                })
                .into_any_element(),
        )
    }
}

impl OcrDialog {
    pub(super) fn focus(&self, cx: &App) -> Option<FocusHandle> {
        (self.page == Page::Languages).then(|| self.search.focus_handle(cx))
    }
}
