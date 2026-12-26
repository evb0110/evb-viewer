//! The OCR dialog (A12, section 11.1 items 2 and 4), matching Stable's `OcrPopup.vue`,
//! `OcrLanguagePicker.vue`, `OcrSettingRow.vue`, and `useOcrPopupPresenter.ts`.
//! It edits the document's OCR settings and shows the document's run; the run itself belongs
//! to the shared document, so closing the dialog, switching tabs or opening another book
//! leaves it going.
use super::{Dialog, Panel, Viewer};
use crate::shell::status::{Message as _, Voice};
use crate::{
    field::{self, Field},
    ocr::{
        chooser::{
            self, Display, Group, PageRange, Policy, Preprocessing, Quality, Segmentation,
            Settings as Choice,
        },
        models::State,
        registry,
        run::Phase,
        session::{self, Outcome, Status},
    },
    shell::{settings::Settings, status, theme::Theme},
    ui::{
        self, Badge, BadgeSize, BadgeTone, BadgeVariant, Checkbox, CheckboxSize, DialogButton,
        IconButton, Kept, ProgressBar, dialog::ButtonKind, tokens,
    },
    workspace::document::SharedDocument,
};
use gpui::{
    AnyElement, App, BoxShadow, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight,
    KeyDownEvent, MouseButton, MouseDownEvent, Role, ScrollStrategy, SharedString, Subscription,
    UniformListScrollHandle, Window, div, point, prelude::*, px, relative, rgba, svg, uniform_list,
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
    /// The text field under Page Range.
    CustomRange,
    /// The language search field.
    Search,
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
    CopyLogs,
    JumpPage {
        page: u32,
        key: u64,
        generation: u64,
    },
}

/// The rows that pick one of several values.
const CHOICES: [Act; 5] = [
    Act::PageRange,
    Act::Policy,
    Act::Quality,
    Act::Preprocessing,
    Act::Segmentation,
];
const PAGE_RANGES: [PageRange; 3] = [PageRange::All, PageRange::Current, PageRange::Custom];

fn position<T: PartialEq>(all: &[T], value: &T) -> usize {
    all.iter().position(|item| item == value).unwrap_or(0)
}

fn choice_index(act: Act, settings: &Choice) -> usize {
    match act {
        Act::PageRange => position(&PAGE_RANGES, &settings.page_range),
        Act::Policy => position(&Policy::ALL, &settings.policy),
        Act::Quality => position(&Quality::ALL, &settings.quality),
        Act::Preprocessing => position(&Preprocessing::ALL, &settings.preprocessing),
        Act::Segmentation => position(&Segmentation::ALL, &settings.segmentation),
        _ => 0,
    }
}

fn choose(act: Act, settings: &mut Choice, index: usize) {
    match act {
        Act::PageRange => settings.page_range = PAGE_RANGES[index],
        Act::Policy => settings.policy = Policy::ALL[index],
        Act::Quality => settings.set_quality(Quality::ALL[index]),
        Act::Preprocessing => settings.preprocessing = Preprocessing::ALL[index],
        Act::Segmentation => settings.segmentation = Segmentation::ALL[index],
        _ => {}
    }
}

impl Act {
    fn id(self) -> SharedString {
        match self {
            Self::Promote(code) => format!("ocr-promote-{code}").into(),
            Self::Remove(code) => format!("ocr-remove-{code}").into(),
            Self::Toggle(code) => format!("ocr-language-{code}").into(),
            Self::JumpPage { page, .. } => format!("ocr-low-confidence-page-{page}").into(),
            other => format!("ocr-{other:?}").to_lowercase().into(),
        }
    }
}

struct FooterAction {
    act: Act,
    kind: ButtonKind,
    label: String,
    icon: Option<&'static str>,
    enabled: bool,
    leading: bool,
}

impl FooterAction {
    fn new(act: Act, kind: ButtonKind, label: String) -> Self {
        Self {
            act,
            kind,
            label,
            icon: None,
            enabled: true,
            leading: false,
        }
    }

    fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }

    fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    fn leading(mut self) -> Self {
        self.leading = true;
        self
    }
}

pub(in crate::viewport) struct OcrDialog {
    page: Page,
    /// What the languages or options page stages until Done (`useOcrPopupEditor`).
    draft: Option<Choice>,
    edited: Vec<Act>,
    search: Entity<Field>,
    custom: Entity<Field>,
    search_frame: Entity<ui::SearchField>,
    choices: Vec<(Act, Entity<ui::Select<usize>>)>,
    /// Diagnostics of the last failed or partial run are on the clipboard.
    logs_copied: bool,
    /// Each model's state keyed by `Some(generation)` (`None` when seeded from
    /// `document.ocr.cached_states` on reopen so installed languages never flash
    /// as downloads during the background refresh).
    states: Kept<Option<(u64, u64)>, HashMap<&'static str, State>>,
    /// Whether this dialog has already refreshed at least once (returning to old
    /// results on reopen is silent; a run finishing while open announces).
    refreshed_generation: Option<u64>,
    /// A run finished while this panel was open. Returning to old results is silent.
    announce_result: bool,
    /// A refusal to start, as a message key.
    refusal: Option<&'static str>,
    /// Whether the user has started keyboard navigation on the current page.
    /// Keeps the initial open state visually calm (no focus ring until Tab/Arrows).
    keyboard_nav: bool,
    /// Keeps finished OCR results when closing to inspect a low-confidence page or export.
    pub(in crate::viewport) preserve_results: bool,
    low_confidence_scroll: UniformListScrollHandle,
    reveal_language: std::cell::Cell<bool>,
    _changes: Vec<Subscription>,
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

fn custom_range_invalid(settings: &Choice, custom: &str, total: u32) -> bool {
    settings.page_range == PageRange::Custom && chooser::custom_pages(custom, total).is_none()
}

fn inset_focus_ring(color: gpui::Hsla, width: f32) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color,
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(width),
        inset: true,
    }]
}

impl Viewer {
    fn ocr_document(&self) -> Option<Entity<SharedDocument>> {
        self.shared().cloned()
    }

    /// A12: opens the dialog on the document's settings and run.
    pub(crate) fn open_ocr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.ocr_document() else {
            return;
        };
        let (settings, cached_states) = document.update(cx, |doc, cx| {
            // The notice told a clean result already: the choices for the next run come first.
            // Keep results when the run warned or when unseen low-confidence pages wait to be checked.
            let low_confidence = doc.ocr_low_confidence_pages();
            if let Status::Finished(
                outcome @ (Outcome::Applied { .. } | Outcome::NothingToDo { .. }),
            ) = &doc.ocr.status
                && !session::outcome(
                    outcome,
                    low_confidence.len(),
                    doc.dirty(),
                    &cx.global::<Settings>().active.strings,
                )
                .1
                && !(doc.ocr.unseen && !low_confidence.is_empty())
            {
                doc.ocr.clear_finished();
            }
            doc.ocr.offer_languages(cx);
            (doc.ocr.settings.clone(), doc.ocr.cached_states.clone())
        });
        let search_label = text(cx, "ocr.languagePicker.searchPlaceholder");
        let custom_label = text(cx, "ocr.customRange");
        let search = cx.new(|cx| Field::inline_search("", search_label, cx));
        let custom = cx.new(|cx| Field::inline_search(&settings.custom, custom_label, cx));
        let search_frame = ui::SearchField::from_field(search.clone(), cx);
        let choices: Vec<_> = CHOICES
            .into_iter()
            .map(|act| {
                let options = self
                    .ocr_choice_labels(act, cx)
                    .into_iter()
                    .enumerate()
                    .map(|(index, label)| ui::SelectOption::new(index, label))
                    .collect();
                let select = ui::Select::new(options, Some(choice_index(act, &settings)), cx);
                (act, select)
            })
            .collect();
        let _ = session::models(cx);
        let mut changes = vec![
            cx.observe_global::<session::Shared>(|viewer, cx| viewer.refresh_ocr_states(cx)),
            cx.observe(&search, |viewer, _, cx| {
                if let Some(dialog) = &mut viewer.controls.dialog {
                    dialog.selected = 0;
                }
                cx.notify();
            }),
            cx.observe(&custom, |viewer, field, cx| {
                let text = field.read(cx).text().to_owned();
                if let Some(document) = viewer.ocr_document() {
                    document.update(cx, |document, cx| {
                        if !document.ocr.active() && document.ocr.settings.custom != text {
                            document.ocr.settings.custom = text;
                            cx.notify();
                        }
                    });
                }
            }),
            cx.observe(&document, |viewer, _, cx| {
                viewer.refresh_ocr_states(cx);
                viewer.sync_ocr_choices(cx);
            }),
        ];
        for (act, select) in &choices {
            let act = *act;
            changes.push(cx.subscribe_in(
                select,
                window,
                move |viewer, _, event: &ui::SelectChanged<usize>, window, cx| {
                    let index = event.0;
                    viewer.input(
                        "ocr",
                        serde_json::json!({"act": act.id().to_string(), "choice": index}),
                    );
                    if let Some(dialog) = viewer.ocr_dialog_mut()
                        && dialog.draft.is_some()
                        && matches!(act, Act::Quality | Act::Preprocessing | Act::Segmentation)
                        && !dialog.edited.contains(&act)
                    {
                        dialog.edited.push(act);
                    }
                    viewer.edit_ocr(cx, |s| choose(act, s, index));
                    viewer.focus_custom_range(act, window, cx);
                },
            ));
            // A closed list hands the keyboard back to the dialog's rows.
            changes.push(cx.observe_in(select, window, |viewer, select, window, cx| {
                if !select.read(cx).is_open()
                    && let Some(ocr) = viewer.ocr_dialog()
                    && !ocr.custom.focus_handle(cx).is_focused(window)
                    && !ocr.search.focus_handle(cx).is_focused(window)
                    && let Some(dialog) = &viewer.controls.dialog
                {
                    window.focus(&dialog.focus, cx);
                }
            }));
        }
        let mut states = Kept::new();
        if let Some(cached) = cached_states {
            states.set_ready(None, cached);
        }
        self.show_panel(
            Panel::Ocr(Box::new(OcrDialog {
                page: Page::Main,
                draft: None,
                edited: Vec::new(),
                search,
                custom,
                search_frame,
                choices,
                logs_copied: false,
                states,
                refreshed_generation: None,
                announce_result: false,
                refusal: None,
                keyboard_nav: false,
                preserve_results: false,
                low_confidence_scroll: UniformListScrollHandle::new(),
                reveal_language: Default::default(),
                _changes: changes,
            })),
            window,
            cx,
        );
        self.refresh_ocr_states(cx);
    }

    /// Reads every model's state off the interface thread, again after each run,
    /// keeping the last known states visible while the refresh runs.
    fn refresh_ocr_states(&mut self, cx: &mut Context<Self>) {
        let Some(document) = self.ocr_document() else {
            return;
        };
        let generation = document.read(cx).ocr.generation;
        let models = session::models(cx);
        let key = Some((generation, session::model_generation(cx)));
        let started = {
            let Some(dialog) = self.ocr_dialog_mut() else {
                return;
            };
            dialog.states.load(
                key,
                cx,
                |viewer| viewer.ocr_dialog_mut().map(|d| &mut d.states),
                move || session::states(&models),
                |viewer, _, states, cx| {
                    if let Some(doc) = viewer.ocr_document() {
                        doc.update(cx, |doc, _| {
                            doc.ocr.cached_states = Some(states.clone());
                        });
                    }
                    states
                },
            )
        };
        if !started {
            return;
        }
        if let Some(dialog) = self.ocr_dialog_mut()
            && dialog.refreshed_generation != Some(generation)
        {
            dialog.announce_result = dialog.refreshed_generation.replace(generation).is_some();
            dialog.logs_copied = false;
        }
        // An outcome displayed in this dialog does not need a second
        // announcement from the status bar when the dialog closes.
        if document.read(cx).ocr.unseen {
            document.update(cx, |document, cx| {
                document.ocr.unseen = false;
                cx.notify();
            });
        }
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

    fn ocr_choice_labels(&self, act: Act, cx: &App) -> Vec<String> {
        let strings = &cx.global::<Settings>().active.strings;
        let t = |key: &'static str| strings.text(key).to_owned();
        match act {
            Act::PageRange => {
                let total = self.pages().len();
                let all_label = strings
                    .count("ocr.allPages", total)
                    .replace(&total.to_string(), &strings.format_uint(total as u64));
                vec![
                    all_label,
                    session::fill(
                        strings.text("ocr.currentPage"),
                        &[("page", strings.format_uint(self.page as u64))],
                    ),
                    t("ocr.customRange"),
                ]
            }
            Act::Policy => Policy::ALL.map(|v| t(v.label().0)).to_vec(),
            Act::Quality => Quality::ALL.map(|v| t(v.label().0)).to_vec(),
            Act::Preprocessing => Preprocessing::ALL.map(|v| t(v.label().0)).to_vec(),
            Act::Segmentation => Segmentation::ALL.map(|v| t(v.label().0)).to_vec(),
            _ => Vec::new(),
        }
    }

    /// Shows the edited settings in the lists: a choice can change another row's value.
    fn sync_ocr_choices(&mut self, cx: &mut Context<Self>) {
        let Some(document) = self.ocr_document() else {
            return;
        };
        let Some(dialog) = self.ocr_dialog() else {
            return;
        };
        let form = dialog
            .draft
            .as_ref()
            .unwrap_or(&document.read(cx).ocr.settings);
        let values: Vec<_> = dialog
            .choices
            .iter()
            .map(|(act, select)| (select.clone(), choice_index(*act, form)))
            .collect();
        for (select, index) in values {
            select.update(cx, |select, cx| select.set_selected(Some(index), cx));
        }
    }

    /// The diagnostics a failed or partial run leaves, for a bug report.
    fn copy_ocr_logs(&mut self, cx: &mut Context<Self>) {
        let Some(document) = self.ocr_document() else {
            return;
        };
        let session = &document.read(cx).ocr;
        let Some((run, outcome)) = session
            .run
            .as_ref()
            .and_then(|run| Some((run, run.outcome()?)))
        else {
            return;
        };
        let report = format!(
            "EVB Viewer OCR diagnostics\npages={:?}\nsettings={:?}\noutcome={outcome:?}",
            run.pages, run.settings,
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(report));
        if let Some(dialog) = self.ocr_dialog_mut() {
            dialog.logs_copied = true;
        }
    }

    /// The ids of the rows the keyboard walks, in order, for the diagnostic log.
    pub(super) fn ocr_row_ids(&self, cx: &App) -> Vec<String> {
        self.ocr_targets(cx)
            .into_iter()
            .map(|act| act.id().to_string())
            .collect()
    }

    /// Enabled interactive targets in visual order: what keyboard navigation walks.
    fn ocr_targets(&self, cx: &App) -> Vec<Act> {
        let Some(dialog) = self.ocr_dialog() else {
            return Vec::new();
        };
        let Some(document) = self.shared() else {
            return Vec::new();
        };
        let document = document.read(cx);
        let strings = &cx.global::<Settings>().active.strings;
        let session = &document.ocr;
        let form = dialog.draft.as_ref().unwrap_or(&session.settings);
        let failed = session.failed_models();
        let states = dialog.states.shown();
        let state = |code: &'static str| {
            states
                .and_then(|states| states.get(code).copied())
                .unwrap_or(State::Missing)
        };
        let total = self.pages().len() as u32;
        let mut targets = Vec::new();
        match (&session.status, dialog.page) {
            (Status::Running(_), _) => {
                // The first one is what Enter does in a window that was only opened to look.
                targets.push(Act::Hide);
                if !session.stopping {
                    targets.push(Act::Stop);
                }
            }
            (Status::Applying, _) => {
                targets.push(Act::Hide);
            }
            (
                Status::Finished(outcome @ (Outcome::Applied { .. } | Outcome::NothingToDo { .. })),
                _,
            ) => {
                let low_confidence = document.ocr_low_confidence_pages();
                let (_, warn, _) =
                    session::outcome(outcome, low_confidence.len(), document.dirty(), strings);
                // Close comes first so Enter closes the dialog instead of jumping away;
                // low-confidence pages share a single Tab stop and walk with Up/Down.
                targets.push(Act::Acknowledge);
                if !self.exporting() {
                    targets.push(Act::ExportDocx);
                }
                if warn {
                    targets.push(Act::CopyLogs);
                }
                for item in low_confidence {
                    targets.push(Act::JumpPage {
                        page: item.page,
                        key: document.key,
                        generation: document.generation,
                    });
                }
            }
            (_, Page::Main) => {
                if let Status::Finished(outcome) = &session.status {
                    let (_, warn, _) = session::outcome(
                        outcome,
                        document.ocr_low_confidence_pages().len(),
                        document.dirty(),
                        strings,
                    );
                    if warn {
                        targets.push(Act::CopyLogs);
                    }
                }
                targets.push(Act::PageRange);
                if form.page_range == PageRange::Custom {
                    targets.push(Act::CustomRange);
                }
                targets.extend([Act::Languages, Act::Policy, Act::Options]);
                targets.push(Act::Close);
                let valid = (1..=registry::MAX_LANGUAGES_PER_PAGE).contains(&form.languages.len())
                    && !custom_range_invalid(form, dialog.custom.read(cx).text(), total);
                if states.is_some() && valid && !document.saving {
                    targets.push(Act::Start);
                }
            }
            (_, Page::Languages) => {
                targets.push(Act::Search);
                if states.is_some() {
                    let query = dialog.search.read(cx).text().to_owned();
                    let all = chooser::items(form, &state, &failed, &query, strings);
                    for item in all.iter().filter(|item| item.group == Group::Selected) {
                        if !item.primary {
                            targets.push(Act::Promote(item.code));
                        }
                        if !item.last {
                            targets.push(Act::Remove(item.code));
                        }
                    }
                    for group in [Group::Installed, Group::Missing] {
                        for item in all
                            .iter()
                            .filter(|item| item.group == group && !item.disabled)
                        {
                            targets.push(Act::Toggle(item.code));
                        }
                    }
                    targets.push(Act::EditorCancel);
                    targets.push(Act::EditorDone);
                } else {
                    targets.push(Act::EditorCancel);
                }
            }
            (_, Page::Options) => {
                targets.extend([
                    Act::Quality,
                    Act::Preprocessing,
                    Act::Segmentation,
                    Act::Defaults,
                    Act::EditorDone,
                ]);
            }
        }
        targets
    }

    fn edit_ocr(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Choice)) {
        if let Some(dialog) = self.ocr_dialog_mut()
            && let Some(draft) = &mut dialog.draft
        {
            let before = draft.clone();
            change(draft);
            for (act, changed) in [
                (Act::Languages, before.languages != draft.languages),
                (Act::Quality, before.quality != draft.quality),
                (
                    Act::Preprocessing,
                    before.preprocessing != draft.preprocessing,
                ),
                (Act::Segmentation, before.segmentation != draft.segmentation),
            ] {
                if changed && !dialog.edited.contains(&act) {
                    dialog.edited.push(act);
                }
            }
            self.sync_ocr_choices(cx);
            cx.notify();
            return;
        }
        if let Some(document) = self.ocr_document() {
            document.update(cx, |document, cx| {
                if !document.ocr.active() {
                    let before = document.ocr.settings.languages.clone();
                    change(&mut document.ocr.settings);
                    document.ocr.own_languages |= document.ocr.settings.languages != before;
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
        dialog.keyboard_nav = false;
        dialog.edited.clear();
        dialog.draft = (page != Page::Main).then_some(settings);
        let search = dialog.search.clone();
        search.update(cx, |field, cx| {
            field.clear_text(cx);
        });
        self.sync_ocr_choices(cx);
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

    /// Commits only the fields owned by the closed subpage so linked views editing
    /// Languages and Options concurrently never revert each other's changes.
    fn close_ocr_editor(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (draft, edited, page) = match self.ocr_dialog_mut() {
            Some(dialog) => (
                dialog.draft.take(),
                std::mem::take(&mut dialog.edited),
                dialog.page,
            ),
            None => return,
        };
        if save && let Some(draft) = draft {
            self.edit_ocr(cx, |settings| match page {
                Page::Languages => {
                    if edited.contains(&Act::Languages) {
                        settings.languages = draft.languages;
                    }
                }
                Page::Options => {
                    if edited.contains(&Act::Quality) {
                        settings.quality = draft.quality;
                    }
                    if edited.contains(&Act::Preprocessing) {
                        settings.preprocessing = draft.preprocessing;
                    }
                    if edited.contains(&Act::Segmentation) {
                        settings.segmentation = draft.segmentation;
                    }
                }
                Page::Main => {}
            });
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

    /// Left and Right: the next or previous value of a row, without opening its list.
    fn ocr_step(&mut self, act: Act, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.input(
            "ocr",
            serde_json::json!({"act": act.id().to_string(), "delta": delta}),
        );
        let len = self.ocr_choice_labels(act, cx).len() as isize;
        self.edit_ocr(cx, |s| {
            let next = (choice_index(act, s) as isize + delta).rem_euclid(len);
            choose(act, s, next as usize);
        });
        self.focus_custom_range(act, window, cx);
        cx.notify();
    }

    /// `focusCustomRange`: a custom range is typed next.
    fn focus_custom_range(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        let custom = act == Act::PageRange
            && self
                .ocr_document()
                .is_some_and(|d| d.read(cx).ocr.settings.page_range == PageRange::Custom);
        if custom && let Some(dialog) = self.ocr_dialog() {
            window.focus(&dialog.custom.focus_handle(cx), cx);
        }
    }

    /// The text field a keyboard stop stands for.
    fn ocr_field(&self, act: Act) -> Option<Entity<Field>> {
        let dialog = self.ocr_dialog()?;
        match act {
            Act::CustomRange => Some(dialog.custom.clone()),
            Act::Search => Some(dialog.search.clone()),
            _ => None,
        }
    }

    fn ocr_activate(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        self.input("ocr", serde_json::json!({"act": act.id().to_string()}));
        match act {
            Act::PageRange
            | Act::Policy
            | Act::Quality
            | Act::Preprocessing
            | Act::Segmentation => {
                let select = self
                    .ocr_dialog()
                    .and_then(|dialog| dialog.choices.iter().find(|(choice, _)| *choice == act));
                if let Some((_, select)) = select {
                    select
                        .clone()
                        .update(cx, |select, cx| select.open(window, cx));
                }
            }
            Act::CustomRange | Act::Search => {
                if let Some(field) = self.ocr_field(act) {
                    window.focus(&field.focus_handle(cx), cx);
                }
            }
            Act::CopyLogs => self.copy_ocr_logs(cx),
            Act::Defaults => {
                if let Some(dialog) = self.ocr_dialog_mut()
                    && dialog.draft.is_some()
                {
                    dialog.edited = vec![Act::Quality, Act::Preprocessing, Act::Segmentation];
                }
                self.edit_ocr(cx, Choice::reset_options);
            }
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
            Act::Start => self.start_ocr(window, cx),
            Act::Stop => {
                if let Some(document) = self.ocr_document() {
                    document.update(cx, |document, cx| document.cancel_ocr(cx));
                }
            }
            Act::ExportDocx => {
                if let Some(document) = self.ocr_document()
                    && !document.read(cx).ocr_low_confidence_pages().is_empty()
                {
                    document.update(cx, |document, cx| {
                        document.ocr.unseen = true;
                        cx.notify();
                    });
                    if let Some(dialog) = self.ocr_dialog_mut() {
                        dialog.preserve_results = true;
                    }
                }
                self.dismiss(window, cx);
                self.open_output(
                    crate::shell::commands::Action::Reader(
                        crate::shell::catalog::Command::ExportDocx,
                    ),
                    window,
                    cx,
                );
            }
            Act::JumpPage {
                page,
                key,
                generation,
            } => {
                let Some(document) = self.ocr_document() else {
                    return;
                };
                let current = document.read(cx);
                if current.key != key || current.generation != generation {
                    return;
                }
                let target = page as usize;
                if (1..=self.pages().len()).contains(&target) {
                    self.follow_link(target, cx);
                }
                document.update(cx, |document, cx| {
                    document.ocr.unseen = true;
                    cx.notify();
                });
                if let Some(dialog) = self.ocr_dialog_mut() {
                    dialog.preserve_results = true;
                }
                self.dismiss(window, cx);
            }
            Act::Acknowledge | Act::Close | Act::Hide => self.dismiss(window, cx),
        }
        cx.notify();
    }

    /// A closed dialog is done with a finished run's result, however it was closed. A failed or
    /// stopped run keeps its message above the options.
    pub(super) fn acknowledge_ocr(&mut self, cx: &mut Context<Self>) {
        let Some(document) = self.ocr_document() else {
            return;
        };
        document.update(cx, |document, cx| {
            if matches!(
                document.ocr.status,
                Status::Finished(Outcome::Applied { .. } | Outcome::NothingToDo { .. })
            ) {
                document.ocr.clear_finished();
                cx.notify();
            }
        });
    }

    fn start_ocr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.ocr_document() else {
            return;
        };
        let Some(dialog) = self.ocr_dialog() else {
            return;
        };
        let custom = dialog.custom.read(cx).text().to_owned();
        let total = self.pages().len() as u32;
        let current = self.page as u32;
        let shown = self.shown_generation();
        let refusal = document.update(cx, |document, cx| {
            // The current page and the selection are where this view shows them (T3).
            if document.current(shown).is_err() {
                return Some("errors.pageOps.changed");
            }
            let pages = if document.ocr.settings.page_range == PageRange::Custom {
                chooser::custom_pages(&custom, total)
            } else {
                document.ocr.settings.pages(current, total)
            };
            let Some(pages) = pages else {
                return Some("errors.ocr.noValidPages");
            };
            document.start_ocr(pages, cx).err()
        });
        if refusal.is_none() {
            self.dismiss(window, cx);
            return;
        }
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
        // An open list owns the keyboard.
        if dialog.choices.iter().any(|(_, s)| s.read(cx).is_open()) {
            return true;
        }
        let page = dialog.page;
        let targets = self.ocr_targets(cx);
        let fields = [Act::CustomRange, Act::Search].map(|act| (act, self.ocr_field(act)));
        let field_of = |act: Act| {
            fields
                .iter()
                .find(|(stop, _)| *stop == act)
                .and_then(|(_, field)| field.as_ref())
                .map(|field| field.focus_handle(cx))
        };
        // A focused field is where the walk stands, however it got the focus.
        let focused = targets
            .iter()
            .position(|&act| field_of(act).is_some_and(|field| field.is_focused(window)));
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
                let step = |at: usize| (at + if back { len - 1 } else { 1 }) % len;
                let current = focused.unwrap_or(state.selected.min(len - 1));
                let first_jump = targets
                    .iter()
                    .position(|act| matches!(act, Act::JumpPage { .. }));
                let last_jump = targets
                    .iter()
                    .rposition(|act| matches!(act, Act::JumpPage { .. }));
                let mut next = if key == "tab" {
                    if let (Some(first), Some(last)) = (first_jump, last_jump) {
                        if matches!(targets[current], Act::JumpPage { .. }) {
                            if shift {
                                (first + len - 1) % len
                            } else {
                                (last + 1) % len
                            }
                        } else {
                            let candidate = step(current);
                            if shift && matches!(targets[candidate], Act::JumpPage { .. }) {
                                first
                            } else {
                                candidate
                            }
                        }
                    } else {
                        step(current)
                    }
                } else {
                    step(current)
                };
                // The arrows walk the rows; only Tab enters a text field.
                while key != "tab" && field_of(targets[next]).is_some() {
                    next = step(next);
                }
                state.selected = next;
                if let Panel::Ocr(ocr) = &mut state.panel {
                    ocr.keyboard_nav = true;
                    ocr.reveal_language.set(page == Page::Languages);
                    if let Some(first) = first_jump
                        && matches!(targets[next], Act::JumpPage { .. })
                    {
                        ocr.low_confidence_scroll
                            .scroll_to_item(next - first, ScrollStrategy::Nearest);
                    }
                }
                window.focus(&field_of(targets[next]).unwrap_or(state.focus.clone()), cx);
                cx.notify();
            }
            "left" | "right" if !in_field => {
                if let Panel::Ocr(ocr) = &mut state.panel {
                    ocr.keyboard_nav = true;
                }
                if let Some(&act) = targets.get(state.selected)
                    && CHOICES.contains(&act)
                {
                    self.ocr_step(act, if key == "left" { -1 } else { 1 }, window, cx);
                }
            }
            "space" | "enter" if !in_field && !event.is_held => {
                if let Some(&act) = targets.get(state.selected) {
                    self.ocr_activate(act, window, cx);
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
            self.ocr_activate(act, window, cx);
        }
    }

    /// Escape in a field never closes the dialog: a query clears first, then the page closes
    /// (`dismissEditor`); the custom range keeps its text and hands the keyboard to the rows.
    fn ocr_cancel_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.ocr_dialog() else {
            return;
        };
        let search = dialog.search.clone();
        if dialog.page == Page::Main {
            if let Some(dialog) = &self.controls.dialog {
                window.focus(&dialog.focus, cx);
            }
            cx.notify();
        } else if !search.read(cx).text().is_empty() {
            search.update(cx, |field, cx| {
                field.clear_text(cx);
            });
        } else {
            self.close_ocr_editor(false, window, cx);
        }
    }

    /// Renders Stable's `OcrSettingRow`: top hairline border, bold label left,
    /// `ui::Select` right, optional muted help text below, inset focus ring (zero shift).
    #[allow(clippy::too_many_arguments)]
    fn ocr_setting_row(
        &self,
        ocr: &OcrDialog,
        act: Act,
        label: String,
        value: String,
        help: Option<String>,
        selected: bool,
        theme: Theme,
        scale: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let pad = |v: f32| px(v * scale);
        let palette = crate::ui::contrast::palette(cx.global::<Settings>().active.dark);
        let subtle_hover: gpui::Hsla = rgba(palette.chrome_subtle_hover).into();
        let name = SharedString::from(format!("{label} {value}"));
        let Some((_, select)) = ocr.choices.iter().find(|(choice, _)| *choice == act) else {
            return div().into_any_element();
        };
        div()
            .id(SharedString::from(format!("ocr-setting-{}", act.id())))
            .debug_selector(|| format!("ocr-setting-{}", act.id()))
            .role(Role::Group)
            .aria_label(name.clone())
            .aria_selected(selected)
            .when(selected, |s| s.aria_active_descendant())
            .when_some(help.clone(), |s, h| s.aria_description(h))
            .flex()
            .flex_col()
            .flex_none()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(pad(tokens::SPACE_6XL))
                    // Stable `--app-compact-list-row-height: 56px` is unscaled px across UI scales.
                    .min_h(px(tokens::COMPACT_LIST_ROW_HEIGHT))
                    .hover(move |s| s.bg(subtle_hover))
                    .when(selected, |s| {
                        s.shadow(inset_focus_ring(
                            theme.primary,
                            tokens::DROP_INDICATOR_HEIGHT * scale,
                        ))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .text_size(pad(tokens::TEXT_SIZE_BODY))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.strong)
                            .whitespace_normal()
                            .child(label),
                    )
                    .child(
                        div()
                            .max_w(relative(0.69))
                            .min_w_0()
                            .child(ui::select(select, act.id(), name, cx).borderless()),
                    ),
            )
            .when_some(help, |s, help| {
                s.child(
                    div()
                        .mt(pad(-tokens::SPACE_SM))
                        .pb(pad(tokens::SPACE_12XL))
                        .text_size(pad(tokens::TEXT_SIZE_META))
                        .line_height(relative(tokens::LINE_HEIGHT_BASE))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(help),
                )
            })
            .into_any_element()
    }

    /// Renders Stable's `.ocr-link` navigation row (`Languages`, `Options`): top hairline,
    /// semibold label left, summary + `ph:caret-right` right, inset focus ring (zero shift).
    #[allow(clippy::too_many_arguments)]
    fn ocr_link_row(
        &self,
        act: Act,
        label: String,
        summary: String,
        muted_summary: bool,
        selected: bool,
        theme: Theme,
        scale: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let pad = |v: f32| px(v * scale);
        let aria = SharedString::from(format!("{label} {summary}"));
        let entity = cx.entity();
        div()
            .id(act.id())
            .debug_selector(|| act.id().to_string())
            .role(Role::Button)
            .aria_label(aria)
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(pad(tokens::SPACE_6XL))
            // Stable `--app-compact-list-row-height: 56px` is unscaled px across UI scales.
            .min_h(px(tokens::COMPACT_LIST_ROW_HEIGHT))
            .py(pad(tokens::SPACE_3XL))
            .border_t_1()
            .border_color(theme.border)
            .hover(move |s| s.bg(theme.hover))
            .when(selected, |s| {
                s.aria_active_descendant().shadow(inset_focus_ring(
                    theme.primary,
                    tokens::DROP_INDICATOR_HEIGHT * scale,
                ))
            })
            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                window.prevent_default()
            })
            .on_click(move |_: &ClickEvent, window, cx| {
                entity.update(cx, |viewer, cx| viewer.ocr_activate(act, window, cx));
            })
            .child(
                div()
                    .min_w_0()
                    .text_size(pad(tokens::TEXT_SIZE_BODY))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.strong)
                    .whitespace_normal()
                    .child(label),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(pad(tokens::SPACE_9XL))
                    .min_w_0()
                    .max_w(relative(0.69))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(pad(if muted_summary {
                                tokens::TEXT_SIZE_BODY_SM
                            } else {
                                tokens::TEXT_SIZE_BODY
                            }))
                            .text_color(if muted_summary {
                                theme.muted
                            } else {
                                theme.strong
                            })
                            .whitespace_normal()
                            .child(summary),
                    )
                    .child(
                        svg()
                            .path("ph:caret-right")
                            .flex_none()
                            .size(pad(tokens::ICON_SIZE_SM))
                            .text_color(theme.muted),
                    ),
            )
            .into_any_element()
    }

    fn copy_logs_button(
        &self,
        logs_copied: bool,
        selected: bool,
        theme: Theme,
        scale: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let pad = |v: f32| px(v * scale);
        let label = text(cx, "ocr.copyLogs");
        let tooltip = text(
            cx,
            if logs_copied {
                "ocr.logsCopied"
            } else {
                "ocr.copyLogs"
            },
        );
        let entity = cx.entity();
        IconButton::new("ocr-copy-logs", "ph:copy", label)
            .tooltip_text(tooltip)
            .selected(selected)
            .size(pad(26.0))
            .icon_size(pad(tokens::ICON_SIZE_SM))
            .icon_color(theme.muted)
            .hover_bg(theme.hover)
            .hover_fg(theme.strong)
            .on_click(move |_, window, cx| {
                entity.update(cx, |viewer, cx| {
                    viewer.ocr_activate(Act::CopyLogs, window, cx)
                });
            })
            .into_any_element()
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
        let Some(document) = self.shared() else {
            return div().into_any_element();
        };
        let document = document.read(cx);
        let active = &cx.global::<Settings>().active;
        let strings = active.strings.clone();
        let scale = active.scale();
        let pad = move |v: f32| px(v * scale);
        let theme = Theme::new(active.dark);
        let palette = crate::ui::contrast::palette(active.dark);
        let session = &document.ocr;
        let form = ocr.draft.as_ref().unwrap_or(&session.settings);
        let failed = session.failed_models();
        let states = ocr.states.shown();
        let state = |code: &'static str| {
            states
                .and_then(|states| states.get(code).copied())
                .unwrap_or(State::Missing)
        };
        let t = |key: &'static str| strings.text(key).to_owned();
        let total = self.pages().len() as u32;
        let targets = self.ocr_targets(cx);
        let modal_focused = dialog.focus.is_focused(window);
        let active_target = (modal_focused && ocr.keyboard_nav)
            .then(|| targets.get(dialog.selected).copied())
            .flatten();

        let title = match (&session.status, ocr.page) {
            (Status::Running(_) | Status::Applying, _)
            | (Status::Finished(Outcome::Applied { .. } | Outcome::NothingToDo { .. }), _)
            | (_, Page::Main) => t("ocr.runTitle"),
            (_, Page::Languages) => t("ocr.recognitionLanguages"),
            (_, Page::Options) => t("ocr.recognitionOptions"),
        };

        let mut body = div()
            .id("ocr-body")
            .role(Role::Group)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .on_action(cx.listener(|viewer, _: &field::CommitSearch, window, cx| {
                viewer.ocr_commit_search(window, cx)
            }))
            .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                viewer.ocr_cancel_search(window, cx)
            }));

        let mut footer_leading: Option<AnyElement> = None;
        let mut footer_buttons: Vec<FooterAction> = Vec::new();
        let mut show_document_subtitle = false;

        match (&session.status, ocr.page) {
            (Status::Running(_) | Status::Applying, _) => {
                show_document_subtitle = true;
                let (line, percent) = session::progress(&session.status, &strings);
                let progress_caption: AnyElement = match &session.status {
                    Status::Running(Phase::Processing { done, total }) => {
                        let template = strings.text("ocr.processingPages");
                        let processed_str = strings.format_uint(u64::from(*done));
                        let total_str = strings.format_uint(u64::from(*total));
                        let min_digits = total_str.chars().count().max(1) as f32;
                        if let Some((before_p, after_p)) = template.split_once("{processed}")
                            && let Some((between, after_t)) = after_p.split_once("{total}")
                        {
                            div()
                                .flex()
                                .flex_wrap()
                                .items_baseline()
                                .justify_center()
                                .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                .text_color(theme.muted)
                                .child(before_p.to_owned())
                                .child(
                                    div()
                                        .font_family(tokens::FONT_MONO[0])
                                        .min_w(pad(min_digits * 8.0))
                                        .text_right()
                                        .child(processed_str),
                                )
                                .child(between.to_owned())
                                .child(div().font_family(tokens::FONT_MONO[0]).child(total_str))
                                .child(after_t.to_owned())
                                .when_some(session.estimate.left(), |caption, left| {
                                    let time = crate::jobs::eta::phrase(left, &strings);
                                    // Beside the panel's label, which a screen reader hears.
                                    caption.child(
                                        div()
                                            .id("ocr-time-left")
                                            .debug_selector(|| "ocr-time-left".into())
                                            .child(format!("\u{a0}· {time}")),
                                    )
                                })
                                .into_any_element()
                        } else {
                            div()
                                .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                .text_color(theme.muted)
                                .text_center()
                                .whitespace_normal()
                                .child(line.clone())
                                .into_any_element()
                        }
                    }
                    _ => div()
                        .text_size(pad(tokens::TEXT_SIZE_KICKER))
                        .text_color(theme.muted)
                        .text_center()
                        .whitespace_normal()
                        .child(line.clone())
                        .into_any_element(),
                };
                body = body.child(
                    status::progress(
                        "ocr-progress",
                        line.clone(),
                        percent.map(|p| (f64::from(p), 100.0)),
                    )
                    .debug_selector(|| "ocr-progress-panel".into())
                    .flex()
                    .flex_col()
                    .items_center()
                    .w_full()
                    .max_w(pad(tokens::CONTENT_WIDTH_SM))
                    .mx_auto()
                    .py(pad(tokens::SPACE_6XL))
                    .gap(pad(tokens::SPACE_9XL))
                    .child(
                        ProgressBar::new("ocr-progress-bar", line)
                            .value(percent.map(|p| p / 100.0)),
                    )
                    .child(progress_caption),
                );
                footer_buttons.push(FooterAction::new(
                    Act::Hide,
                    ButtonKind::Ghost,
                    t("common.hide"),
                ));
                if matches!(session.status, Status::Running(_)) {
                    body = body.child(
                        div()
                            .id("ocr-keep-reading")
                            .debug_selector(|| "ocr-keep-reading".into())
                            .text_size(pad(tokens::TEXT_SIZE_KICKER))
                            .text_color(theme.muted)
                            .text_center()
                            .whitespace_normal()
                            .child(t("ocr.keepReading")),
                    );
                    footer_buttons.push(
                        FooterAction::new(Act::Stop, ButtonKind::Ghost, t("ocr.cancel"))
                            .icon("ph:x")
                            .enabled(!session.stopping),
                    );
                }
            }
            (
                Status::Finished(outcome @ (Outcome::Applied { .. } | Outcome::NothingToDo { .. })),
                _,
            ) => {
                show_document_subtitle = true;
                let unsaved = document.dirty();
                let low_confidence = document.ocr_low_confidence_pages();
                let (headline, warn, lines) =
                    session::outcome(outcome, low_confidence.len(), unsaved, &strings);
                let summary_line = match outcome {
                    Outcome::Applied { outline } => {
                        session::summary(outline, low_confidence.len(), unsaved, &strings)
                    }
                    _ => None,
                };
                let detail_lines = if summary_line.is_some() {
                    lines.get(1..).unwrap_or_default()
                } else {
                    lines.as_slice()
                };
                let voice = match (ocr.announce_result, warn) {
                    (false, _) => Voice::Quiet,
                    (true, false) => Voice::Status,
                    (true, true) => Voice::Alert,
                };
                let announcement = match &summary_line {
                    Some(summary) if headline.ends_with(['.', '。', '!', '?']) => {
                        format!("{headline} {summary}")
                    }
                    Some(summary) => format!("{headline}. {summary}"),
                    None => headline.clone(),
                };
                let result_text = div()
                    .id("ocr-result")
                    .message(voice, announcement)
                    .text_size(pad(tokens::TEXT_SIZE_BODY))
                    .text_color(theme.text)
                    .text_center()
                    .whitespace_normal()
                    .child(headline);
                let mut panel = div()
                    .id("ocr-results-panel")
                    .debug_selector(|| "ocr-results-panel".into())
                    .flex()
                    .flex_col()
                    .items_center()
                    .w_full()
                    .py(pad(tokens::SPACE_6XL))
                    .gap(pad(tokens::SPACE_9XL))
                    .child(
                        svg()
                            .path(if warn {
                                "ph:warning-circle"
                            } else {
                                "ph:check-circle"
                            })
                            .size(pad(tokens::SPACE_18XL))
                            .text_color(if warn { theme.warning } else { theme.success }),
                    )
                    .child(result_text);
                if let Some(summary) = summary_line {
                    panel = panel.child(
                        div()
                            .id("ocr-results-summary")
                            .debug_selector(|| "ocr-results-summary".into())
                            .text_size(pad(tokens::TEXT_SIZE_KICKER))
                            .text_color(theme.muted)
                            .text_center()
                            .whitespace_normal()
                            .child(summary),
                    );
                }
                if warn && !detail_lines.is_empty() {
                    let details = detail_lines.join("\n");
                    panel = panel.child(
                        div()
                            .id("ocr-results-warning")
                            .debug_selector(|| "ocr-results-warning".into())
                            .flex()
                            .items_start()
                            .w_full()
                            .gap(pad(tokens::SPACE_SM))
                            .mt(pad(tokens::SPACE_3XL))
                            .px(pad(tokens::SPACE_6XL))
                            .py(pad(tokens::SPACE_3XL))
                            .rounded(pad(tokens::RADIUS_MD))
                            .border_1()
                            .border_color(theme.warning.opacity(0.35))
                            .bg(theme.warning.opacity(0.08))
                            .child(
                                div()
                                    .id("ocr-results-warning-text")
                                    .message(voice, details.clone())
                                    .flex_1()
                                    .min_w_0()
                                    .max_h(pad(180.0))
                                    .overflow_y_scroll()
                                    .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                    .line_height(relative(tokens::LINE_HEIGHT_BODY))
                                    .text_color(theme.text)
                                    .whitespace_normal()
                                    .child(details),
                            )
                            .child(self.copy_logs_button(
                                ocr.logs_copied,
                                active_target == Some(Act::CopyLogs),
                                theme,
                                scale,
                                cx,
                            )),
                    );
                } else if warn {
                    panel = panel.child(self.copy_logs_button(
                        ocr.logs_copied,
                        active_target == Some(Act::CopyLogs),
                        theme,
                        scale,
                        cx,
                    ));
                } else if !detail_lines.is_empty() {
                    panel = panel.child(
                        div()
                            .text_size(pad(tokens::TEXT_SIZE_KICKER))
                            .text_color(theme.muted)
                            .text_center()
                            .whitespace_normal()
                            .child(detail_lines.join("\n")),
                    );
                }
                if !low_confidence.is_empty() {
                    const MAX_VISIBLE_ROWS: usize = 6;
                    let row_h = tokens::CONTROL_HEIGHT_SM * scale;
                    let list_h = (low_confidence.len().min(MAX_VISIBLE_ROWS) as f32) * row_h;
                    let key = document.key;
                    let generation = document.generation;
                    let list_items = low_confidence.clone();
                    let list_strings = strings.clone();
                    let list = uniform_list(
                        "ocr-low-confidence-uniform",
                        list_items.len(),
                        cx.processor(move |viewer, range: std::ops::Range<usize>, window, cx| {
                            let active_target = viewer
                                .controls
                                .dialog
                                .as_ref()
                                .filter(|dialog| {
                                    dialog.focus.is_focused(window)
                                        && matches!(
                                            &dialog.panel,
                                            Panel::Ocr(ocr) if ocr.keyboard_nav
                                        )
                                })
                                .and_then(|dialog| {
                                    viewer.ocr_targets(cx).get(dialog.selected).copied()
                                });
                            range
                                .filter_map(|index| list_items.get(index).copied())
                                .map(|item| {
                                    let act = Act::JumpPage {
                                        page: item.page,
                                        key,
                                        generation,
                                    };
                                    let selected = active_target == Some(act);
                                    let page_label = session::fill(
                                        list_strings.text("ocr.result.likelyWrongPage"),
                                        &[("page", list_strings.format_uint(u64::from(item.page)))],
                                    );
                                    let confidence_label =
                                        list_strings.format_percent(i64::from(item.confidence));
                                    let aria = format!("{page_label}, {confidence_label}");
                                    div()
                                        .id(act.id())
                                        .debug_selector(move || act.id().to_string())
                                        .role(Role::Button)
                                        .aria_label(SharedString::from(aria))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .w_full()
                                        .h(px(row_h))
                                        .px(pad(tokens::SPACE_3XL))
                                        .rounded(pad(tokens::CONTROL_RADIUS))
                                        .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
                                        .text_color(theme.text)
                                        .hover(move |s| {
                                            s.bg(theme.row_action_hover).text_color(theme.strong)
                                        })
                                        .when(selected, |s| {
                                            s.aria_active_descendant().shadow(inset_focus_ring(
                                                theme.primary,
                                                tokens::DROP_INDICATOR_HEIGHT * scale,
                                            ))
                                        })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            |_: &MouseDownEvent, window, _| {
                                                window.prevent_default()
                                            },
                                        )
                                        .on_click(cx.listener(
                                            move |viewer, _: &ClickEvent, window, cx| {
                                                viewer.ocr_activate(act, window, cx)
                                            },
                                        ))
                                        .child(page_label)
                                        .child(
                                            div()
                                                .font_family(tokens::FONT_MONO[0])
                                                .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                                .text_color(theme.muted)
                                                .child(confidence_label),
                                        )
                                        .into_any_element()
                                })
                                .collect()
                        }),
                    )
                    .track_scroll(&ocr.low_confidence_scroll)
                    .flex_1()
                    .min_w_0()
                    .h(px(list_h));
                    let list_box = div()
                        .id("ocr-low-confidence-rows")
                        .debug_selector(|| "ocr-low-confidence-rows".into())
                        .role(Role::List)
                        .aria_label(SharedString::from(t("ocr.result.likelyWrongTitle")))
                        .w_full()
                        .h(px(list_h))
                        .flex()
                        .items_stretch()
                        .child(list);
                    panel = panel.child(
                        div()
                            .id("ocr-low-confidence-list")
                            .debug_selector(|| "ocr-low-confidence-list".into())
                            .flex()
                            .flex_col()
                            .w_full()
                            .gap(pad(tokens::SPACE_SM))
                            .px(pad(tokens::SPACE_6XL))
                            .py(pad(tokens::SPACE_3XL))
                            .rounded(pad(tokens::RADIUS_MD))
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(pad(tokens::SPACE_2XS))
                                    .child(
                                        div()
                                            .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.text)
                                            .child(t("ocr.result.likelyWrongTitle")),
                                    )
                                    .child(
                                        div()
                                            .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                            .text_color(theme.muted)
                                            .whitespace_normal()
                                            .child(t("ocr.result.likelyWrongHint")),
                                    ),
                            )
                            .child(list_box),
                    );
                }
                body = body.child(panel);
                footer_buttons.push(FooterAction::new(
                    Act::Acknowledge,
                    ButtonKind::Ghost,
                    t("common.close"),
                ));
                footer_buttons.push(
                    FooterAction::new(Act::ExportDocx, ButtonKind::Primary, t("ocr.exportDocx"))
                        .icon("ph:file-text")
                        .enabled(!self.exporting()),
                );
            }
            (_, Page::Main) => {
                show_document_subtitle = true;
                // Failure or refusal alert block above settings, matching `OcrPopup.vue`.
                let error_block: Option<(String, bool, bool)> = match &session.status {
                    Status::Finished(outcome) => {
                        let (headline, warn, lines) = session::outcome(
                            outcome,
                            document.ocr_low_confidence_pages().len(),
                            document.dirty(),
                            &strings,
                        );
                        if warn {
                            let body_text = if lines.is_empty() {
                                headline
                            } else {
                                format!("{headline}\n{}", lines.join("\n"))
                            };
                            Some((body_text, !failed.is_empty(), true))
                        } else {
                            None
                        }
                    }
                    _ => ocr.refusal.map(|key| (t(key), false, false)),
                };
                if let Some((err_text, show_retry_hint, can_copy_logs)) = error_block {
                    let retry_note = text(cx, "ocr.languagePicker.retryDownload");
                    let show_separate_retry = show_retry_hint && !err_text.contains(&retry_note);
                    body = body.child(
                        div()
                            .id("ocr-error")
                            .debug_selector(|| "ocr-error".into())
                            .flex()
                            .items_start()
                            .gap(pad(tokens::SPACE_3XL))
                            .py(pad(tokens::SPACE_3XL))
                            .child(
                                svg()
                                    .path("ph:warning-circle")
                                    .flex_none()
                                    .mt(pad(tokens::SPACE_3XS))
                                    .size(pad(tokens::CONTROL_ICON_SM))
                                    .text_color(theme.error),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(pad(tokens::SPACE_3XL))
                                    .child(
                                        div()
                                            .id("ocr-error-text")
                                            .message(Voice::Alert, err_text.clone())
                                            .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                            .text_color(theme.error)
                                            .whitespace_normal()
                                            .child(err_text),
                                    )
                                    .when(show_separate_retry, |col| {
                                        col.child(
                                            div()
                                                .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                                .text_color(theme.muted)
                                                .whitespace_normal()
                                                .child(retry_note),
                                        )
                                    })
                                    .when(can_copy_logs, |col| {
                                        col.child(self.copy_logs_button(
                                            ocr.logs_copied,
                                            active_target == Some(Act::CopyLogs),
                                            theme,
                                            scale,
                                            cx,
                                        ))
                                    }),
                            ),
                    );
                }

                let range_value = self.ocr_choice_labels(Act::PageRange, cx)
                    [choice_index(Act::PageRange, form)]
                .clone();
                body = body.child(self.ocr_setting_row(
                    ocr,
                    Act::PageRange,
                    t("ocr.pages"),
                    range_value,
                    None,
                    active_target == Some(Act::PageRange),
                    theme,
                    scale,
                    cx,
                ));

                let custom = ocr.custom.read(cx).text().to_owned();
                if form.page_range == PageRange::Custom {
                    let range_error = !custom.trim().is_empty()
                        && chooser::custom_pages(&custom, total).is_none();
                    body = body.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(pad(tokens::SPACE_SM))
                            .pb(pad(tokens::SPACE_9XL))
                            .child(
                                ui::text_field(
                                    &ocr.custom,
                                    "ocr-custom-range",
                                    t("ocr.customRangePlaceholder"),
                                    cx,
                                )
                                .invalid(range_error),
                            )
                            .when(range_error, |col| {
                                let msg = session::fill(
                                    strings.text("ocr.invalidRange"),
                                    &[("total", strings.format_uint(u64::from(total)))],
                                );
                                col.child(
                                    div()
                                        .id("ocr-range-error")
                                        .debug_selector(|| "ocr-range-error".into())
                                        .message(Voice::Alert, msg.clone())
                                        .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                        .text_color(theme.error)
                                        .whitespace_normal()
                                        .child(msg),
                                )
                            }),
                    );
                }

                body = body.child(self.ocr_link_row(
                    Act::Languages,
                    t("ocr.languages"),
                    form.summary(&strings),
                    false,
                    active_target == Some(Act::Languages),
                    theme,
                    scale,
                    cx,
                ));

                let (policy_val, policy_help) = form.policy.label();
                body = body.child(self.ocr_setting_row(
                    ocr,
                    Act::Policy,
                    t("ocr.supersession.label"),
                    t(policy_val),
                    Some(t(policy_help)),
                    active_target == Some(Act::Policy),
                    theme,
                    scale,
                    cx,
                ));

                body = body.child(self.ocr_link_row(
                    Act::Options,
                    t("ocr.options"),
                    form.options_summary(&strings),
                    true,
                    active_target == Some(Act::Options),
                    theme,
                    scale,
                    cx,
                ));

                let downloads = form.download_count(&state);
                if states.is_none() {
                    if ocr.states.waiting_shown() {
                        footer_leading = Some(
                            div()
                                .id("ocr-download-status")
                                .message(Voice::Status, t("ocr.languagePicker.inventoryLoading"))
                                .flex()
                                .items_center()
                                .gap(pad(tokens::SPACE_LG))
                                .min_w_0()
                                .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                .text_color(theme.muted)
                                .child(crate::ui::motion::icon(
                                    "ph:circle-notch",
                                    pad(tokens::ICON_SIZE_SM),
                                    theme.muted,
                                ))
                                .child(
                                    div()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .child(t("ocr.languagePicker.inventoryLoading")),
                                )
                                .into_any_element(),
                        );
                    }
                } else if downloads > 0 {
                    let packs = strings
                        .count("ocr.languagePicker.packs", downloads)
                        .replace(
                            &downloads.to_string(),
                            &strings.format_uint(downloads as u64),
                        );
                    let packs = format!(
                        "{packs} ({} {})",
                        session::megabytes(form.download_bytes(&state), &strings),
                        strings.text("common.unitMegabyte"),
                    );
                    footer_leading = Some(
                        div()
                            .id("ocr-download-status")
                            .message(Voice::Status, packs.clone())
                            .flex()
                            .items_center()
                            .gap(pad(tokens::SPACE_LG))
                            .min_w_0()
                            .text_size(pad(tokens::TEXT_SIZE_KICKER))
                            .text_color(theme.muted)
                            .child(
                                svg()
                                    .path("ph:download-simple")
                                    .flex_none()
                                    .size(pad(tokens::ICON_SIZE_SM))
                                    .text_color(theme.muted),
                            )
                            .child(div().min_w_0().whitespace_normal().child(packs))
                            .into_any_element(),
                    );
                }

                let start_key = if downloads > 0 {
                    "ocr.languagePicker.downloadAndStart"
                } else {
                    "ocr.languagePicker.startWithoutDownload"
                };
                let valid = (1..=registry::MAX_LANGUAGES_PER_PAGE).contains(&form.languages.len())
                    && !custom_range_invalid(form, &custom, total);
                footer_buttons.push(FooterAction::new(
                    Act::Close,
                    ButtonKind::Ghost,
                    t("common.cancel"),
                ));
                footer_buttons.push(
                    FooterAction::new(Act::Start, ButtonKind::Primary, t(start_key))
                        .enabled(states.is_some() && valid && !document.saving),
                );
            }
            (_, Page::Languages) => {
                let query = ocr.search.read(cx).text().to_owned();
                body =
                    body.gap(pad(tokens::SPACE_SM))
                        .child(div().py(pad(tokens::SPACE_SM)).child(ui::search_field(
                            &ocr.search_frame,
                            "ocr-language-search",
                            t("ocr.languagePicker.searchPlaceholder"),
                            t("search.clearSearchLabel"),
                            cx,
                        )));

                if states.is_none() {
                    if ocr.states.waiting_shown() {
                        body = body.child(
                            div()
                                .py(pad(tokens::SPACE_9XL))
                                .text_center()
                                .text_size(pad(tokens::TEXT_SIZE_META))
                                .text_color(theme.muted)
                                .child(t("ocr.languagePicker.inventoryLoading")),
                        );
                    }
                    footer_buttons.push(
                        FooterAction::new(Act::EditorCancel, ButtonKind::Ghost, t("common.cancel"))
                            .leading(),
                    );
                    footer_buttons.push(
                        FooterAction::new(Act::EditorDone, ButtonKind::Primary, t("ocr.done"))
                            .enabled(false),
                    );
                } else {
                    let all = chooser::items(form, &state, &failed, &query, &strings);
                    let selected_count_text = session::fill(
                        strings.text("ocr.languagePicker.selectionCount"),
                        &[
                            ("selected", strings.format_uint(form.languages.len() as u64)),
                            (
                                "max",
                                strings.format_uint(registry::MAX_LANGUAGES_PER_PAGE as u64),
                            ),
                        ],
                    );
                    let mut selected_section = div()
                        .id("ocr-selected-languages")
                        .role(Role::Group)
                        .flex()
                        .flex_col()
                        .flex_none()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(pad(tokens::SPACE_LG))
                                .pt(pad(tokens::SPACE_3XL))
                                .pb(pad(tokens::SPACE_LG))
                                .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted)
                                .child(t("ocr.languagePicker.groups.selected"))
                                .child(
                                    div()
                                        .font_family(tokens::FONT_MONO[0])
                                        .flex_none()
                                        .child(selected_count_text),
                                ),
                        );

                    // One row per selected language: name (+ optional state), primary badge OR
                    // "Make primary" ghost button, and IconButton("ph:x") when not last.
                    for item in all.iter().filter(|item| item.group == Group::Selected) {
                        let code = item.code;
                        let model_state =
                            matches!(item.display, Display::Error | Display::Downloading).then(
                                || {
                                    (
                                        strings.text(item.display.key()).to_owned(),
                                        item.display == Display::Error,
                                    )
                                },
                            );
                        let mut row = div()
                            .id(SharedString::from(format!("ocr-selected-row-{code}")))
                            .debug_selector(|| format!("ocr-selected-row-{code}"))
                            .flex()
                            .items_center()
                            .gap(pad(tokens::SPACE_SM))
                            .min_h(pad(tokens::CONTROL_HEIGHT_MD))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.text)
                                            .whitespace_normal()
                                            .child(item.label.clone()),
                                    )
                                    .when_some(model_state, |col, (state_text, is_error)| {
                                        col.child(
                                            div()
                                                .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                                .text_color(if is_error {
                                                    theme.error
                                                } else {
                                                    theme.muted
                                                })
                                                .child(state_text),
                                        )
                                    }),
                            );
                        if item.primary {
                            row = row.child(
                                Badge::new(t("ocr.languagePicker.primaryBadge"))
                                    .tone(BadgeTone::Primary)
                                    .variant(BadgeVariant::Subtle)
                                    .size(BadgeSize::Xs),
                            );
                        } else {
                            let promote_act = Act::Promote(code);
                            let promote_selected = active_target == Some(promote_act);
                            let promote_aria = session::fill(
                                strings.text("ocr.languagePicker.makePrimaryAria"),
                                &[("language", item.label.clone())],
                            );
                            row = row.child(
                                div()
                                    .id(promote_act.id())
                                    .debug_selector(|| promote_act.id().to_string())
                                    .role(Role::Button)
                                    .aria_label(SharedString::from(promote_aria))
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .min_h(pad(tokens::SPACE_17XL))
                                    .px(pad(tokens::SPACE_3XL))
                                    .rounded(pad(tokens::CONTROL_RADIUS))
                                    .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                    .text_color(theme.muted)
                                    .hover(move |s| {
                                        s.bg(theme.row_action_hover).text_color(theme.strong)
                                    })
                                    .when(promote_selected, |s| {
                                        s.aria_active_descendant().shadow(inset_focus_ring(
                                            theme.primary,
                                            tokens::DROP_INDICATOR_HEIGHT * scale,
                                        ))
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        |_: &MouseDownEvent, window, _| window.prevent_default(),
                                    )
                                    .on_click(cx.listener(
                                        move |viewer, _: &ClickEvent, window, cx| {
                                            viewer.ocr_activate(promote_act, window, cx)
                                        },
                                    ))
                                    .child(t("ocr.languagePicker.makePrimary")),
                            );
                        }
                        if !item.last {
                            let remove_act = Act::Remove(code);
                            let remove_selected = active_target == Some(remove_act);
                            let remove_aria = session::fill(
                                strings.text("ocr.languagePicker.removeAria"),
                                &[("language", item.label.clone())],
                            );
                            let entity = cx.entity();
                            row = row.child(
                                IconButton::new(remove_act.id(), "ph:x", remove_aria)
                                    .selected(remove_selected)
                                    .size(pad(tokens::SPACE_17XL))
                                    .icon_size(pad(tokens::ICON_SIZE_SM))
                                    .icon_color(theme.muted)
                                    .hover_bg(theme.row_action_hover)
                                    .hover_fg(theme.strong)
                                    .on_click(move |_, window, cx| {
                                        entity.update(cx, |viewer, cx| {
                                            viewer.ocr_activate(remove_act, window, cx)
                                        });
                                    }),
                            );
                        }
                        selected_section = selected_section.child(row);
                    }
                    body = body.child(selected_section);

                    let at_limit = form.languages.len() >= registry::MAX_LANGUAGES_PER_PAGE;
                    if at_limit {
                        body = body.child(
                            div()
                                .id("ocr-language-limit")
                                .message(Voice::Status, t("ocr.languagePicker.atLimit"))
                                .pt(pad(tokens::SPACE_3XL))
                                .pb(pad(tokens::SPACE_LG))
                                .border_b_1()
                                .border_color(theme.border)
                                .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(t("ocr.languagePicker.atLimit")),
                        );
                    }

                    // Bounded scrollable available list with real Checkboxes and muted codes.
                    let mut available = ui::focus_ring_scroll_y("ocr-language-available", scale)
                        .track_scroll(&dialog.scroll)
                        .debug_selector(|| "ocr-language-available".into())
                        .max_h(pad(tokens::OCR_LANGUAGE_LIST_HEIGHT + tokens::SPACE_19XL))
                        .when(at_limit, |el| el.pt(ui::focus_ring_bleed(scale)));
                    let reveal = ocr.reveal_language.replace(false);
                    let mut child_index = 0;
                    let mut any = false;
                    let subtle_hover = rgba(palette.chrome_subtle_hover);
                    for (group, heading_key) in [
                        (Group::Installed, "ocr.languagePicker.groups.installed"),
                        (Group::Missing, "ocr.languageModelState.missing"),
                    ] {
                        let members: Vec<_> =
                            all.iter().filter(|item| item.group == group).collect();
                        if members.is_empty() {
                            continue;
                        }
                        any = true;
                        if !at_limit {
                            child_index += 1;
                            available = available.child(
                                div()
                                    .pt(pad(tokens::SPACE_9XL))
                                    .pb(pad(tokens::SPACE_LG))
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted)
                                    .child(t(heading_key)),
                            );
                        }
                        for item in members {
                            let code = item.code;
                            let toggle_act = Act::Toggle(code);
                            let row_selected = !item.disabled && active_target == Some(toggle_act);
                            if reveal && row_selected {
                                dialog.scroll.scroll_to_item(child_index);
                            }
                            child_index += 1;
                            let entity = cx.entity();
                            let state_badge =
                                matches!(item.display, Display::Error | Display::Downloading).then(
                                    || {
                                        (
                                            strings.text(item.display.key()).to_owned(),
                                            item.display == Display::Error,
                                        )
                                    },
                                );
                            let checkbox = Checkbox::new(toggle_act.id(), false)
                                .label(item.label.clone())
                                .size(CheckboxSize::Md)
                                .disabled(item.disabled)
                                .on_change(move |_, window, cx| {
                                    entity.update(cx, |viewer, cx| {
                                        viewer.ocr_activate(toggle_act, window, cx)
                                    });
                                });
                            available = available.child(
                                div()
                                    .id(SharedString::from(format!("ocr-avail-row-{code}")))
                                    .debug_selector(|| format!("ocr-avail-row-{code}"))
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap(pad(tokens::SPACE_LG))
                                    .min_h(pad(tokens::CONTROL_HEIGHT_MD + tokens::SPACE_3XS))
                                    .px(pad(tokens::SPACE_3XL))
                                    .py(pad(tokens::SPACE_SM))
                                    .rounded(pad(tokens::RADIUS_XS))
                                    .when(!item.disabled, |row| {
                                        row.hover(move |s| s.bg(subtle_hover))
                                    })
                                    .when(row_selected, |row| {
                                        row.aria_active_descendant().shadow(inset_focus_ring(
                                            theme.primary,
                                            tokens::DROP_INDICATOR_HEIGHT * scale,
                                        ))
                                    })
                                    .child(div().flex_1().min_w_0().child(checkbox))
                                    .when_some(state_badge, |row, (st_text, is_error)| {
                                        row.child(
                                            div()
                                                .flex_none()
                                                .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                                .text_color(if is_error {
                                                    theme.error
                                                } else {
                                                    theme.muted
                                                })
                                                .child(st_text),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                            .text_color(theme.muted)
                                            .child(code),
                                    ),
                            );
                        }
                    }
                    if !any {
                        available = available.child(
                            div()
                                .py(pad(tokens::SPACE_9XL))
                                .text_center()
                                .text_size(pad(tokens::TEXT_SIZE_META))
                                .text_color(theme.muted)
                                .child(t("ocr.languagePicker.noResults")),
                        );
                    }
                    if form.languages.len() > 1 {
                        available = available.child(
                            div()
                                .py(pad(tokens::SPACE_9XL))
                                .text_size(pad(tokens::TEXT_SIZE_META))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(t("ocr.languagePicker.multiLanguageNote")),
                        );
                    }
                    body = body.child(available);
                    footer_buttons.push(
                        FooterAction::new(Act::EditorCancel, ButtonKind::Ghost, t("common.cancel"))
                            .leading(),
                    );
                    footer_buttons.push(FooterAction::new(
                        Act::EditorDone,
                        ButtonKind::Primary,
                        t("ocr.done"),
                    ));
                }
            }
            (_, Page::Options) => {
                for (act, label_key, (value_key, help_key)) in [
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
                    body = body.child(self.ocr_setting_row(
                        ocr,
                        act,
                        t(label_key),
                        t(value_key),
                        Some(t(help_key)),
                        active_target == Some(act),
                        theme,
                        scale,
                        cx,
                    ));
                }
                footer_buttons.push(
                    FooterAction::new(Act::Defaults, ButtonKind::Ghost, t("ocr.useDefaults"))
                        .leading(),
                );
                footer_buttons.push(FooterAction::new(
                    Act::EditorDone,
                    ButtonKind::Primary,
                    t("ocr.done"),
                ));
            }
        }

        let footer_selected = active_target.and_then(|active_act| {
            footer_buttons
                .iter()
                .position(|action| action.enabled && action.act == active_act)
        });
        let entity = cx.entity();
        let on_dismiss = entity.clone();
        let editor_open = ocr.page != Page::Main
            && !session.active()
            && !matches!(
                session.status,
                Status::Finished(Outcome::Applied { .. } | Outcome::NothingToDo { .. })
            );
        let mut modal = ui::Dialog::new(&dialog.focus, title)
            .width(tokens::OCR_DIALOG_MAX_WIDTH)
            .description_size(tokens::TEXT_SIZE_KICKER)
            .header_border(false)
            .scrollbar_gutter(false)
            .body_vertical_padding(0.0, tokens::SPACE_3XL)
            .close_ring(false)
            .keyboard(false)
            .selected(footer_selected)
            .on_dismiss(t("common.close"), move |window, cx| {
                on_dismiss.update(cx, |viewer, cx| {
                    if editor_open {
                        viewer.close_ocr_editor(false, window, cx);
                    } else {
                        viewer.dismiss(window, cx);
                    }
                })
            });
        if show_document_subtitle && let Some(name) = self.shared().map(|d| d.read(cx).name()) {
            modal = modal.description(name);
        }
        if let Some(leading) = footer_leading {
            modal = modal.footer_leading(leading);
        }
        for action in footer_buttons {
            let entity = entity.clone();
            let act = action.act;
            let mut button = DialogButton::new(action.kind, action.label, move |window, cx| {
                entity.update(cx, |viewer, cx| viewer.ocr_activate(act, window, cx))
            })
            .disabled(!action.enabled);
            if let Some(icon) = action.icon {
                button = button.icon(icon);
            }
            if action.leading {
                button = button.leading();
            }
            modal = modal.button(button);
        }
        modal.child(body).into_any_element()
    }

    pub(crate) fn ocr_dialog_open(&self) -> bool {
        self.ocr_dialog().is_some()
    }

    /// The run's state while no dialog shows it: progress, or an outcome not seen yet.
    pub(crate) fn ocr_toast(
        &self,
        open: impl Fn(&mut Window, &mut App) + 'static,
        cx: &App,
    ) -> Option<ui::ToastItem> {
        use ui::{ToastAction, ToastItem, ToastLifetime, ToastTone};
        if self.ocr_dialog_open() {
            return None;
        }
        let document = self.shared()?;
        let id = format!("ocr-{}", document.entity_id());
        let session = &document.read(cx).ocr;
        let strings = &cx.global::<Settings>().active.strings;
        let details = ToastAction::new("ocr-status-open", text(cx, "activity.details"), open);
        match &session.status {
            Status::Running(_) | Status::Applying => {
                let line = match &session.status {
                    Status::Running(Phase::Processing { done, total }) => {
                        let count = session::fill(
                            strings.text("activity.count"),
                            &[
                                ("completed", strings.format_uint(u64::from(*done))),
                                ("total", strings.format_uint(u64::from(*total))),
                            ],
                        );
                        session.estimate.after(count, strings)
                    }
                    status => session::progress(status, strings).0,
                };
                let mut toast = ToastItem::new(id, ToastTone::Info, text(cx, "ocr.button"))
                    .description(line)
                    .lifetime(ToastLifetime::Persistent)
                    .dismissible(false)
                    .action(details);
                toast.spinning = true;
                if matches!(session.status, Status::Running(_)) && !session.stopping {
                    let document = document.downgrade();
                    toast = toast.action(ToastAction::new(
                        "ocr-status-cancel",
                        text(cx, "common.cancel"),
                        move |_, cx| {
                            let _ = document.update(cx, |document, cx| document.cancel_ocr(cx));
                        },
                    ));
                }
                Some(toast)
            }
            Status::Finished(outcome) if session.unseen && *outcome != Outcome::Cancelled => {
                let document_ref = document.read(cx);
                let unsaved = document_ref.dirty();
                let low_confidence_count = document_ref.ocr_low_confidence_pages().len();
                let (title, warn, lines) =
                    session::outcome(outcome, low_confidence_count, unsaved, strings);
                let has_low_confidence = low_confidence_count > 0;
                let persist = matches!(
                    outcome,
                    Outcome::Applied { outline } if unsaved && outline.read > 0
                ) || has_low_confidence;
                let first_line = lines
                    .iter()
                    .flat_map(|line| line.lines())
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map(str::to_owned);
                let mut toast = match outcome {
                    Outcome::Failed { code, outline } => {
                        let mut parts = vec![format!("code: {code}")];
                        parts.extend(outline.errors.iter().cloned());
                        let reason = parts.join("\n");
                        ToastItem::error(id, title, first_line, Some(reason))
                    }
                    _ => {
                        let tone = if warn {
                            ToastTone::Warning
                        } else {
                            ToastTone::Success
                        };
                        let mut item = ToastItem::new(id, tone, title);
                        if let Some(first) = first_line {
                            item = item.description(first);
                        }
                        if persist {
                            item = item.lifetime(ToastLifetime::Persistent);
                        }
                        item
                    }
                };
                if warn || has_low_confidence {
                    toast = toast.action(details);
                }
                let generation = session.generation;
                let dismiss_doc = document.downgrade();
                let expire_doc = document.downgrade();
                toast = toast
                    .revision(generation)
                    .on_dismiss(move |_, cx| {
                        let _ = dismiss_doc.update(cx, |document, cx| {
                            if document.ocr.generation == generation {
                                document.ocr.unseen = false;
                                cx.notify();
                            }
                        });
                    })
                    .on_expire(move |cx| {
                        let _ = expire_doc.update(cx, |document, cx| {
                            if document.ocr.generation == generation {
                                document.ocr.unseen = false;
                                cx.notify();
                            }
                        });
                    });
                Some(toast)
            }
            _ => None,
        }
    }
}

impl OcrDialog {
    pub(super) fn focus(&self, cx: &App) -> Option<FocusHandle> {
        (self.page == Page::Languages).then(|| self.search.focus_handle(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::run::Outline;
    use crate::viewport::tab::tests::{editable_tab, linked};
    use gpui::VisualTestContext;

    fn open(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.open_ocr(window, cx)));
        cx.run_until_parked();
    }

    fn press(keys: &str, cx: &mut VisualTestContext) {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_next_ocr_starts_with_the_choices_and_the_notice_names_kept_pages(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("ocr-next-run", cx);
        cx.executor().allow_parking();
        let finish = |errors: Vec<String>, cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let document = view.read(cx).ocr_document().unwrap();
                document.update(cx, |document, _| {
                    document.ocr.status = Status::Finished(Outcome::Applied {
                        outline: Outline {
                            errors,
                            diagnostics: vec![crate::ocr::run::Diagnostic {
                                code: "OCR_EXISTING_TEXT_SKIPPED".into(),
                                info: true,
                                page: Some(2),
                            }],
                            omitted: 0,
                            read: 2,
                            ..Outline::default()
                        },
                    });
                    document.ocr.unseen = true;
                });
            });
        };
        finish(Vec::new(), cx);
        let notice = cx.update(|_, cx| view.read(cx).ocr_toast(|_, _| {}, cx).unwrap());
        assert_eq!(notice.tone, ui::ToastTone::Success);
        let description = notice.description.expect("toast must describe the outcome");
        assert!(
            description.contains("2 pages got text."),
            "toast should keep recognized page count: {description}"
        );
        assert!(
            description.contains("Pages that kept their existing text: 1."),
            "toast must not drop kept-pages count when read > 0: {description}"
        );
        open(&view, cx);
        let start = |cx: &mut VisualTestContext| {
            cx.read(|cx| view.read(cx).ocr_targets(cx).contains(&Act::Start))
        };
        assert!(start(cx), "the old result stands before the choices");
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.dismiss(window, cx)));

        // What went wrong is still told first.
        finish(vec!["Page 3 failed".into()], cx);
        open(&view, cx);
        assert!(!start(cx));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_running_ocr_says_that_reading_goes_on(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-keep-reading", cx);
        cx.executor().allow_parking();
        open(&view, cx);
        cx.refresh().unwrap();
        cx.run_until_parked();
        assert!(cx.debug_bounds("ocr-keep-reading").is_none());
        cx.update(|_, cx| {
            let document = view.read(cx).ocr_document().unwrap();
            document.update(cx, |document, cx| {
                document.ocr.status = Status::Running(Phase::Processing { done: 2, total: 9 });
                cx.notify();
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        assert!(cx.debug_bounds("ocr-keep-reading").is_some());
        // Enter in a window that was only opened to look must not throw the finished pages away.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(!view.read(cx).ocr_dialog_open());
            assert!(!view.read(cx).ocr_document().unwrap().read(cx).ocr.stopping);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_runs_behind_the_dialog_and_reports_hidden_outcomes(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-background", cx);
        // Start runs OCR on its own thread, which wakes the test scheduler.
        cx.executor().allow_parking();
        open(&view, cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.ocr_activate(Act::Start, window, cx));
            let toast = |cx: &App| {
                let weak = view.downgrade();
                view.read(cx).ocr_toast(
                    move |window, cx| {
                        weak.update(cx, |viewer, cx| viewer.open_ocr(window, cx))
                            .unwrap();
                    },
                    cx,
                )
            };
            let running = toast(cx).expect("starting closes the dialog and shows progress");
            assert_eq!(
                cx.global::<Settings>().active.ocr_languages,
                ["eng"],
                "the next file starts with the languages of this run"
            );
            assert_eq!(running.title.as_ref(), "OCR");
            assert_eq!(running.lifetime, ui::ToastLifetime::Persistent);
            assert!(running.spinning && !running.dismissible);
            assert_eq!(running.actions[0].label.as_ref(), "Details");
            assert_eq!(running.actions[1].label.as_ref(), "Cancel");
            (running.actions[0].on_click)(window, cx);
            assert!(toast(cx).is_none());
            assert!(!view.read(cx).ocr_targets(cx).contains(&Act::Start));
            view.update(cx, |viewer, cx| viewer.ocr_activate(Act::Hide, window, cx));
            let reopened = toast(cx).expect("hiding Details keeps the run");
            assert_eq!(reopened.id, running.id);
            (reopened.actions[1].on_click)(window, cx);
            let doc = view.read(cx).ocr_document().unwrap();
            assert!(doc.read(cx).ocr.stopping);

            doc.update(cx, |doc, _| {
                doc.ocr.status = Status::Finished(Outcome::Applied {
                    outline: Outline::default(),
                });
                doc.ocr.unseen = true;
            });
            let result = toast(cx).unwrap();
            assert_eq!(result.id, running.id);
            assert_eq!(result.tone, ui::ToastTone::Success);
            assert_eq!(result.lifetime, ui::ToastLifetime::Default);
            assert_eq!(
                result.title.as_ref(),
                "OCR complete - PDF is now searchable"
            );

            doc.update(cx, |doc, _| {
                let outline = Outline {
                    errors: vec!["First error\nSecond error".into()],
                    ..Default::default()
                };
                doc.ocr.status = Status::Finished(Outcome::Failed {
                    code: "start".into(),
                    outline,
                });
            });
            let failed = toast(cx).unwrap();
            assert_eq!(failed.tone, ui::ToastTone::Error);
            assert_eq!(failed.description.as_deref(), Some("First error"));
            (failed.actions[0].on_click)(window, cx);
            assert!(toast(cx).is_none());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_starts_with_the_language_of_the_app_then_with_the_last_one_used(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("ocr-languages", cx);
        cx.executor().allow_parking();
        let offered = |cx: &mut gpui::VisualTestContext| {
            open(&view, cx);
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| viewer.dismiss(window, cx));
                let document = view.read(cx).ocr_document().unwrap();
                document.read(cx).ocr.settings.languages.clone()
            })
        };
        cx.update(|_, cx| {
            cx.global_mut::<Settings>().active.strings =
                crate::shell::catalog::Strings::new(crate::shell::catalog::language("de"));
        });
        assert_eq!(
            offered(cx),
            ["deu"],
            "the first OCR reads the app's language"
        );

        cx.update(|_, cx| Settings::remember_ocr_languages(&["rus", "eng"], cx));
        assert_eq!(offered(cx), ["rus", "eng"], "then those of the last OCR");

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| viewer.edit_ocr(cx, |s| s.toggle("eng")));
            Settings::remember_ocr_languages(&["fra"], cx);
        });
        assert_eq!(offered(cx), ["rus"], "a file keeps what was chosen in it");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_option_row_opens_its_list_and_changes_only_on_a_pick(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-select", cx);
        open(&view, cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::Options, window, cx)
            })
        });
        let draft = |cx: &mut VisualTestContext| {
            cx.read(|cx| view.read(cx).ocr_dialog().unwrap().draft.clone().unwrap())
        };
        let before = draft(cx);
        press("enter", cx);
        assert_eq!(draft(cx), before);
        press("down enter", cx);
        let after = draft(cx);
        let mut expected = before.clone();
        choose(
            Act::Quality,
            &mut expected,
            (choice_index(Act::Quality, &before) + 1) % Quality::ALL.len(),
        );
        assert_ne!(expected.quality, before.quality);
        assert_eq!(after, expected);
        // The keyboard is back on the rows.
        press("down enter escape", cx);
        assert_eq!(draft(cx), after);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn escape_in_the_custom_range_leaves_the_field_and_keeps_the_dialog(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("ocr-range-escape", cx);
        open(&view, cx);
        press("enter", cx);
        press("end enter", cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_input("1");
        press("escape", cx);
        cx.read(|cx| {
            let dialog = view.read(cx).ocr_dialog().expect("the dialog stays");
            assert_eq!(dialog.custom.read(cx).text(), "1");
        });
        press("escape", cx);
        cx.read(|cx| assert!(view.read(cx).ocr_dialog().is_none()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn start_is_disabled_and_refused_while_custom_range_is_invalid(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-invalid-custom-range", cx);
        open(&view, cx);
        let total = cx.read(|cx| view.read(cx).pages().len() as u32);
        assert!(total >= 1);
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(
                viewer.ocr_targets(cx).contains(&Act::Start),
                "Start should be enabled for All pages"
            );
        });

        // Switch page range to Custom (initially empty -> invalid).
        press("enter", cx);
        press("end enter", cx);
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(
                !viewer.ocr_targets(cx).contains(&Act::Start),
                "Start must be disabled when custom range is empty"
            );
        });

        for bad in [format!("1,{}", total + 1), format!("1-{}", total + 2)] {
            cx.update(|window, cx| {
                let field = view.read(cx).ocr_dialog().unwrap().custom.clone();
                field.update(cx, |field, cx| field.clear_text(cx));
                window.focus(&field.focus_handle(cx), cx);
                window.draw(cx).clear(cx);
            });
            cx.simulate_input(&bad);
            cx.run_until_parked();
            press("escape", cx);
            cx.read(|cx| {
                let viewer = view.read(cx);
                assert!(
                    !viewer.ocr_targets(cx).contains(&Act::Start),
                    "Start must be disabled for invalid custom range {bad:?}"
                );
            });
            let target_count = cx.read(|cx| view.read(cx).ocr_targets(cx).len());
            for _ in 0..target_count {
                press("tab", cx);
                cx.read(|cx| {
                    let viewer = view.read(cx);
                    let selected = viewer.controls.dialog.as_ref().unwrap().selected;
                    assert_ne!(
                        viewer.ocr_targets(cx).get(selected),
                        Some(&Act::Start),
                        "keyboard must not reach Start for {bad:?}"
                    );
                });
            }
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| viewer.ocr_activate(Act::Start, window, cx))
            });
            cx.run_until_parked();
            cx.read(|cx| {
                let viewer = view.read(cx);
                let doc = viewer.ocr_document().unwrap();
                assert_eq!(doc.read(cx).ocr.status, Status::Idle);
                assert_eq!(
                    viewer.ocr_dialog().unwrap().refusal,
                    Some("errors.ocr.noValidPages")
                );
            });
        }

        // Entering a valid custom range re-enables Start.
        cx.update(|window, cx| {
            let field = view.read(cx).ocr_dialog().unwrap().custom.clone();
            field.update(cx, |field, cx| field.clear_text(cx));
            window.focus(&field.focus_handle(cx), cx);
            window.draw(cx).clear(cx);
        });
        cx.simulate_input("1");
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(
                viewer.ocr_targets(cx).contains(&Act::Start),
                "Start should re-enable once custom range is valid"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn reopening_ocr_keeps_cached_model_states_without_flashing_downloads(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("ocr-cached-states", cx);
        let doc = cx.read(|cx| view.read(cx).ocr_document().unwrap());
        let mut seeded = HashMap::new();
        seeded.insert("eng", State::Installed);
        cx.update(|_, cx| {
            doc.update(cx, |doc, _| {
                doc.ocr.cached_states = Some(seeded);
            });
        });
        // Open without pumping background tasks yet: states must already be populated.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_ocr(window, cx);
                let dialog = viewer.ocr_dialog().expect("dialog open");
                assert_eq!(
                    dialog.states.shown().and_then(|s| s.get("eng")).copied(),
                    Some(State::Installed),
                    "reopen must seed from cached_states so installed models never flash missing"
                );
            });
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_linked_ocr_dialog_validates_its_own_range(cx: &mut gpui::TestAppContext) {
        let (pair, cx) = linked(cx, "ocr-linked-range");
        let (shared, a, b, dir) = cx.read(|cx| {
            let pair = pair.read(cx);
            (
                pair.shared.clone(),
                pair.a.clone(),
                pair.b.clone(),
                pair.dir.clone(),
            )
        });
        cx.update(|_, cx| {
            shared.update(cx, |doc, _| {
                doc.ocr.settings.page_range = PageRange::Custom;
                doc.ocr.settings.custom = "99".into();
            })
        });
        open(&a, cx);
        cx.update(|_, cx| {
            shared.update(cx, |doc, _| {
                doc.ocr.settings.custom = "1".into();
            })
        });
        open(&b, cx);
        cx.read(|cx| assert!(!a.read(cx).ocr_targets(cx).contains(&Act::Start)));
        cx.update(|window, cx| a.update(cx, |viewer, cx| viewer.start_ocr(window, cx)));
        cx.read(|cx| {
            assert_eq!(shared.read(cx).ocr.status, Status::Idle);
            assert_eq!(
                a.read(cx).ocr_dialog().unwrap().refusal,
                Some("errors.ocr.noValidPages")
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn confirming_options_in_one_linked_view_preserves_languages_confirmed_in_the_other(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pair, cx) = linked(cx, "ocr-linked-partial-commit");
        let (shared, a, b, dir) = cx.update(|_, cx| {
            let pair = pair.read(cx);
            (
                pair.shared.clone(),
                pair.a.clone(),
                pair.b.clone(),
                pair.dir.clone(),
            )
        });
        // View A opens Options (staging a draft with initial languages=["eng"]).
        open(&a, cx);
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::Options, window, cx);
                viewer.edit_ocr(cx, |s| s.set_quality(Quality::PoorScan));
            });
        });
        // View B opens Languages, adds French, and confirms Done.
        open(&b, cx);
        cx.update(|window, cx| {
            b.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::Languages, window, cx);
                viewer.ocr_activate(Act::Toggle("fra"), window, cx);
                viewer.ocr_activate(Act::EditorDone, window, cx);
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(shared.read(cx).ocr.settings.languages, vec!["eng", "fra"]);
        });
        // View A now confirms Options Done: must NOT revert view B's languages!
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::EditorDone, window, cx);
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let settings = &shared.read(cx).ocr.settings;
            assert_eq!(settings.languages, vec!["eng", "fra"]);
            assert_eq!(settings.quality, Quality::PoorScan);
            assert_eq!(settings.preprocessing, Preprocessing::Clean);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn languages_subpage_renders_one_row_per_selected_language_and_warning_result_shows_copy_logs(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("ocr-layout-surfaces", cx);
        open(&view, cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::Languages, window, cx);
                viewer.ocr_activate(Act::Toggle("deu"), window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("ocr-selected-row-eng").is_some());
        assert!(cx.debug_bounds("ocr-selected-row-deu").is_some());
        assert!(cx.debug_bounds("ocr-promote-deu").is_some());
        assert!(cx.debug_bounds("ocr-language-available").is_some());

        // Simulate a partial-warning result and verify warning box + copy logs button render.
        let doc = cx.read(|cx| view.read(cx).ocr_document().unwrap());
        cx.update(|_, cx| {
            doc.update(cx, |doc, cx| {
                doc.ocr.status = Status::Finished(Outcome::Applied {
                    outline: Outline {
                        errors: vec!["Page 1 warning".to_owned()],
                        ..Outline::default()
                    },
                });
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("ocr-results-panel").is_some());
        assert!(cx.debug_bounds("ocr-results-warning").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A11.03: the report describes the run that failed, not what the dialog says since.
    #[gpui::test]
    fn copied_logs_name_the_settings_and_pages_of_the_run(cx: &mut gpui::TestAppContext) {
        use crate::ocr::{chooser::Pages, run::Handle, session::Run};
        let (dir, view, cx) = editable_tab("ocr-logs-of-the-run", cx);
        cx.update(|_, cx| {
            let doc = view.read(cx).ocr_document().unwrap();
            doc.update(cx, |doc, _| {
                doc.ocr.settings.languages = vec!["deu"];
                let pages = Pages::Ranges(vec![(2, 3)]);
                let run = Run::new(doc.ocr.settings.clone(), pages, Handle::default());
                doc.ocr.begin(run.clone());
                let outcome = Outcome::Failed {
                    code: "engine".into(),
                    outline: Outline::default(),
                };
                doc.ocr.end(&run, outcome);
                doc.ocr.settings.languages = vec!["fra"];
            });
            view.update(cx, |viewer, cx| viewer.copy_ocr_logs(cx));
        });
        let report = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap();
        assert!(
            report.contains("deu") && !report.contains("fra"),
            "{report}"
        );
        assert!(report.contains("[(2, 3)]"), "{report}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_language_picker_stays_stable_across_every_frame_on_inventory_refresh(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("ocr-every-frame", cx);
        let doc = cx.read(|cx| view.read(cx).ocr_document().unwrap());
        let mut seeded = HashMap::new();
        seeded.insert("eng", State::Installed);
        cx.update(|_, cx| {
            doc.update(cx, |doc, _| {
                doc.ocr.cached_states = Some(seeded);
            });
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_ocr(window, cx);
                viewer.ocr_activate(Act::Languages, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let selectors = ["ocr-selected-row-eng", "ocr-language-available"];
        let frames = crate::ui::kept::assert_stable_across_frames(cx, &selectors, |cx| {
            cx.update(|_, cx| {
                doc.update(cx, |doc, cx| {
                    doc.ocr.generation += 1;
                    cx.notify();
                });
            });
        });
        assert!(
            frames[0].iter().all(|&seen| seen) && frames.last().unwrap().iter().all(|&seen| seen),
            "expected OCR language picker rows present on first and last frame: {frames:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_p10_done_in_an_untouched_options_view_keeps_the_other_choice(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pair, cx) = linked(cx, "ocr-linked-same-options");
        let (shared, a, b, dir) = cx.update(|_, cx| {
            let pair = pair.read(cx);
            (
                pair.shared.clone(),
                pair.a.clone(),
                pair.b.clone(),
                pair.dir.clone(),
            )
        });
        open(&a, cx);
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::Options, window, cx)
            })
        });
        open(&b, cx);
        cx.update(|window, cx| {
            b.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::Options, window, cx);
                viewer.edit_ocr(cx, |s| s.segmentation = Segmentation::SparseText);
                viewer.ocr_activate(Act::EditorDone, window, cx);
            })
        });
        assert_eq!(
            cx.read(|cx| shared.read(cx).ocr.settings.segmentation),
            Segmentation::SparseText
        );
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::EditorDone, window, cx)
            })
        });
        assert_eq!(
            cx.read(|cx| shared.read(cx).ocr.settings.segmentation),
            Segmentation::SparseText,
            "untouched linked view must retain the confirmed layout choice"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_p10_keyboard_scrolls_an_available_language_into_view(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-keyboard-reveal", cx);
        open(&view, cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::Languages, window, cx)
            })
        });
        cx.run_until_parked();
        let targets = cx.read(|cx| view.read(cx).ocr_targets(cx));
        let (last, code) = targets
            .iter()
            .enumerate()
            .filter_map(|(i, a)| match a {
                Act::Toggle(code) => Some((i, *code)),
                _ => None,
            })
            .next_back()
            .expect("available languages loaded");
        press("tab", cx);
        for _ in 1..last {
            press("down", cx);
        }
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(
                viewer.ocr_targets(cx)[viewer.controls.dialog.as_ref().unwrap().selected],
                Act::Toggle(code)
            );
        });
        let clip = cx.debug_bounds("ocr-language-available").unwrap();
        let row = cx
            .debug_bounds(format!("ocr-avail-row-{code}").leak())
            .expect("the selected row should be visible");
        assert!(
            row.top() >= clip.top() && row.bottom() <= clip.bottom(),
            "keyboard left {code} outside list: {row:?} vs {clip:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn tab_and_shift_tab_come_back_to_the_custom_range(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-tab-custom-range", cx);
        open(&view, cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.ocr_step(Act::PageRange, -1, window, cx)
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let custom = cx.read(|cx| view.read(cx).ocr_dialog().unwrap().custom.focus_handle(cx));
        assert!(cx.update(|window, _| custom.is_focused(window)));
        let stops = cx.read(|cx| view.read(cx).ocr_targets(cx).len());
        for keys in ["tab", "shift-tab"] {
            let mut visits = 0;
            for _ in 0..stops {
                press(keys, cx);
                visits += usize::from(cx.update(|window, _| custom.is_focused(window)));
            }
            assert_eq!(visits, 1, "{keys} must pass the custom range once a round");
            assert!(cx.update(|window, _| custom.is_focused(window)));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_p10_shift_tab_returns_to_a_search_with_no_matches(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-no-matches-tab", cx);
        open(&view, cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::Languages, window, cx)
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_input("nonexistentzzz");
        press("tab", cx);
        press("shift-tab", cx);
        cx.update(|window, cx| {
            assert!(
                view.read(cx)
                    .ocr_dialog()
                    .unwrap()
                    .search
                    .focus_handle(cx)
                    .is_focused(window),
                "Shift-Tab must return to the search to correct a miss"
            )
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_p10_cancelling_in_another_document_refreshes_a_downloading_row(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("ocr-shared-inventory", cx);
        cx.executor().allow_parking();
        open(&view, cx);
        let other = cx.update(|_, cx| {
            let path = dir.join("other.pdf");
            std::fs::write(&path, b"%PDF-1.4\n%%EOF\n").unwrap();
            let edits = crate::pilot_edit::PilotEdit::new(path.clone(), None);
            cx.new(|cx| SharedDocument::new(path, "rev-2".into(), Some(edits), cx))
        });
        let status = |view: &Entity<Viewer>, cx: &App| {
            let dialog = view.read(cx).ocr_dialog().unwrap();
            dialog
                .states
                .shown()
                .and_then(|rows| rows.get("syr"))
                .copied()
        };
        assert_eq!(cx.read(|cx| status(&view, cx)), Some(State::Missing));
        cx.update(|_, cx| {
            // Replay the inventory returned while this other document is downloading.
            view.update(cx, |viewer, cx| {
                let key = Some((
                    viewer.ocr_document().unwrap().read(cx).ocr.generation,
                    session::model_generation(cx),
                ));
                let states = &mut viewer.ocr_dialog_mut().unwrap().states;
                let mut rows = states.shown().unwrap().clone();
                rows.insert("syr", State::Downloading);
                states.set_ready(key, rows);
            });
            // Without an engine the run could fail before the cancel.
            crate::ocr::run::HOLD_UNTIL_CANCELLED.set(true);
            other.update(cx, |doc, cx| {
                doc.start_ocr(chooser::Pages::All { count: 1 }, cx).unwrap();
                doc.cancel_ocr(cx);
            });
        });
        let start = std::time::Instant::now();
        while cx.read(|cx| other.read(cx).ocr.active())
            && start.elapsed() < std::time::Duration::from_secs(4)
        {
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| other.read(cx).ocr.status.clone()),
            Status::Finished(Outcome::Cancelled)
        );
        assert_eq!(
            cx.read(|cx| status(&view, cx)),
            Some(State::Missing),
            "second document should no longer present the cancelled download"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_p10_review_unreadable_pack_is_visible_and_start_can_repair(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("ocr-review-start-unavailable", cx);
        open(&view, cx);
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let required = viewer
                    .ocr_document()
                    .unwrap()
                    .read(cx)
                    .ocr
                    .settings
                    .languages[0];
                assert_ne!(required, "syr");
                let key = *viewer.ocr_dialog().unwrap().states.shown_key().unwrap();
                let mut rows = viewer.ocr_dialog().unwrap().states.shown().unwrap().clone();
                rows.insert("syr", State::Unreadable);
                rows.insert("ita_old", State::Unreadable);
                viewer
                    .ocr_dialog_mut()
                    .unwrap()
                    .states
                    .set_ready(key, rows.clone());
                assert!(
                    viewer.ocr_targets(cx).contains(&Act::Start),
                    "unselected unreadable pack affected this job"
                );
                rows.insert(required, State::Unreadable);
                viewer.ocr_dialog_mut().unwrap().states.set_ready(key, rows);
                assert!(
                    viewer.ocr_targets(cx).contains(&Act::Start),
                    "Start must offer the existing repair path for the required model"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_p10_review_explicit_defaults_overrides_later_draft_segmentation(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pair, cx) = linked(cx, "ocr-linked-use-defaults");
        let (shared, a, b, dir) = cx.update(|_, cx| {
            let pair = pair.read(cx);
            (
                pair.shared.clone(),
                pair.a.clone(),
                pair.b.clone(),
                pair.dir.clone(),
            )
        });
        open(&a, cx);
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::Options, window, cx)
            })
        });
        open(&b, cx);
        cx.update(|window, cx| {
            b.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::Options, window, cx);
                viewer.edit_ocr(cx, |s| s.segmentation = Segmentation::SparseText);
                viewer.ocr_activate(Act::EditorDone, window, cx);
            })
        });
        assert_eq!(
            cx.read(|cx| shared.read(cx).ocr.settings.segmentation),
            Segmentation::SparseText
        );
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::Defaults, window, cx);
                viewer.ocr_activate(Act::EditorDone, window, cx);
            })
        });
        assert_eq!(
            cx.read(|cx| shared.read(cx).ocr.settings.segmentation),
            Segmentation::Auto
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_p10_repair_unreadable_required_pack_keeps_start_available(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("ocr-repair-required", cx);
        cx.executor().allow_parking();
        open(&view, cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let document = viewer.ocr_document().unwrap();
                let required = document.read(cx).ocr.settings.languages[0];
                let key = *viewer.ocr_dialog().unwrap().states.shown_key().unwrap();
                let mut rows = viewer.ocr_dialog().unwrap().states.shown().unwrap().clone();
                for row in rows.values_mut() {
                    *row = State::Installed;
                }
                rows.insert(required, State::Unreadable);
                viewer
                    .ocr_dialog_mut()
                    .unwrap()
                    .states
                    .set_ready(key, rows.clone());
                assert!(
                    viewer.ocr_targets(cx).contains(&Act::Start),
                    "required model repair must remain accessible"
                );
                assert_eq!(
                    document
                        .read(cx)
                        .ocr
                        .settings
                        .download_count(&|code| rows[code]),
                    1
                );
                viewer.start_ocr(window, cx);
                assert!(
                    document.read(cx).ocr.active(),
                    "Start must reach OCR's existing model repair path"
                );
                document.update(cx, |doc, cx| doc.cancel_ocr(cx));
            });
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_completion_reports_page_counts_and_not_saved_yet_until_saved(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ocr::chooser::Pages;
        use crate::pilot_edit::Adopted;
        use std::time::Duration;

        let (dir, view, cx) = editable_tab("ocr-counts-unsaved", cx);
        let toasts = cx.update(|_, cx| {
            ui::ToastHost::new(
                ui::ToastLabels {
                    dismiss: "Dismiss".into(),
                    dismiss_all: "Dismiss all".into(),
                    details: "Details".into(),
                    copy: "Copy".into(),
                    copied: "Copied".into(),
                },
                cx,
            )
        });
        let doc = cx.read(|cx| view.read(cx).ocr_document().unwrap());
        let toast_id = cx.update(|_, cx| {
            doc.update(cx, |doc, cx| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 4 });
                let outline = Outline {
                    read: 3,
                    textless: 1,
                    ..Outline::default()
                };
                doc.ocr_committed(&run, Adopted { after: 2 }, outline, cx);
            });
            let toast = view.read(cx).ocr_toast(|_, _| {}, cx).unwrap();
            let id = toast.id.clone();
            assert_eq!(toast.lifetime, ui::ToastLifetime::Persistent);
            assert_eq!(
                toast.description.as_deref(),
                Some("3 pages got text. 1 page got none. Not saved yet.")
            );
            toasts.update(cx, |host, cx| host.sync_group("viewer", vec![toast], cx));
            id
        });
        cx.background_executor.advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(
                toasts.read(cx).contains(&toast_id),
                "unsaved OCR toast must remain persistent before saving"
            );
        });

        // Once the document is no longer dirty, "Not saved yet." drops out and the clean
        // toast transitions to the default timed lifetime and expires in ToastHost.
        cx.update(|_, cx| {
            doc.update(cx, |doc, _| {
                doc.edits = None;
            });
            let saved_toast = view.read(cx).ocr_toast(|_, _| {}, cx).unwrap();
            assert_eq!(saved_toast.lifetime, ui::ToastLifetime::Default);
            assert_eq!(
                saved_toast.description.as_deref(),
                Some("3 pages got text. 1 page got none.")
            );
            toasts.update(cx, |host, cx| {
                host.sync_group("viewer", vec![saved_toast], cx)
            });
        });
        cx.background_executor.advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(
                !toasts.read(cx).contains(&toast_id),
                "clean OCR toast must auto-expire after saving"
            );
            assert!(!doc.read(cx).ocr.unseen);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_low_confidence_pages_open_in_results_and_jump_without_losing_the_list(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ocr::chooser::Pages;
        use crate::ocr::run::LowConfidencePage;
        use crate::pilot_edit::Adopted;

        let (dir, view, cx) = editable_tab("ocr-low-confidence", cx);
        cx.executor().allow_parking();
        cx.update(|_, cx| {
            let doc = view.read(cx).ocr_document().unwrap();
            doc.update(cx, |doc, cx| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 4 });
                let outline = Outline {
                    read: 4,
                    textless: 0,
                    low_confidence: vec![
                        LowConfidencePage {
                            page: 2,
                            confidence: 48,
                        },
                        LowConfidencePage {
                            page: 3,
                            confidence: 63,
                        },
                    ],
                    ..Outline::default()
                };
                doc.ocr_committed(&run, Adopted { after: 2 }, outline, cx);
            });
        });

        let toast = cx.update(|_, cx| view.read(cx).ocr_toast(|_, _| {}, cx).unwrap());
        assert_eq!(toast.tone, ui::ToastTone::Success);
        assert_eq!(toast.lifetime, ui::ToastLifetime::Persistent);
        assert_eq!(
            toast.description.as_deref(),
            Some("4 pages got text. 2 pages may have OCR errors. Not saved yet.")
        );
        assert_eq!(toast.actions.len(), 1);
        assert_eq!(toast.actions[0].label.as_ref(), "Details");

        // Opening OCR keeps the results panel so the user sees the pages to check,
        // exposes summary + labelled list to assistive technology, and puts Close first.
        cx.simulate_accessibility_activation();
        open(&view, cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("ocr-results-panel").is_some());
        assert!(cx.debug_bounds("ocr-results-summary").is_some());
        assert!(cx.debug_bounds("ocr-low-confidence-list").is_some());
        assert!(cx.debug_bounds("ocr-low-confidence-rows").is_some());
        assert!(cx.debug_bounds("ocr-low-confidence-page-2").is_some());
        assert!(cx.debug_bounds("ocr-low-confidence-page-3").is_some());
        let a11y_tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
        assert!(
            a11y_tree.contains("4 pages got text. 2 pages may have OCR errors. Not saved yet."),
            "screen reader announcement must include OCR summary: {a11y_tree}"
        );
        assert!(
            a11y_tree.contains("Pages to check"),
            "low-confidence list must have an accessible name: {a11y_tree}"
        );
        cx.read(|cx| {
            let targets = view.read(cx).ocr_targets(cx);
            assert_eq!(targets.first(), Some(&Act::Acknowledge));
            assert!(
                targets
                    .iter()
                    .any(|act| matches!(act, Act::JumpPage { page: 2, .. }))
            );
            assert!(
                targets
                    .iter()
                    .any(|act| matches!(act, Act::JumpPage { page: 3, .. }))
            );
            assert!(!targets.contains(&Act::Start));
        });

        // Choosing Export to Word keeps the "Pages to check" list reachable afterwards.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::ExportDocx, window, cx)
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.dismiss(window, cx)));
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(
                view.read(cx).ocr_toast(|_, _| {}, cx).is_some(),
                "Export to Word must not discard unseen low-confidence pages"
            );
        });
        open(&view, cx);
        cx.read(|cx| {
            assert!(
                view.read(cx)
                    .ocr_targets(cx)
                    .iter()
                    .any(|act| matches!(act, Act::JumpPage { page: 2, .. }))
            );
        });

        // Jumping to a doubtful page closes the dialog, moves to that page, and keeps the list reachable.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let jump = viewer
                    .ocr_targets(cx)
                    .into_iter()
                    .find(|act| matches!(act, Act::JumpPage { page: 3, .. }))
                    .unwrap();
                viewer.ocr_activate(jump, window, cx)
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(!view.read(cx).ocr_dialog_open());
            assert_eq!(view.read(cx).page, 3);
            assert!(view.read(cx).ocr_toast(|_, _| {}, cx).is_some());
        });

        // Re-opening shows the list again; pressing Enter closes (Close is first target).
        open(&view, cx);
        cx.read(|cx| {
            assert!(
                view.read(cx)
                    .ocr_targets(cx)
                    .iter()
                    .any(|act| matches!(act, Act::JumpPage { page: 2, .. }))
            );
        });
        // A linked view finishes its held delete after paint. The same row number
        // now belongs to another doubtful page, so checking membership is insufficient.
        cx.update(|window, cx| {
            let doc = view.read(cx).ocr_document().unwrap();
            doc.update(cx, |doc, _| doc.paging = true);
            window.draw(cx).clear(cx);
            let painted = view
                .read(cx)
                .ocr_targets(cx)
                .into_iter()
                .find(|act| act.id().as_ref() == "ocr-low-confidence-page-2")
                .unwrap();
            let delete = crate::history::pages::PageMap::delete(4, &[0]).unwrap();
            doc.update(cx, |doc, cx| {
                doc.paging = false;
                doc.commit_step(delete.clone(), Some(7), cx);
            });
            view.update(cx, |viewer, cx| viewer.ocr_activate(painted, window, cx));
            assert_eq!(view.read(cx).page, 3, "a stale row must not navigate");
            assert!(view.read(cx).ocr_dialog_open());
            doc.update(cx, |doc, cx| doc.commit_step(delete.invert(), Some(7), cx));
        });
        press("enter", cx);
        cx.read(|cx| {
            assert!(!view.read(cx).ocr_dialog_open());
            assert_eq!(
                view.read(cx).page,
                3,
                "Enter on results must activate Close rather than jumping pages"
            );
        });
        open(&view, cx);
        cx.read(|cx| {
            assert!(
                view.read(cx).ocr_targets(cx).contains(&Act::Start),
                "after explicit Close, the next open returns to OCR choices"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_toast_clears_when_ocr_is_undone(cx: &mut gpui::TestAppContext) {
        use crate::history::ledger::Direction;
        use crate::ocr::chooser::Pages;
        use crate::ocr::run::LowConfidencePage;
        use crate::pilot_edit::{NoteDrafts, PilotEdit};
        use crate::store::Store;

        let (dir, view, cx) = editable_tab("ocr-undo-clears-toast", cx);
        let pdf = dir.join("sample.pdf");
        let candidate = dir.join("book-ocr.pdf");
        std::fs::write(&candidate, b"%PDF-1.7 with-ocr\n%%EOF\n").unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let store = Store::open(&dir.join("store")).unwrap();
        let mut edits = PilotEdit::new(pdf, Some(store));
        edits.import(Vec::new(), &revision).unwrap();
        let basis = edits.ocr_basis().unwrap();
        let adopted = edits
            .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
            .unwrap();

        cx.update(|_, cx| {
            let doc = view.read(cx).ocr_document().unwrap();
            doc.update(cx, |doc, cx| {
                doc.edits = Some(edits);
                let run = doc.admit_ocr_for_test(Pages::All { count: 3 });
                doc.ocr_committed(
                    &run,
                    adopted,
                    Outline {
                        read: 3,
                        low_confidence: vec![LowConfidencePage {
                            page: 2,
                            confidence: 45,
                        }],
                        ..Outline::default()
                    },
                    cx,
                );
            });
            assert!(view.read(cx).ocr_toast(|_, _| {}, cx).is_some());

            // Undoing the OCR commit must clear the finished OCR toast and low-confidence pages.
            doc.update(cx, |doc, cx| {
                let mut edits = doc.edits.clone().unwrap();
                assert!(edits.step(Direction::Undo, false).unwrap());
                doc.set_edits("tab-1", edits, cx);
            });
            assert!(
                view.read(cx).ocr_toast(|_, _| {}, cx).is_none(),
                "stale OCR toast must disappear once OCR is undone"
            );
            assert!(doc.read(cx).ocr_low_confidence_pages().is_empty());

            doc.update(cx, |doc, cx| {
                let mut edits = doc.edits.clone().unwrap();
                assert!(edits.step(Direction::Redo, false).unwrap());
                doc.set_edits("tab-1", edits, cx);
            });
            assert_eq!(
                doc.read(cx).ocr_low_confidence_pages(),
                vec![LowConfidencePage {
                    page: 2,
                    confidence: 45,
                }]
            );
            assert!(view.read(cx).ocr_toast(|_, _| {}, cx).is_some());

            doc.update(cx, |doc, cx| {
                let mut edits = doc.edits.clone().unwrap();
                assert!(edits.step(Direction::Undo, false).unwrap());
                doc.set_edits("tab-1", edits.clone(), cx);
                let mut metadata = edits.metadata().clone();
                metadata.opening = Some(crate::history::metadata::Opening(Some(1)));
                assert!(edits.set_metadata(metadata).unwrap());
                assert!(!edits.can_redo());
                doc.set_edits("tab-1", edits, cx);
            });
            assert!(doc.read(cx).ocr_low_confidence_pages().is_empty());
            assert!(view.read(cx).ocr_toast(|_, _| {}, cx).is_none());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_low_confidence_pages_remap_across_page_delete_and_reorder(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::history::pages::PageMap;
        use crate::ocr::chooser::Pages;
        use crate::ocr::run::LowConfidencePage;
        use crate::pilot_edit::Adopted;

        let (dir, view, cx) = editable_tab("ocr-remap-low-conf", cx);
        cx.update(|_, cx| {
            let doc = view.read(cx).ocr_document().unwrap();
            doc.update(cx, |doc, cx| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 4 });
                doc.ocr_committed(
                    &run,
                    Adopted { after: 2 },
                    Outline {
                        read: 4,
                        low_confidence: vec![
                            LowConfidencePage {
                                page: 2,
                                confidence: 48,
                            },
                            LowConfidencePage {
                                page: 4,
                                confidence: 62,
                            },
                        ],
                        ..Outline::default()
                    },
                    cx,
                );

                // Delete page 1 (0-based 0): old pages 2 and 4 shift to 1 and 3.
                doc.commit_moved(PageMap::delete(4, &[0]).unwrap(), cx);
                assert_eq!(
                    doc.ocr_low_confidence_pages(),
                    vec![
                        LowConfidencePage {
                            page: 1,
                            confidence: 48,
                        },
                        LowConfidencePage {
                            page: 3,
                            confidence: 62,
                        },
                    ]
                );

                // Reorder [2, 1, 0] (reverse the 3 remaining pages): 1 -> 3, 3 -> 1.
                doc.commit_moved(PageMap::reorder(&[2, 1, 0]).unwrap(), cx);
                assert_eq!(
                    doc.ocr_low_confidence_pages(),
                    vec![
                        LowConfidencePage {
                            page: 1,
                            confidence: 62,
                        },
                        LowConfidencePage {
                            page: 3,
                            confidence: 48,
                        },
                    ]
                );

                // Delete current page 1 (the 62% page): only the 48% page survives at page 2.
                let before_delete = doc.ocr_low_confidence_pages();
                let delete = PageMap::delete(3, &[0]).unwrap();
                doc.commit_step(delete.clone(), Some(42), cx);
                assert_eq!(
                    doc.ocr_low_confidence_pages(),
                    vec![LowConfidencePage {
                        page: 2,
                        confidence: 48,
                    }]
                );
                let after_delete = doc.ocr_low_confidence_pages();
                doc.commit_step(delete.invert(), Some(42), cx);
                assert_eq!(doc.ocr_low_confidence_pages(), before_delete);
                doc.commit_step(delete, Some(42), cx);
                assert_eq!(doc.ocr_low_confidence_pages(), after_delete);
            });
            let toast = view.read(cx).ocr_toast(|_, _| {}, cx).unwrap();
            assert_eq!(
                toast.description.as_deref(),
                Some("4 pages got text. 1 page may have OCR errors. Not saved yet.")
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_low_confidence_list_keeps_close_first_single_tab_stop_and_scrolls_many_pages(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ocr::chooser::Pages;
        use crate::ocr::run::LowConfidencePage;
        use crate::pilot_edit::Adopted;

        let (dir, view, cx) = editable_tab("ocr-many-low-conf", cx);
        let many: Vec<LowConfidencePage> = (1..=120)
            .map(|page| LowConfidencePage {
                page,
                confidence: 40 + (page % 25) as u8,
            })
            .collect();
        cx.update(|_, cx| {
            let doc = view.read(cx).ocr_document().unwrap();
            doc.update(cx, |doc, cx| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 120 });
                doc.ocr_committed(
                    &run,
                    Adopted { after: 2 },
                    Outline {
                        read: 120,
                        low_confidence: many,
                        ..Outline::default()
                    },
                    cx,
                );
            });
        });

        open(&view, cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Virtualized uniform_list renders only visible rows at top, not page 120 yet.
        assert!(cx.debug_bounds("ocr-low-confidence-page-1").is_some());
        assert!(cx.debug_bounds("ocr-low-confidence-page-120").is_none());

        let selected_act = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                let viewer = view.read(cx);
                let selected = viewer.controls.dialog.as_ref().unwrap().selected;
                viewer.ocr_targets(cx)[selected]
            })
        };

        // Close is first; Tab reaches ExportDocx, enters JumpPage(1) as one stop, and returns to Close.
        assert_eq!(selected_act(cx), Act::Acknowledge);
        press("tab", cx);
        assert_eq!(selected_act(cx), Act::ExportDocx);
        press("tab", cx);
        assert!(matches!(selected_act(cx), Act::JumpPage { page: 1, .. }));
        press("tab", cx);
        assert_eq!(
            selected_act(cx),
            Act::Acknowledge,
            "Tab must leave the 120-page list in one keystroke"
        );

        // Shift-Tab enters the list once and leaves it in one keystroke back to ExportDocx.
        press("shift-tab", cx);
        assert!(matches!(selected_act(cx), Act::JumpPage { page: 1, .. }));
        press("shift-tab", cx);
        assert_eq!(selected_act(cx), Act::ExportDocx);

        // Up from Close wraps to the last item (page 120) and scrolls it into view.
        press("shift-tab", cx);
        assert_eq!(selected_act(cx), Act::Acknowledge);
        press("up", cx);
        assert!(matches!(selected_act(cx), Act::JumpPage { page: 120, .. }));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let clip = cx.debug_bounds("ocr-low-confidence-rows").unwrap();
        let row = cx
            .debug_bounds("ocr-low-confidence-page-120")
            .expect("keyboard navigation must scroll page 120 into the virtualized list");
        assert!(
            row.top() >= clip.top() && row.bottom() <= clip.bottom(),
            "page 120 row must lie within list viewport: {row:?} vs {clip:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
