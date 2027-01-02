//! The OCR dialog (A12, section 11.1 items 2 and 4), matching Stable's `OcrPopup.vue`,
//! `OcrLanguagePicker.vue`, `OcrSettingRow.vue`, and `useOcrPopupPresenter.ts`.
//! It edits the document's OCR settings and shows the document's run; the run itself belongs
//! to the shared document, so closing the dialog, switching tabs or opening another book
//! leaves it going.
use super::{Dialog, Panel, Viewer};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::ui::Press;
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
        self, Badge, BadgeSize, BadgeTone, BadgeVariant, Button, ButtonLook, Checkbox,
        CheckboxSize, DialogButton, IconButton, Kept, ProgressBar, tokens,
    },
    workspace::document::SharedDocument,
};
use evb_ui::Look;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    MouseButton, MouseDownEvent, Role, SharedString, Subscription, Window, div, prelude::*, px,
    relative, svg,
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
    Use(&'static str),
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
    /// A page with missing or uncertain text.
    GoTo(u32),
}

/// Page links per group before the ellipsis.
const LINKS_SHOWN: usize = 12;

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
            Self::GoTo(page) => format!("ocr-page-{page}").into(),
            other => format!("ocr-{other:?}").to_lowercase().into(),
        }
    }
}

struct FooterAction {
    act: Act,
    look: ButtonLook,
    label: String,
    icon: Option<&'static str>,
    enabled: bool,
    leading: bool,
}

impl FooterAction {
    fn new(act: Act, look: ButtonLook, label: String) -> Self {
        Self {
            act,
            look,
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

type DrawnStart = (Vec<&'static str>, u64, usize);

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
    /// Where the keyboard stands, and its place for when that target goes.
    at: (usize, Option<Act>),
    reveal_language: std::cell::Cell<bool>,
    suggestion: Option<session::Request>,
    drawn: std::cell::RefCell<Option<DrawnStart>>,
    language_scroll: gpui::ScrollHandle,
    selected_scroll: gpui::ScrollHandle,
    _changes: Vec<Subscription>,
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

fn custom_range_invalid(settings: &Choice, custom: &str, total: u32) -> bool {
    settings.page_range == PageRange::Custom && chooser::custom_pages(custom, total).is_none()
}

impl Viewer {
    fn ocr_document(&self) -> Option<Entity<SharedDocument>> {
        self.shared().cloned()
    }

    fn language_request(
        &self,
        doc: &mut SharedDocument,
        cx: &mut Context<SharedDocument>,
    ) -> Option<session::Request> {
        let view = self
            .document
            .as_ref()
            .filter(|v| v.path == doc.view_path())?;
        let sample = doc
            .ocr
            .settings
            .pages(self.page as u32, view.pages.len() as u32)
            .and_then(|p| p.sample());
        doc.suggest_ocr(view.revision.clone(), sample, cx)
    }

    fn refresh_language_request(&mut self, cx: &mut Context<Self>) {
        if let Some(doc) = self.ocr_document() {
            let request = doc.update(cx, |doc, cx| self.language_request(doc, cx));
            if let Some(dialog) = self.ocr_dialog_mut() {
                dialog.suggestion = request;
            }
            cx.notify();
        }
    }

    /// A12: opens the dialog on the document's settings and run.
    pub(crate) fn open_ocr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_ocr_panel(true, window, cx);
    }

    /// Opens the dialog from a run's notice so its finished outcome stays visible.
    pub(crate) fn open_ocr_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_ocr_panel(false, window, cx);
    }

    fn open_ocr_panel(&mut self, reset_clean: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.ocr_document() else {
            return;
        };
        let (settings, cached_states, suggestion) = document.update(cx, |doc, cx| {
            // The notice told a clean result already: the choices for the next run come first.
            if reset_clean
                && let Status::Finished(
                    outcome @ (Outcome::Applied { .. } | Outcome::NothingToDo { .. }),
                ) = &doc.ocr.status
                && !session::outcome(outcome, &cx.global::<Settings>().active.strings, false).1
            {
                doc.ocr.status = Status::Idle;
                doc.ocr.unseen = false;
            }
            doc.ocr.offer_languages(cx);
            let request = self.language_request(doc, cx);
            (
                doc.ocr.settings.clone(),
                doc.ocr.cached_states.clone(),
                request,
            )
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
                if let Some(dialog) = viewer.ocr_dialog_mut() {
                    dialog.at = Default::default();
                }
                cx.notify();
            }),
            cx.observe(&custom, |viewer, field, cx| {
                let text = field.read(cx).text().to_owned();
                if let Some(document) = viewer.ocr_document() {
                    document.update(cx, |document, cx| {
                        if !document.ocr.active() && document.ocr.settings.custom != text {
                            document.ocr.settings.custom = text;
                            document.ocr.revised();
                            cx.notify();
                        }
                    });
                }
            }),
            cx.observe(&document, |viewer, _, cx| {
                viewer.refresh_ocr_states(cx);
                if viewer.pane_visible
                    && viewer.ocr_document().is_some_and(|d| {
                        let o = &d.read(cx).ocr;
                        o.origin == session::Origin::Default
                            && (o.sample.is_none() || o.pending.strong_count() > 0)
                    })
                {
                    viewer.refresh_language_request(cx);
                }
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
                at: Default::default(),
                reveal_language: Default::default(),
                suggestion,
                drawn: Default::default(),
                language_scroll: Default::default(),
                selected_scroll: Default::default(),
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

    pub(in crate::viewport) fn drop_ocr_probe(&mut self) {
        if let Some(dialog) = self.ocr_dialog_mut() {
            dialog.suggestion = None;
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
                        strings.text("print.scopeCurrent"),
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
        let links = |outcome: &Outcome| {
            session
                .pages_to_review(outcome)
                .into_iter()
                .flat_map(|pages| pages.into_iter().take(LINKS_SHOWN).map(Act::GoTo))
        };
        match (&session.status, dialog.page) {
            (Status::Running(_), _) => {
                // The first one is what Enter does in a window that was only opened to look.
                targets.push(Act::Hide);
                if session.stoppable() {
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
                let (_, warn, _) = session::outcome(outcome, strings, false);
                if warn {
                    targets.push(Act::CopyLogs);
                }
                targets.push(Act::Acknowledge);
                targets.extend(links(outcome));
                if !self.exporting() {
                    targets.push(Act::ExportDocx);
                }
            }
            (_, Page::Main) => {
                if let Status::Finished(outcome) = &session.status {
                    let (_, warn, _) = session::outcome(outcome, strings, false);
                    if warn {
                        targets.push(Act::CopyLogs);
                        targets.extend(links(outcome));
                    }
                }
                targets.push(Act::PageRange);
                if form.page_range == PageRange::Custom {
                    targets.push(Act::CustomRange);
                }
                targets.push(Act::Languages);
                if let session::Origin::Proposal(code) = session.origin {
                    targets.push(Act::Use(code));
                }
                targets.extend([Act::Policy, Act::Options]);
                targets.push(Act::Close);
                let valid = (1..=registry::MAX_LANGUAGES_PER_PAGE).contains(&form.languages.len())
                    && !custom_range_invalid(form, dialog.custom.read(cx).text(), total);
                if dialog.states.current().is_some() && valid && !document.saving {
                    targets.push(Act::Start);
                }
            }
            (_, Page::Languages) => {
                targets.push(Act::Search);
                if states.is_some() {
                    let query = dialog.search.read(cx).settled().to_owned();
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
                    let before = document.ocr.settings.clone();
                    change(&mut document.ocr.settings);
                    if document.ocr.settings.languages != before.languages {
                        document.ocr.manual();
                    }
                    if document.ocr.settings.page_range != before.page_range {
                        document.ocr.revised();
                    }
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
        if page == Page::Languages
            && let Some(document) = self.ocr_document()
        {
            document.update(cx, |doc, cx| {
                doc.ocr.stop_suggesting();
                if doc.ocr.origin == session::Origin::Default {
                    doc.ocr.manual();
                }
                cx.notify();
            });
        }
        let Some(dialog) = self.ocr_dialog_mut() else {
            return;
        };
        dialog.page = page;
        dialog.announce_result = false;
        dialog.keyboard_nav = false;
        dialog.at = Default::default();
        dialog.edited.clear();
        dialog.language_scroll = Default::default();
        dialog.selected_scroll = Default::default();
        dialog.draft = (page != Page::Main).then_some(settings);
        let search = dialog.search.clone();
        search.update(cx, |field, cx| {
            field.clear_text(cx);
        });
        self.sync_ocr_choices(cx);
        if let Some(dialog) = &mut self.controls.dialog {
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
        if let Some(dialog) = self.ocr_dialog_mut() {
            dialog.at = (0, Some(opener));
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
            Act::GoTo(page) => {
                let Some(document) = self.ocr_document() else {
                    return;
                };
                let (key, status) = {
                    let document = document.read(cx);
                    (document.key, document.ocr.status.clone())
                };
                self.dismiss(window, cx);
                // The notice comes back with the way to the other pages.
                document.update(cx, |document, cx| {
                    document.ocr.status = status;
                    document.ocr.unseen = true;
                    cx.notify();
                });
                self.follow_page_reference(key, page as usize, cx);
            }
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
                if let Some(dialog) = self.ocr_dialog() {
                    if window.last_input_was_keyboard() {
                        dialog.language_scroll.scroll_to_item(0);
                    }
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
            Act::Use(code) => {
                if let Some(doc) = self.ocr_document() {
                    doc.update(cx, |doc, cx| {
                        if doc.ocr.origin == session::Origin::Proposal(code) {
                            doc.ocr.settings.languages = vec![code];
                            doc.ocr.origin = session::Origin::Accepted;
                            cx.notify();
                        }
                    });
                }
            }
            Act::Start => {
                let Some(doc) = self.ocr_document() else {
                    return;
                };
                let Some(dialog) = self.ocr_dialog() else {
                    return;
                };
                let ocr = &doc.read(cx).ocr;
                if *dialog.drawn.borrow() != dialog.start_state(&ocr.settings)
                    || dialog.states.current().is_none()
                {
                    cx.notify();
                    return;
                }
                self.start_ocr(window, cx)
            }
            Act::Stop => {
                if let Some(document) = self.ocr_document() {
                    document.update(cx, |document, cx| document.stop_ocr(cx));
                }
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
                document.ocr.status = Status::Idle;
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
        let ocr = &document.read(cx).ocr;
        if ocr.settings.page_range == PageRange::Custom
            && custom != ocr.settings.custom
            && matches!(
                ocr.origin,
                session::Origin::Suggested(_) | session::Origin::Proposal(_)
            )
        {
            document.update(cx, |doc, cx| {
                doc.ocr.settings.custom = custom;
                doc.ocr.revised();
                cx.notify();
            });
            return;
        }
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
            dialog.at = Default::default();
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
        let at = dialog.target(&targets);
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
                let mut next = step(focused.unwrap_or(at));
                // The arrows walk the rows; only Tab enters a text field.
                while key != "tab" && field_of(targets[next]).is_some() {
                    next = step(next);
                }
                if let Panel::Ocr(ocr) = &mut state.panel {
                    ocr.at = (next, Some(targets[next]));
                    ocr.keyboard_nav = true;
                    if page == Page::Languages {
                        // Body order: search, selected languages, available languages.
                        match targets[next] {
                            Act::Search => ocr.language_scroll.scroll_to_item(0),
                            Act::Promote(_) | Act::Remove(_) => {
                                ocr.language_scroll.scroll_to_item(1)
                            }
                            Act::Toggle(_) => ocr.language_scroll.scroll_to_item(2),
                            _ => {}
                        }
                        ocr.reveal_language.set(true);
                    }
                }
                window.focus(&field_of(targets[next]).unwrap_or(state.focus.clone()), cx);
                cx.notify();
            }
            "left" | "right" if !in_field => {
                if let Panel::Ocr(ocr) = &mut state.panel {
                    ocr.keyboard_nav = true;
                }
                if let Some(&act) = targets.get(at)
                    && CHOICES.contains(&act)
                {
                    self.ocr_step(act, if key == "left" { -1 } else { 1 }, window, cx);
                }
            }
            "space" | "enter" if !in_field && !event.is_held => {
                if let Some(&act) = targets.get(at) {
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
        let Some(draft) = &dialog.draft else {
            return;
        };
        let first = self
            .ocr_targets(cx)
            .into_iter()
            .find(|act| matches!(act, Act::Toggle(code) if !draft.languages.contains(code)));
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
    #[expect(clippy::disallowed_methods, reason = "to move: state")]
    fn ocr_setting_row(
        &self,
        ocr: &OcrDialog,
        act: Act,
        label: String,
        help: Option<String>,
        selected: bool,
        theme: Theme,
        scale: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let pad = |v: f32| px(v * scale);
        let Some((_, select)) = ocr.choices.iter().find(|(choice, _)| *choice == act) else {
            return div().into_any_element();
        };
        let select = ui::select(select, act.id(), label.clone(), cx)
            .borderless()
            .active(selected);
        let select = match &help {
            Some(help) => select.aria_description(help.clone()),
            None => select,
        };
        div()
            .id(SharedString::from(format!("ocr-setting-{}", act.id())))
            .debug_selector(|| format!("ocr-setting-{}", act.id()))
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
                    .mx(-pad(tokens::SPACE_3XL))
                    .px(pad(tokens::SPACE_3XL))
                    .hover(move |s| s.bg(theme.raised.hover))
                    .when(selected, |s| {
                        s.shadow(ui::state::focus_ring(theme, scale, None))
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
                    .child(div().max_w(relative(0.69)).min_w_0().child(select)),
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
        description: Option<String>,
        selected: bool,
        theme: Theme,
        scale: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let pad = |v: f32| px(v * scale);
        let muted_summary = act == Act::Options;
        let (size, color) = if muted_summary {
            (tokens::TEXT_SIZE_BODY_SM * scale, theme.muted)
        } else {
            (tokens::TEXT_SIZE_BODY * scale, theme.strong)
        };
        let aria = SharedString::from(format!("{label} {summary}"));
        let entity = cx.entity();
        div()
            .id(act.id())
            .debug_selector(|| act.id().to_string())
            .role(Role::Button)
            .aria_label(aria)
            .when_some(description, |row, text| row.aria_description(text))
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(pad(tokens::SPACE_6XL))
            // Stable `--app-compact-list-row-height: 56px` is unscaled px across UI scales.
            .min_h(px(tokens::COMPACT_LIST_ROW_HEIGHT))
            .mx(-pad(tokens::SPACE_3XL))
            .px(pad(tokens::SPACE_3XL))
            .py(pad(tokens::SPACE_3XL))
            .border_t_1()
            .border_color(theme.border)
            .control_states(theme.raised, false)
            .when(selected, |s| {
                s.aria_active_descendant()
                    .shadow(ui::state::focus_ring(theme, scale, None))
            })
            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                window.prevent_default()
            })
            .on_click(move |_: &ClickEvent, window, cx| {
                entity.update(cx, |viewer, cx| viewer.ocr_activate(act, window, cx));
            })
            .child(
                div()
                    .debug_selector(|| format!("{}-label", act.id()))
                    .min_w_0()
                    .text_size(pad(tokens::TEXT_SIZE_BODY))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.strong)
                    .whitespace_normal()
                    .child(label),
            )
            .child(
                div()
                    .debug_selector(|| format!("{}-summary", act.id()))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(pad(tokens::SPACE_9XL))
                    .min_w_0()
                    .max_w(relative(0.69))
                    .when(!muted_summary, |row| {
                        row.min_h(px(2. * size * tokens::LINE_HEIGHT_TEXT))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(size))
                            .text_color(color)
                            .whitespace_normal()
                            .when(!muted_summary, |s| {
                                s.line_height(relative(tokens::LINE_HEIGHT_TEXT))
                            })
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
            .states(theme.raised)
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Panel::Ocr(ocr) = &dialog.panel else {
            return div().into_any_element();
        };
        let Some(document) = self.shared() else {
            return div().into_any_element();
        };
        let status = document.read(cx).ocr.status.clone();
        let phase = ui::motion::phase("ocr-phase", status.phase(), status, window, cx);
        let document = document.read(cx);
        let active = &cx.global::<Settings>().active;
        let strings = active.strings.clone();
        let scale = Look::of(cx).scale(window);
        let pad = |v: f32| px(v * scale);
        let theme = Theme::new(active.dark);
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
            .then(|| targets.get(ocr.target(&targets)).copied())
            .flatten();

        let links = |outcome: &Outcome| {
            let [missing, doubtful] = session.pages_to_review(outcome);
            let label =
                (!doubtful.is_empty()).then(|| Outcome::doubtful_label(doubtful.len(), &strings));
            [(missing, None), (doubtful, label)]
                .into_iter()
                .filter(|(pages, _)| !pages.is_empty())
                .map(|(pages, label)| {
                    let more = pages.len() > LINKS_SHOWN;
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(pad(tokens::SPACE_XS))
                        .items_center()
                        .justify_center()
                        .w_full()
                        .text_size(pad(tokens::TEXT_SIZE_KICKER))
                        .text_color(theme.text)
                        .children(label)
                        .children(pages.into_iter().take(LINKS_SHOWN).map(|page| {
                            let act = Act::GoTo(page);
                            let number = strings.format_uint(u64::from(page));
                            ui::Button::outline(act.id(), number.clone(), theme, scale)
                                .small()
                                .navigates()
                                .hosted(active_target == Some(act))
                                .aria_label(session::fill(
                                    strings.text("documentSourceSidebar.goToPage"),
                                    &[("page", number)],
                                ))
                                .on_click(cx.listener(move |viewer, _, window, cx| {
                                    viewer.ocr_activate(act, window, cx)
                                }))
                        }))
                        .when(more, |line| line.child("…"))
                })
                .collect::<Vec<_>>()
        };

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
                let (line, percent) = phase.as_ref().map_or_else(
                    || (t("ocr.recognizing"), None),
                    |status| session::progress(status, &strings),
                );
                let lasts = phase.as_ref().map(Status::phase) == Some(session.status.phase());
                let left = match &phase {
                    Some(Status::Running(Phase::Processing { .. })) => session.time_left(),
                    _ => None,
                };
                // Beside the panel's label, which a screen reader hears.
                let left = left.map(|left| {
                    let time = crate::jobs::eta::phrase(left, &strings);
                    div()
                        .id("ocr-time-left")
                        .child(crate::ui::motion::Countdown)
                        .debug_selector(|| "ocr-time-left".into())
                        .child(format!("\u{a0}· {time}"))
                });
                let progress_caption = div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .text_size(pad(tokens::TEXT_SIZE_KICKER))
                    .text_color(theme.muted)
                    .text_center()
                    .whitespace_normal()
                    .child(line.clone())
                    .children(left);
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
                    ButtonLook::Quiet,
                    t("common.hide"),
                ));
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
                    FooterAction::new(Act::Stop, ButtonLook::Quiet, t("scanCleanup.stop"))
                        .icon("ph:x")
                        // The last short phases do not fade it out before the end.
                        .enabled(session.stoppable() || !lasts),
                );
            }
            (
                Status::Finished(outcome @ (Outcome::Applied { .. } | Outcome::NothingToDo { .. })),
                _,
            ) => {
                show_document_subtitle = true;
                let (headline, warn, lines) =
                    session.outcome(outcome, &strings, document.unsaved());
                let voice = match (ocr.announce_result, warn) {
                    (false, _) => Voice::Quiet,
                    (true, false) => Voice::Status,
                    (true, true) => Voice::Alert,
                };
                let result_text = div()
                    .id("ocr-result")
                    .message(voice, headline.clone())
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
                if warn && !lines.is_empty() {
                    let details = lines.join("\n");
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
                                    .pr(px(ui::Scrollbar::width()))
                                    .text_size(pad(tokens::TEXT_SIZE_KICKER))
                                    .line_height(relative(tokens::LINE_HEIGHT_BODY))
                                    .text_color(theme.text)
                                    .whitespace_normal()
                                    .child(details)
                                    .map(ui::scroll_y),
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
                } else if !lines.is_empty() {
                    panel = panel.child(
                        div()
                            .text_size(pad(tokens::TEXT_SIZE_KICKER))
                            .text_color(theme.muted)
                            .text_center()
                            .whitespace_normal()
                            .child(lines.join("\n")),
                    );
                }
                body = body.child(panel.children(links(outcome)));
                footer_buttons.push(FooterAction::new(
                    Act::Acknowledge,
                    ButtonLook::Quiet,
                    t("common.close"),
                ));
                footer_buttons.push(
                    FooterAction::new(
                        Act::ExportDocx,
                        ButtonLook::Primary,
                        t("toolbar.exportDocx"),
                    )
                    .icon("ph:file-text")
                    .enabled(!self.exporting()),
                );
            }
            (_, Page::Main) => {
                show_document_subtitle = true;
                // Failure or refusal alert block above settings, matching `OcrPopup.vue`.
                let error_block: Option<(String, bool, bool)> = match &session.status {
                    Status::Finished(outcome) => {
                        let (headline, warn, lines) =
                            session.outcome(outcome, &strings, document.unsaved());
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

                if let Status::Finished(outcome) = &session.status {
                    body = body.children(links(outcome));
                }
                body = body.child(self.ocr_setting_row(
                    ocr,
                    Act::PageRange,
                    t("sidebar.pages"),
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
                    session.summary(&strings),
                    session.description(&strings),
                    active_target == Some(Act::Languages),
                    theme,
                    scale,
                    cx,
                ));

                if let session::Origin::Proposal(code) = session.origin {
                    let act = Act::Use(code);
                    let language = [("language", chooser::name(code, &strings))];
                    let label =
                        session::fill(strings.text("ocr.languagePicker.useLanguage"), &language);
                    body = body.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(pad(tokens::SPACE_3XL))
                            .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
                            .text_color(theme.muted)
                            .child(div().min_w_0().whitespace_normal().child(session::fill(
                                strings.text("ocr.languagePicker.looksLike"),
                                &language,
                            )))
                            .child(
                                Button::quiet(act.id(), label, theme, scale)
                                    .small()
                                    .hosted(active_target == Some(act))
                                    .on_click(cx.listener(move |v, _: &ClickEvent, w, cx| {
                                        v.ocr_activate(act, w, cx)
                                    })),
                            ),
                    );
                }
                ocr.drawn.replace(ocr.start_state(form));
                let (_, policy_help) = form.policy.label();
                body = body.child(self.ocr_setting_row(
                    ocr,
                    Act::Policy,
                    t("ocr.supersession.label"),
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
                    None,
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
                        "{packs} ({})",
                        strings.format_bytes(form.download_bytes(&state)),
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
                    "ocr.start"
                };
                footer_buttons.push(FooterAction::new(
                    Act::Close,
                    ButtonLook::Quiet,
                    t("common.cancel"),
                ));
                footer_buttons.push(
                    FooterAction::new(Act::Start, ButtonLook::Primary, t(start_key))
                        .enabled(targets.contains(&Act::Start)),
                );
            }
            (_, Page::Languages) => {
                let query = ocr.search.read(cx).settled().to_owned();
                if let Some(note) = session.description(&strings)
                    && form.languages == session.settings.languages
                {
                    body = body.child(
                        div()
                            .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
                            .text_color(theme.muted)
                            .whitespace_normal()
                            .child(note),
                    );
                }
                body =
                    body.gap(pad(tokens::SPACE_SM))
                        .child(div().py(pad(tokens::SPACE_SM)).child(ui::search_field(
                            &ocr.search_frame,
                            "ocr-language-search",
                            t("ocr.languagePicker.searchPlaceholder"),
                            t("search.clearSearchLabel"),
                            cx,
                        )));

                {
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
                    let at_limit = form.languages.len() >= registry::MAX_LANGUAGES_PER_PAGE;
                    let selected_section = div()
                        .id("ocr-selected-languages")
                        .role(Role::Group)
                        .flex()
                        .flex_col()
                        .min_h(pad(tokens::CONTROL_HEIGHT_MD * 2.))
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
                                        .id("ocr-language-limit")
                                        .min_w_0()
                                        .when(!at_limit, |el| el.invisible())
                                        .when(at_limit, |el| {
                                            el.message(
                                                Voice::Status,
                                                t("ocr.languagePicker.atLimit"),
                                            )
                                        })
                                        .whitespace_normal()
                                        .child(t("ocr.languagePicker.atLimit")),
                                )
                                .child(
                                    div()
                                        .font_family(tokens::FONT_MONO[0])
                                        .flex_none()
                                        .child(selected_count_text),
                                ),
                        );

                    let reveal = ocr.reveal_language.replace(false);
                    if reveal
                        && let Some(Act::Promote(code) | Act::Remove(code)) = active_target
                        && let Some(index) = form.languages.iter().position(|c| *c == code)
                    {
                        ocr.selected_scroll.scroll_to_item(index);
                    }
                    let mut slots = ui::focus_ring_column("ocr-selected-slots", scale)
                        .h(pad(
                            tokens::CONTROL_HEIGHT_MD * registry::MAX_LANGUAGES_PER_PAGE as f32
                        ))
                        .pb_0()
                        .min_h(pad(tokens::CONTROL_HEIGHT_MD));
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
                                Button::quiet(
                                    promote_act.id(),
                                    t("ocr.languagePicker.makePrimary"),
                                    theme,
                                    scale,
                                )
                                .small()
                                .aria_label(promote_aria)
                                .hosted(promote_selected)
                                .on_click(cx.listener(
                                    move |viewer, _: &ClickEvent, window, cx| {
                                        viewer.ocr_activate(promote_act, window, cx)
                                    },
                                )),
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
                                    .states(theme.row)
                                    .hover_fg(theme.strong)
                                    .on_remove(move |_, window, cx| {
                                        entity.update(cx, |viewer, cx| {
                                            viewer.ocr_activate(remove_act, window, cx)
                                        });
                                    }),
                            );
                        }
                        slots = slots.child(row.flex_none());
                    }
                    body = body.child(
                        selected_section.child(ui::scroll_area(slots, &ocr.selected_scroll)),
                    );

                    // Bounded scrollable available list with real Checkboxes and muted codes.
                    let mut available = ui::focus_ring_column("ocr-language-available", scale)
                        .debug_selector(|| "ocr-language-available".into())
                        .h(pad(tokens::OCR_LANGUAGE_LIST_HEIGHT + tokens::SPACE_19XL))
                        .min_h(pad(tokens::CONTROL_HEIGHT_MD * 2.));
                    let mut child_index = 0;
                    let mut any = false;
                    for (group, heading_key) in [
                        (Group::Installed, "ocr.languagePicker.groups.installed"),
                        (Group::Missing, "ocr.languageModelState.missing"),
                    ] {
                        let members: Vec<_> =
                            all.iter().filter(|item| item.group == group).collect();
                        if states.is_none() || members.is_empty() {
                            continue;
                        }
                        any = true;
                        {
                            child_index += 1;
                            available = available.child(
                                div()
                                    .flex_none()
                                    .pt(pad(tokens::SPACE_SM))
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
                            let checkbox =
                                Checkbox::new(toggle_act.id(), form.languages.contains(&code))
                                    .label(item.label.clone())
                                    .size(CheckboxSize::Md)
                                    .press(Press::when(!item.disabled, move |_, window, cx| {
                                        entity.update(cx, |viewer, cx| {
                                            viewer.ocr_activate(toggle_act, window, cx)
                                        });
                                    }));
                            #[expect(clippy::disallowed_methods, reason = "to move: state")]
                            let child = div()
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
                                    row.hover(move |s| s.bg(theme.raised.hover))
                                })
                                .when(row_selected, |row| {
                                    row.aria_active_descendant()
                                        .shadow(ui::state::focus_ring(theme, scale, None))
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
                                );
                            available = available.child(child);
                        }
                    }
                    if !any && (states.is_some() || ocr.states.waiting_shown()) {
                        available = available.child(
                            div()
                                .py(pad(tokens::SPACE_9XL))
                                .text_center()
                                .text_size(pad(tokens::TEXT_SIZE_META))
                                .text_color(theme.muted)
                                .child(t(if states.is_none() {
                                    "ocr.languagePicker.inventoryLoading"
                                } else {
                                    "ocr.languagePicker.noResults"
                                })),
                        );
                    }
                    if states.is_some() && form.languages.len() > 1 {
                        available = available.child(
                            div()
                                .py(pad(tokens::SPACE_9XL))
                                .text_size(pad(tokens::TEXT_SIZE_META))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(t("ocr.languagePicker.multiLanguageNote")),
                        );
                    }
                    body = body.child(ui::scroll_area(available, &dialog.scroll));
                    footer_buttons.push(
                        FooterAction::new(Act::EditorCancel, ButtonLook::Quiet, t("common.cancel"))
                            .leading(),
                    );
                    footer_buttons.push(
                        FooterAction::new(Act::EditorDone, ButtonLook::Primary, t("ocr.done"))
                            .enabled(states.is_some()),
                    );
                }
            }
            (_, Page::Options) => {
                for (act, label_key, (_, help_key)) in [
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
                        Some(t(help_key)),
                        active_target == Some(act),
                        theme,
                        scale,
                        cx,
                    ));
                }
                footer_buttons.push(
                    FooterAction::new(Act::Defaults, ButtonLook::Quiet, t("ocr.useDefaults"))
                        .leading(),
                );
                footer_buttons.push(FooterAction::new(
                    Act::EditorDone,
                    ButtonLook::Primary,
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
        let languages = ocr.page == Page::Languages && editor_open;
        if languages {
            body = body
                .flex_auto()
                .px(pad(tokens::SPACE_12XL))
                .map(|body| ui::scroll_area(body, &ocr.language_scroll));
        }
        let mut modal = ui::Dialog::new(&dialog.focus, title)
            .when(languages, ui::Dialog::flush_body)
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
            let press = Press::task(action.enabled, move |window, cx| {
                entity.update(cx, |viewer, cx| viewer.ocr_activate(act, window, cx))
            });
            let mut button = DialogButton::with(action.look, action.label, press).icon(action.icon);
            if action.leading {
                button = button.leading();
            }
            if act == Act::Stop {
                button = button.stops();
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
        open: impl Fn(bool, &mut Window, &mut App) + Clone + 'static,
        cx: &App,
    ) -> Option<ui::ToastItem> {
        use ui::{ToastAction, ToastItem, ToastLifetime, ToastTone};
        if self.ocr_dialog_open() {
            return None;
        }
        let document = self.shared()?;
        let id = format!("ocr-{}", document.entity_id());
        let doc = document.read(cx);
        let session = &doc.ocr;
        let strings = &cx.global::<Settings>().active.strings;
        let save = open.clone();
        let details = ToastAction::new(
            "ocr-status-open",
            text(cx, "activity.details"),
            move |w, cx| open(false, w, cx),
        );
        match &session.status {
            Status::Running(_) | Status::Applying => {
                let (line, left) = match &session.status {
                    Status::Running(Phase::Processing { done, total }) => {
                        let count = session::fill(
                            strings.text("ocr.pageCount"),
                            &[
                                ("completed", strings.format_uint(u64::from(*done))),
                                ("total", strings.format_uint(u64::from(*total))),
                            ],
                        );
                        let left = session.time_left();
                        (crate::jobs::eta::with_time(count, left, strings), left)
                    }
                    status => (session::progress(status, strings).0, None),
                };
                let title = text(cx, "ocr.recognizing");
                let mut toast = ToastItem::new(id, ToastTone::Info, title)
                    .lifetime(ToastLifetime::Persistent)
                    .dismissible(false)
                    .action(details);
                if let Some((_, intent)) = &doc.ocr_save {
                    let name = intent
                        .chosen()
                        .and_then(|p| p.file_name())
                        .map_or_else(|| doc.name(), |n| n.to_string_lossy().into_owned());
                    toast = toast.description(
                        text(cx, "ocr.willSave")
                            .replace("{name}", &format!("\u{2068}{name}\u{2069}")),
                    );
                }
                toast.countdown = left.is_some();
                toast.spinning = true;
                toast.phase = Some((session.status.phase(), line.into()));
                if session.stoppable() {
                    let document = document.downgrade();
                    toast = toast.action(
                        ToastAction::new(
                            "ocr-status-cancel",
                            text(cx, "scanCleanup.stop"),
                            move |_, cx| {
                                let _ = document.update(cx, |document, cx| document.stop_ocr(cx));
                            },
                        )
                        .stops(),
                    );
                }
                Some(toast)
            }
            Status::Finished(outcome)
                if session.unseen
                    && doc.ocr_save.is_none()
                    && !self.editor.picking()
                    && !doc.saving
                    && (*outcome != Outcome::Cancelled || session.saved) =>
            {
                let unsaved = doc.unsaved();
                let (mut title, warn, mut lines) = session.outcome(outcome, strings, unsaved);
                let [missing, doubtful] = session.pages_to_review(outcome);
                let has_links = !missing.is_empty() || !doubtful.is_empty();
                let doubtful: Vec<_> = doubtful.into_iter().collect();
                if !doubtful.is_empty() && !warn {
                    let (pages, _) = crate::page_range::listed(&doubtful, LINKS_SHOWN, strings);
                    lines.insert(
                        0,
                        format!(
                            "{} {pages}",
                            Outcome::doubtful_label(doubtful.len(), strings)
                        ),
                    );
                }
                if session.saved && !unsaved {
                    if matches!(outcome, Outcome::Applied { .. }) {
                        if let Some(first) = lines.first_mut() {
                            first.push_str(&format!(" · {title}"));
                        } else {
                            lines.push(title);
                        }
                    }
                    title = match outcome {
                        Outcome::Applied { .. } | Outcome::NothingToDo { .. } => {
                            text(cx, "localPdf.savedCopy")
                                .replace("{name}", &format!("\u{2068}{}\u{2069}", doc.name()))
                        }
                        _ => text(cx, "ocr.savedWithoutText"),
                    };
                }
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
                        item
                    }
                };
                if unsaved {
                    toast = toast.action(ToastAction::new(
                        "ocr-save",
                        text(cx, "toolbar.save"),
                        move |w, cx| save(true, w, cx),
                    ));
                }
                if has_links {
                    // It is the way to these pages until the reader closes it.
                    toast = toast.lifetime(ToastLifetime::Persistent);
                }
                if warn || has_links {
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
    /// Where the keyboard stands in `targets`.
    fn target(&self, targets: &[Act]) -> usize {
        let (place, act) = self.at;
        let found = targets.iter().position(|target| Some(*target) == act);
        found.unwrap_or(place.min(targets.len().saturating_sub(1)))
    }

    fn start_state(&self, settings: &Choice) -> Option<DrawnStart> {
        let states = self.states.shown()?;
        let state = |code: &'static str| states.get(code).copied().unwrap_or(State::Missing);
        Some((
            settings.languages.clone(),
            settings.download_bytes(&state),
            settings.download_count(&state),
        ))
    }

    pub(super) fn focus(&self, cx: &App) -> Option<FocusHandle> {
        (self.page == Page::Languages).then(|| self.search.focus_handle(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::pages::PageMap;
    use crate::ocr::run::Outline;
    use crate::shell::settings::PreferenceEdit;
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
    fn opening_languages_in_either_pane_blocks_a_late_suggestion(cx: &mut gpui::TestAppContext) {
        let (pair, cx) = linked(cx, "ocr-language-touch");
        let (a, b, shared, dir) = cx.update(|_, cx| {
            let pair = pair.read(cx);
            (
                pair.a.clone(),
                pair.b.clone(),
                pair.shared.clone(),
                pair.dir.clone(),
            )
        });
        cx.update(|window, cx| {
            a.update(cx, |v, cx| v.open_ocr(window, cx));
            b.update(cx, |v, cx| v.open_ocr(window, cx));
            let request = shared.read(cx).ocr.pending.clone();
            assert!(request.strong_count() > 0);
            b.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::Languages, window, cx)
            });
            shared.update(cx, |doc, _| {
                doc.ocr
                    .accept(&request, &serde_json::json!({"Suggested":"deu"}))
            });
            assert_eq!(shared.read(cx).ocr.settings.languages, ["eng"]);
            b.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::EditorCancel, window, cx)
            });
            assert_eq!(shared.read(cx).ocr.settings.languages, ["eng"]);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    fn suggest_german(doc: &mut SharedDocument) {
        let report = serde_json::json!({"Suggested":"deu"});
        doc.ocr.accept(&doc.ocr.pending.clone(), &report);
    }

    #[gpui::test]
    fn a_proposal_preserves_multiple_languages(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-many", cx);
        cx.update(|_, cx| {
            Settings::set_preference(PreferenceEdit::OcrLanguages(vec!["rus", "eng"]), cx)
        });
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_ocr(window, cx));
            let shared = view.read(cx).ocr_document().unwrap();
            shared.update(cx, |doc, _| suggest_german(doc));
            assert_eq!(shared.read(cx).ocr.settings.languages, ["rus", "eng"]);
            assert!(view.read(cx).ocr_targets(cx).contains(&Act::Use("deu")));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_new_range_retracts_the_previous_suggestion(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-range", cx);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_ocr(window, cx));
            let shared = view.read(cx).ocr_document().unwrap();
            shared.update(cx, |doc, _| suggest_german(doc));
            assert_eq!(shared.read(cx).ocr.settings.languages, ["deu"]);
            view.update(cx, |v, cx| {
                v.edit_ocr(cx, |s| {
                    s.custom = "1-2".into();
                    s.page_range = PageRange::Custom;
                })
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let shared = view.read(cx).ocr_document().unwrap();
            assert_eq!(shared.read(cx).ocr.settings.languages, ["eng"]);
            assert_eq!(shared.read(cx).ocr.sample, Some([1, 2]));
            assert!(shared.read(cx).ocr.pending.upgrade().is_none());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_changed_language_needs_another_start_click(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-frame", cx);
        cx.executor().allow_parking();
        open(&view, cx);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_language_request(cx));
            window.draw(cx).clear(cx);
            let shared = view.read(cx).ocr_document().unwrap();
            shared.update(cx, |doc, _| suggest_german(doc));
            crate::ocr::run::HOLD_UNTIL_CANCELLED.set(true);
            view.update(cx, |v, cx| v.ocr_activate(Act::Start, window, cx));
            assert!(view.read(cx).ocr_dialog_open() && !shared.read(cx).ocr.active());
            window.draw(cx).clear(cx);
            view.update(cx, |v, cx| v.ocr_activate(Act::Start, window, cx));
            assert!(shared.read(cx).ocr.active());
            shared.update(cx, |doc, cx| doc.cancel_ocr(cx));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_hidden_or_closed_dialog_cannot_receive_a_scan_question(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("scan-question", cx);
        cx.executor().allow_parking();
        for close in [true, false] {
            cx.update(|window, cx| {
                view.update(cx, |v, cx| v.open_ocr(window, cx));
                let shared = view.read(cx).ocr_document().unwrap();
                let request = shared.read(cx).ocr.pending.clone();
                assert!(request.strong_count() > 0);
                view.update(cx, |v, cx| {
                    if close {
                        v.ocr_activate(Act::Close, window, cx);
                    } else {
                        v.set_pane_visible(true);
                        v.set_pane_visible(false);
                    }
                });
                shared.update(cx, |doc, _| {
                    doc.ocr.accept(&request, &serde_json::json!({"Scan":"deu"}))
                });
                assert_eq!(shared.read(cx).ocr.settings.languages, ["eng"]);
                assert_eq!(request.strong_count(), 0);
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Tab goes down the window; a language question that comes up moves nobody.
    #[gpui::test]
    fn the_proposed_language_follows_the_languages_row(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-proposal-order", cx);
        cx.executor().allow_parking();
        open(&view, cx);
        let at = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| view.read(cx).ocr_dialog().unwrap().at.1)
        };
        press("down", cx);
        press("down", cx);
        assert_eq!(at(cx), Some(Act::Policy));
        cx.update(|_, cx| scan_proposal(&view, cx));
        for (key, act) in [
            ("up", Act::Use("deu")),
            ("up", Act::Languages),
            ("down", Act::Use("deu")),
            ("down", Act::Policy),
            ("down", Act::Options),
        ] {
            press(key, cx);
            assert_eq!(at(cx), Some(act));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    fn scan_proposal(view: &Entity<Viewer>, cx: &mut App) -> Entity<SharedDocument> {
        view.update(cx, |v, cx| v.refresh_language_request(cx));
        let shared = view.read(cx).ocr_document().unwrap();
        shared.update(cx, |doc, _| {
            doc.ocr
                .accept(&doc.ocr.pending.clone(), &serde_json::json!({"Scan":"deu"}))
        });
        assert!(view.read(cx).ocr_targets(cx).contains(&Act::Use("deu")));
        shared
    }

    #[gpui::test]
    fn starting_without_accepting_the_scan_keeps_english(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-ignore-scan", cx);
        cx.executor().allow_parking();
        open(&view, cx);
        cx.update(|window, cx| {
            let shared = scan_proposal(&view, cx);
            window.draw(cx).clear(cx);
            crate::ocr::run::HOLD_UNTIL_CANCELLED.set(true);
            view.update(cx, |v, cx| v.ocr_activate(Act::Start, window, cx));
            let run = shared.read(cx).ocr.run.as_ref().unwrap();
            assert_eq!(run.settings.languages, ["eng"]);
            shared.update(cx, |doc, cx| doc.cancel_ocr(cx));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_scan_asks_about_the_language_and_a_manual_change_wins(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("scan-question-manual", cx);
        cx.executor().allow_parking();
        open(&view, cx);
        cx.update(|window, cx| {
            let shared = scan_proposal(&view, cx);
            let strings = crate::shell::catalog::Strings::default();
            assert_eq!(shared.read(cx).ocr.summary(&strings), "English");
            view.update(cx, |v, cx| v.ocr_activate(Act::Use("deu"), window, cx));
            assert_eq!(shared.read(cx).ocr.summary(&strings), "German");
            view.update(cx, |v, cx| {
                use Act::{EditorDone, Languages, Toggle};
                for act in [Languages, Toggle("fra"), Toggle("deu"), EditorDone] {
                    v.ocr_activate(act, window, cx);
                }
            });
            assert_eq!(shared.read(cx).ocr.summary(&strings), "French");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn starting_with_suggested_german_does_not_set_the_next_books_language(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("ocr-suggestion", cx);
        cx.executor().allow_parking();
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_ocr(window, cx));
            let shared = view.read(cx).ocr_document().unwrap();
            Settings::set_preference(PreferenceEdit::OcrLanguages(vec!["fra"]), cx);
            shared.update(cx, |doc, cx| {
                suggest_german(doc);
                assert_eq!(
                    doc.ocr.summary(&crate::shell::catalog::Strings::default()),
                    "German · suggested"
                );
                crate::ocr::run::HOLD_UNTIL_CANCELLED.set(true);
                let run = doc.start_ocr(chooser::Pages::All { count: 4 }, cx).unwrap();
                assert_eq!(run.settings.languages, ["deu"]);
                doc.cancel_ocr(cx);
            });
            assert_eq!(cx.global::<Settings>().active.ocr_languages, ["fra"]);
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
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
                            ..Default::default()
                        },
                    });
                    document.ocr.unseen = true;
                });
            });
        };
        finish(Vec::new(), cx);
        let notice = cx.update(|_, cx| view.read(cx).ocr_toast(|_, _, _| {}, cx).unwrap());
        assert_eq!(notice.tone, ui::ToastTone::Success);
        assert!(notice.description.is_some(), "which pages kept their text");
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
    fn reopening_ocr_after_empty_pages_starts_with_the_choices(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-reopen-empty", cx);
        cx.executor().allow_parking();
        let finish_empty = |errors: Vec<String>, cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let document = view.read(cx).ocr_document().unwrap();
                document.update(cx, |document, _| {
                    document.ocr.status = Status::Finished(Outcome::Applied {
                        outline: Outline {
                            errors,
                            diagnostics: vec![crate::ocr::run::Diagnostic {
                                code: "OCR_NO_TEXT_RECOGNIZED".into(),
                                info: true,
                                page: Some(2),
                            }],
                            ..Default::default()
                        },
                    });
                    document.ocr.unseen = true;
                });
            });
        };
        let start = |cx: &mut VisualTestContext| {
            cx.read(|cx| view.read(cx).ocr_targets(cx).contains(&Act::Start))
        };

        // Reopening OCR directly starts on the options with Start even after empty pages.
        finish_empty(Vec::new(), cx);
        open(&view, cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(start(cx));
        assert!(cx.debug_bounds("ocr-results-panel").is_none());
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.dismiss(window, cx)));

        // Opening Details from the completion notice still shows the outcome with empty pages.
        finish_empty(Vec::new(), cx);
        let weak = view.downgrade();
        let notice = cx.update(|_, cx| {
            view.read(cx)
                .ocr_toast(
                    move |_, window, cx| {
                        let _ = weak.update(cx, |viewer, cx| viewer.open_ocr_details(window, cx));
                    },
                    cx,
                )
                .unwrap()
        });
        assert_eq!(notice.lifetime, ui::ToastLifetime::Persistent);
        assert_eq!(
            notice.description.as_deref(),
            Some("Empty pages: \u{2068}2\u{2069}")
        );
        assert_eq!(notice.actions[0].label.as_ref(), "Details");
        cx.update(|window, cx| (notice.actions[0].on_click)(window, cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!start(cx));
        let page = cx.debug_bounds("ocr-page-2").expect("empty page link");
        cx.simulate_click(page.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(view.read(cx).page, 2));

        // A run that also reported a failure still shows its outcome once, then clears.
        finish_empty(vec!["Page 3 failed".into()], cx);
        open(&view, cx);
        assert!(!start(cx));
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.dismiss(window, cx)));
        open(&view, cx);
        assert!(start(cx));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_doubtful_page_is_one_click_away_and_the_notice_stays(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-doubtful", cx);
        cx.executor().allow_parking();
        cx.update(|_, cx| {
            let document = view.read(cx).ocr_document().unwrap();
            document.update(cx, |document, _| {
                let doubtful = crate::ocr::run::Diagnostic {
                    code: "OCR_LOW_CONFIDENCE".into(),
                    info: true,
                    page: Some(2),
                };
                document.ocr.status = Status::Finished(Outcome::Applied {
                    outline: Outline {
                        diagnostics: vec![doubtful],
                        ..Default::default()
                    },
                });
                document.ocr.unseen = true;
            });
            assert_eq!(view.read(cx).page, 1);
        });
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.open_ocr_details(window, cx)));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let page = cx.debug_bounds("ocr-page-2").expect("the page is named");
        cx.simulate_click(page.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(view.read(cx).page, 2);
            let notice = view.read(cx).ocr_toast(|_, _, _| {}, cx).unwrap();
            assert_eq!(notice.lifetime, ui::ToastLifetime::Persistent);
            assert_eq!(notice.actions.last().unwrap().label.as_ref(), "Details");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_running_ocr_says_that_reading_goes_on(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-keep-reading", cx);
        cx.executor().allow_parking();
        cx.simulate_accessibility_activation();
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
        Viewer::assert_save_label(cx, "tabs.unsavedChanges");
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
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, cx| viewer.ocr_activate(Act::Start, window, cx));
            let toast = |cx: &App| {
                let weak = view.downgrade();
                view.read(cx).ocr_toast(
                    move |_, window, cx| {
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
            assert!(running.title.starts_with("Recognizing text"));
            assert_eq!(running.lifetime, ui::ToastLifetime::Persistent);
            assert!(running.spinning && !running.dismissible);
            assert_eq!(running.actions[0].label.as_ref(), "Details");
            assert_eq!(running.actions[1].label.as_ref(), "Stop");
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
                    outline: Outline {
                        with_text: 2,
                        total: 3,
                        ..Default::default()
                    },
                });
                doc.ocr.unseen = true;
            });
            let result = toast(cx).unwrap();
            assert_eq!(result.id, running.id);
            assert_eq!(result.tone, ui::ToastTone::Success);
            assert_eq!(result.lifetime, ui::ToastLifetime::Default);
            assert_eq!(result.title.as_ref(), "Text added to 2 of 3 pages");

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

        cx.update(|_, cx| {
            Settings::set_preference(PreferenceEdit::OcrLanguages(vec!["rus", "eng"]), cx)
        });
        assert_eq!(offered(cx), ["rus", "eng"], "then those of the last OCR");

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| viewer.edit_ocr(cx, |s| s.toggle("eng")));
            Settings::set_preference(PreferenceEdit::OcrLanguages(vec!["fra"]), cx);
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

    /// What the reader does, and the range the dialog shows then ("" for All Pages).
    enum Do {
        Choose(&'static str),
        /// Stop, with these pages not read yet.
        Stop(std::ops::RangeInclusive<u32>),
        Finish,
        /// Finish a full run during which these pages were turned.
        FinishTurned([u32; 2]),
        Pages(PageMap),
        Save,
        Undo,
        Redo,
    }

    #[gpui::test]
    fn the_dialog_shows_the_unread_pages_or_the_readers_last_range(cx: &mut gpui::TestAppContext) {
        use Do::*;
        let delete = |pages: &[u32]| Pages(PageMap::delete(40, pages).unwrap());
        let split = |count, page| Pages(PageMap::split(count, &[page]).unwrap());
        let cases = [
            (
                "one range: Stop twice, Undo, Redo, Save, finish",
                vec![
                    (Choose("1-10"), "1-10"),
                    (Stop(5..=10), "5-10"),
                    (Undo, "1-10"),
                    (Redo, "5-10"),
                    (Stop(8..=10), "8-10"),
                    (Save, "8-10"),
                    (Finish, "1-10"),
                    (Undo, "8-10"),
                ],
            ),
            (
                "a second range is stopped",
                vec![
                    (Choose("1-10"), "1-10"),
                    (Stop(5..=10), "5-10"),
                    (Finish, "1-10"),
                    (Choose("20-30"), "20-30"),
                    (Stop(24..=30), "24-30"),
                    (Undo, "20-30"),
                    (Redo, "24-30"),
                    (Finish, "20-30"),
                ],
            ),
            (
                "a second range is read without a Stop",
                vec![
                    (Choose("1-10"), "1-10"),
                    (Stop(5..=10), "5-10"),
                    (Finish, "1-10"),
                    (Choose("20-30"), "20-30"),
                    (Finish, "20-30"),
                    (Undo, "20-30"),
                ],
            ),
            (
                "all pages, and an unread one is split",
                vec![
                    (Finish, ""),
                    (Stop(4..=6), "4-6"),
                    (split(6, 4), "4-7"),
                    (Undo, "4-6"),
                    (Redo, "4-7"),
                    (Finish, ""),
                ],
            ),
            (
                "a page that was read is split",
                vec![
                    (Choose("1-10"), "1-10"),
                    (Stop(5..=10), "5-10"),
                    (split(40, 1), "6-11"),
                    (Finish, "1-11"),
                ],
            ),
            (
                "a page is deleted",
                vec![
                    (Choose("2-10"), "2-10"),
                    (Stop(5..=10), "5-10"),
                    (delete(&[0]), "4-9"),
                    (Undo, "5-10"),
                    (Redo, "4-9"),
                    (Finish, "1-9"),
                ],
            ),
            (
                "a page is deleted after a second range was typed",
                vec![
                    (Choose("1-10"), "1-10"),
                    (Stop(5..=10), "5-10"),
                    (Choose("20-30"), "20-30"),
                    (delete(&[0]), "19-29"),
                    (Undo, "20-30"),
                ],
            ),
            (
                "every unread page is deleted",
                vec![
                    (Choose("1-10"), "1-10"),
                    (Stop(8..=10), "8-10"),
                    (delete(&[7, 8, 9]), "1-7"),
                ],
            ),
            (
                "a page is moved",
                vec![
                    (Choose("1-10"), "1-10"),
                    (Stop(5..=10), "5-10"),
                    (Pages(PageMap::move_pages(40, &[9], 0).unwrap()), "1, 6-10"),
                    (Undo, "5-10"),
                ],
            ),
            (
                "a page is inserted",
                vec![
                    (Choose("1-10"), "1-10"),
                    (Stop(5..=10), "5-10"),
                    (Pages(PageMap::insert(40, 6, 1).unwrap()), "5-6, 8-11"),
                    (Finish, "1-6, 8-11"),
                ],
            ),
            (
                "two pages are turned during a full run",
                vec![
                    (Choose("1-10"), "1-10"),
                    (Pages(PageMap::touch(40, &[4, 8]).unwrap()), "1-10"),
                    (FinishTurned([5, 9]), "5, 9"),
                    (Finish, "1-10"),
                ],
            ),
        ];
        let (dir, view, cx) = editable_tab("ocr-range", cx);
        let document = cx.read(|cx| view.read(cx).ocr_document().unwrap());
        let mut failed = Vec::new();
        let mut newest = 1;
        for (name, steps) in cases {
            document.update(cx, |document, _| document.ocr = Default::default());
            // The file revisions that Undo and Redo walk.
            let (mut revisions, mut at) = (vec![newest], 0);
            for (number, (step, expected)) in (1..).zip(steps) {
                open(&view, cx);
                if let Choose(range) = step {
                    if cx.read(|cx| document.read(cx).ocr.settings.page_range) != PageRange::Custom
                    {
                        press("enter", cx);
                        press("end enter", cx);
                    }
                    cx.update(|window, cx| {
                        let field = view.read(cx).ocr_dialog().unwrap().custom.clone();
                        field.update(cx, |field, cx| field.clear_text(cx));
                        window.focus(&field.focus_handle(cx), cx);
                        window.draw(cx).clear(cx);
                    });
                    cx.simulate_input(range);
                    cx.run_until_parked();
                }
                match step {
                    Undo => at -= 1,
                    Redo => at += 1,
                    Choose(_) => {}
                    _ => {
                        newest += 1;
                        at += 1;
                        revisions.truncate(at);
                        revisions.push(newest);
                    }
                }
                let adopted = crate::pilot_edit::Adopted {
                    after: revisions[at],
                };
                cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| viewer.dismiss(window, cx));
                    document.update(cx, |document, cx| {
                        let mut go = |map| {
                            let edits = document.edits.as_mut().unwrap();
                            edits.ocr_adopted(adopted);
                            document.commit_moved(map, cx);
                        };
                        let (left, changed) = match step {
                            Choose(_) => return,
                            Stop(left) => (left.collect(), Vec::new()),
                            Finish => Default::default(),
                            FinishTurned(pages) => (Vec::new(), pages.to_vec()),
                            Pages(map) => return go(map),
                            Save | Undo | Redo => return go(PageMap::identity(40)),
                        };
                        let run = document.admit_ocr_for_test(chooser::Pages::All { count: 40 });
                        let outline = Outline {
                            stopped_before: (!left.is_empty()).then_some(left),
                            changed,
                            ..Default::default()
                        };
                        document.ocr_committed(&run, adopted, outline, cx);
                    })
                });
                open(&view, cx);
                let shown = cx.read(|cx| {
                    let custom = document.read(cx).ocr.settings.page_range == PageRange::Custom;
                    let dialog = view.read(cx).ocr_dialog().unwrap();
                    custom.then(|| dialog.custom.read(cx).text().to_owned())
                });
                let shown = shown.unwrap_or_default();
                if shown != expected {
                    failed.push(format!(
                        "{name}, step {number}: {shown:?}, not {expected:?}"
                    ));
                }
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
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
                    assert_ne!(
                        viewer.ocr_dialog().unwrap().at.1,
                        Some(Act::Start),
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
        doc.update(cx, |doc, _| {
            doc.ocr.cached_states = Some(seeded);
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
        shared.update(cx, |doc, _| {
            doc.ocr.settings.page_range = PageRange::Custom;
            doc.ocr.settings.custom = "99".into();
        });
        open(&a, cx);
        shared.update(cx, |doc, _| {
            doc.ocr.settings.custom = "1".into();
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
    fn languages_stay_put_through_selection_and_filtering(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-stay-put", cx);
        cx.simulate_resize(gpui::size(px(1200.), px(1000.)));
        open(&view, cx);
        let activate = |act, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| viewer.ocr_activate(act, window, cx))
            });
            cx.run_until_parked();
        };
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let link = cx.debug_bounds("ocr-options").unwrap();
        let left = cx.debug_bounds("ocr-options-label").unwrap().left() - link.left();
        let right = link.right() - cx.debug_bounds("ocr-options-summary").unwrap().right();
        assert_eq!(left, px(tokens::SPACE_3XL));
        assert_eq!(left, right);
        activate(Act::Languages, cx);
        view.update(cx, |viewer, cx| {
            let states = &mut viewer.ocr_dialog_mut().unwrap().states;
            let key = *states.shown_key().unwrap();
            states.set_ready(key, HashMap::from([("deu", State::Installed)]));
            cx.notify();
        });
        let bounds = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            [
                "dialog-header",
                "ocr-language-search",
                "ocr-language-available",
                "dialog-button-1",
            ]
            .map(|id| cx.debug_bounds(id).unwrap())
        };
        cx.simulate_input("german");
        let initial = bounds(cx);
        let german = cx.debug_bounds("ocr-language-deu-box").unwrap();
        assert!(cx.debug_bounds("ocr-language-fra-box").is_none());
        cx.simulate_click(german.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(bounds(cx), initial);
        assert_eq!(
            cx.read(|cx| view
                .read(cx)
                .ocr_dialog()
                .unwrap()
                .search
                .read(cx)
                .text()
                .to_owned()),
            ""
        );
        assert!(cx.debug_bounds("ocr-selected-row-deu").is_some());
        assert!(cx.debug_bounds("ocr-language-fra-box").is_some());
        for act in [
            Act::Toggle("deu"),
            Act::Toggle("deu"),
            Act::Toggle("fra"),
            Act::Toggle("rus"),
            Act::Promote("deu"),
            Act::Remove("fra"),
        ] {
            activate(act, cx);
            assert_eq!(bounds(cx), initial);
        }
        cx.simulate_input("zzz");
        assert_eq!(bounds(cx), initial);
        assert!(cx.debug_bounds("ocr-language-deu-box").is_none());
        press("escape", cx);
        cx.simulate_resize(gpui::size(px(1200.), px(850.)));
        for scale in [1.5, 2.] {
            cx.update(|window, cx| {
                cx.global_mut::<Settings>()
                    .active
                    .set_scale_override_for_test(Some(scale));
                window.refresh();
            });
            let scaled = bounds(cx);
            let row = cx.debug_bounds("ocr-language-deu-box").unwrap();
            assert!(row.bottom() <= scaled[3].top(), "{row:?} vs {scaled:?}");
            assert!(scaled[3].bottom() <= px(850.));
            activate(Act::Toggle("fra"), cx);
            assert_eq!(bounds(cx), scaled);
        }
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
        doc.update(cx, |doc, cx| {
            doc.ocr.status = Status::Finished(Outcome::Applied {
                outline: Outline {
                    errors: vec!["Page 1 warning".to_owned()],
                    ..Outline::default()
                },
            });
            cx.notify();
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
        doc.update(cx, |doc, _| {
            doc.ocr.cached_states = Some(seeded);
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
        let before = selectors.map(|id| cx.debug_bounds(id).unwrap());
        let frames = crate::ui::kept::assert_stable_across_frames(cx, &selectors, |cx| {
            doc.update(cx, |doc, cx| {
                doc.ocr.generation += 1;
                cx.notify();
            });
        });
        assert!(
            frames[0].iter().all(|&seen| seen) && frames.last().unwrap().iter().all(|&seen| seen),
            "expected OCR language picker rows present on first and last frame: {frames:?}"
        );
        assert_eq!(selectors.map(|id| cx.debug_bounds(id).unwrap()), before);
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
    fn language_keys_reveal_both_lists_in_a_short_pane(cx: &mut gpui::TestAppContext) {
        struct Half(Entity<Viewer>);
        impl gpui::Render for Half {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let pane = gpui::size(px(1200.), px(480.));
                self.0.update(cx, |viewer, _| viewer.set_pane(pane));
                div()
                    .flex()
                    .w(pane.width)
                    .h(pane.height)
                    .child(self.0.clone())
            }
        }
        let (dir, view, cx) = editable_tab("ocr-half", cx);
        cx.simulate_resize(gpui::size(px(1200.), px(960.)));
        cx.update(|window, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(Some(2.));
            window.replace_root(cx, |_, _| Half(view.clone()));
            let doc = view.read(cx).ocr_document().unwrap();
            doc.update(cx, |doc, _| {
                doc.ocr.manual();
                doc.ocr.settings.languages = vec!["eng", "deu", "fra", "rus"]
            });
        });
        open(&view, cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.ocr_activate(Act::Languages, window, cx)
            })
        });
        cx.run_until_parked();
        let targets = cx.read(|cx| view.read(cx).ocr_targets(cx));
        let mut visited = [0; 4];
        for action in targets.iter().cycle().take(targets.len() + 1).skip(1) {
            press("tab", cx);
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let (kind, id) = match action {
                Act::Search => (0, "ocr-language-search".to_owned()),
                Act::Remove(code) | Act::Promote(code) => (1, format!("ocr-selected-row-{code}")),
                Act::Toggle(code) => (2, format!("ocr-avail-row-{code}")),
                Act::EditorDone => (3, "dialog-button-1".to_owned()),
                Act::EditorCancel => continue,
                _ => unreachable!(),
            };
            visited[kind] += 1;
            let row = cx.debug_bounds(id.leak()).unwrap();
            let clip = cx
                .debug_bounds(if kind == 3 {
                    "dialog-surface"
                } else {
                    "dialog-body"
                })
                .unwrap();
            assert!(
                row.top() >= clip.top()
                    && row.bottom() <= clip.bottom()
                    && row.bottom() <= px(480.),
                "{action:?}: {row:?} outside {clip:?}"
            );
        }
        assert_eq!(visited, [1, 7, 4, 1]);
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
            assert_eq!(viewer.ocr_dialog().unwrap().at.1, Some(Act::Toggle(code)));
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
            && start.elapsed() < std::time::Duration::from_secs(30)
        {
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        cx.run_until_parked();
        assert!(
            !cx.read(|cx| other.read(cx).ocr.active()),
            "cancelled OCR run did not settle within 30 s"
        );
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
}
