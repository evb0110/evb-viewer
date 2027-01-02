//! Searchable "More tools" directory sheet (`CompactTaskMenu.vue`,
//! `ToolbarOverflowMenu.vue`), opened from the toolbar's `…` button.
//!
//! The sheet has Stable's own grouping, which is not the application menu's. Each row is a
//! command of `shell/commands.rs`: availability, checked state and execution path
//! (`Viewer::chosen`) come from there.
use super::{Choice, Dialog, Panel, Viewer};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::{
    field::{CancelSearch, CommitSearch, Down, End},
    shell::{
        catalog::Command,
        commands::{Action, Focus},
        settings::Settings,
        theme::Theme,
    },
    ui::{self, tokens},
};
use evb_ui::Look;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, Role, ScrollHandle, SharedString, Subscription, Toggled, Window, div, point,
    prelude::*, px, svg,
};

/// Stable's floating `CompactTaskMenu`: `29rem` wide.
const SHEET_WIDTH: f32 = 464.0;
/// Stable's compact shell (`COMPACT_SHELL_MEDIA_QUERY`).
const COMPACT_WIDTH: f32 = 640.0;
/// Minimum width of the wide-window `…` ordinary menu so Search tools fits comfortably.
const WIDE_MENU_MIN_WIDTH: f32 = 260.0;
/// The lowest window whose sheet names the document above the tools.
const SUMMARY_MIN_HEIGHT: f32 = 320.0;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Plain,
    Check,
    Radio,
}

#[derive(Clone)]
struct Tool {
    item: ui::MenuItem<Choice>,
    kind: Kind,
    /// Stable tints Save while there are changes to save.
    primary: bool,
}

#[derive(Clone)]
enum Node {
    Tool(Tool),
    Separator,
    Heading(String),
    Section {
        label: String,
        icon: &'static str,
        rows: Vec<Node>,
    },
    /// The narrow sheet's Annotate row: it opens the tools themselves.
    Annotate {
        label: String,
        disabled: bool,
    },
}

/// A command the search can find, with the words that find it beside its label.
struct Findable {
    item: ui::MenuItem<Choice>,
    terms: String,
}

struct SectionFrame {
    index: usize,
    label: String,
    saved_selected: usize,
}

#[derive(Clone)]
enum RowTarget {
    Choice(Choice),
    Submenu(usize),
    Annotate,
}

enum DisplayRow {
    Heading(String),
    Separator,
    Action {
        id: String,
        label: String,
        note: SharedString,
        icon: Option<&'static str>,
        checked: bool,
        kind: Kind,
        primary: bool,
        disabled: bool,
        target: RowTarget,
    },
}

pub(in crate::viewport) struct MoreToolsDialog {
    entries: Vec<Node>,
    findable: Vec<Findable>,
    search: Entity<ui::SearchField>,
    _search_sub: Subscription,
    query: String,
    path: Vec<SectionFrame>,
    document_title: Option<String>,
    document_details: Option<String>,
    list_scroll: ScrollHandle,
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

/// The rows of `tools`, a separator wherever one set of radio rows gives way to another set.
fn nodes(sets: Vec<Vec<Tool>>) -> Vec<Node> {
    let mut out = Vec::new();
    for set in sets.into_iter().filter(|set| !set.is_empty()) {
        if !out.is_empty() {
            out.push(Node::Separator);
        }
        out.extend(set.into_iter().map(Node::Tool));
    }
    out
}

fn words(folded: &str) -> Vec<&str> {
    (folded.split(|ch: char| !ch.is_alphanumeric()))
        .filter(|word| !word.is_empty())
        .collect()
}

/// The commands `query` finds, best first: those with words that begin with it, else those that
/// contain it, else those whose menu does.
fn find(findable: &[Findable], query: &str) -> Vec<ui::MenuItem<Choice>> {
    let query = evb_ui::fold(query);
    let typed = words(&query);
    let begins = |text: &str| {
        let text = evb_ui::fold(text);
        let words = words(&text);
        (typed.iter()).all(|typed| words.iter().any(|word| word.starts_with(typed)))
    };
    let contains = |text: &str| {
        let text = evb_ui::fold(text);
        typed.iter().all(|typed| text.contains(typed))
    };
    let own = |row: &Findable| format!("{} {}", row.item.label, row.terms);
    let ways: [&dyn Fn(&Findable) -> bool; 3] = [
        &|row| begins(&own(row)),
        &|row| contains(&own(row)),
        &|row| contains(&format!("{} {}", row.item.note, own(row))),
    ];
    let mut found: Vec<&Findable> = (ways.iter())
        .map(|hit| findable.iter().filter(|row| hit(row)).collect::<Vec<_>>())
        .find(|found| !found.is_empty())
        .unwrap_or_default();
    // A grey row cannot be the marked one, so it comes last.
    found.sort_by_cached_key(|row| {
        let label = &row.item.label;
        let first = evb_ui::fold(label).starts_with(query.trim());
        (row.item.disabled, !first, !begins(label))
    });
    found.into_iter().map(|row| row.item.clone()).collect()
}

fn action_row(tool: &Tool) -> DisplayRow {
    DisplayRow::Action {
        id: format!("cmd:{}", tool.item.value.name()),
        label: tool.item.label.to_string(),
        note: tool.item.note.clone(),
        icon: tool.item.icon,
        checked: tool.item.checked == Some(true),
        kind: tool.kind,
        primary: tool.primary,
        disabled: tool.item.disabled,
        target: RowTarget::Choice(tool.item.value.clone()),
    }
}

impl MoreToolsDialog {
    fn current_entries(&self) -> &[Node] {
        match self.path.last() {
            None => &self.entries,
            Some(frame) => match self.entries.get(frame.index) {
                Some(Node::Section { rows, .. }) => rows,
                _ => &[],
            },
        }
    }

    fn filtering(&self) -> bool {
        self.path.is_empty() && !self.query.trim().is_empty()
    }

    fn title(&self, cx: &App) -> String {
        self.path
            .last()
            .map(|frame| frame.label.clone())
            .unwrap_or_else(|| text(cx, "toolbar.moreTools"))
    }

    fn rows(&self) -> Vec<DisplayRow> {
        if self.filtering() {
            return (find(&self.findable, &self.query).into_iter())
                .map(|item| {
                    action_row(&Tool {
                        kind: item.checked.map_or(Kind::Plain, |_| Kind::Check),
                        item,
                        primary: false,
                    })
                })
                .collect();
        }

        self.current_entries()
            .iter()
            .enumerate()
            .map(|(index, node)| match node {
                Node::Separator => DisplayRow::Separator,
                Node::Heading(label) => DisplayRow::Heading(label.clone()),
                Node::Tool(tool) => action_row(tool),
                Node::Annotate { label, disabled } => DisplayRow::Action {
                    id: "annotate".into(),
                    label: label.clone(),
                    note: SharedString::default(),
                    icon: Some("ph:pen-nib"),
                    checked: false,
                    kind: Kind::Plain,
                    primary: false,
                    disabled: *disabled,
                    target: RowTarget::Annotate,
                },
                Node::Section { label, icon, .. } => DisplayRow::Action {
                    id: format!("section:{index}"),
                    label: label.clone(),
                    note: SharedString::default(),
                    icon: Some(icon),
                    checked: false,
                    kind: Kind::Plain,
                    primary: false,
                    disabled: false,
                    target: RowTarget::Submenu(index),
                },
            })
            .collect()
    }

    fn enabled_indices(rows: &[DisplayRow]) -> Vec<usize> {
        rows.iter()
            .enumerate()
            .filter_map(|(i, row)| match row {
                DisplayRow::Action {
                    disabled: false, ..
                } => Some(i),
                _ => None,
            })
            .collect()
    }

    pub(super) fn row_ids(&self) -> Vec<String> {
        self.rows()
            .into_iter()
            .filter_map(|row| match row {
                DisplayRow::Action { id, .. } => Some(id),
                _ => None,
            })
            .collect()
    }
}

fn tool_shown_in_toolbar(tool: &Tool, toolbar: &super::view::ToolbarState) -> bool {
    super::view::ToolbarItem::of(&tool.item.value).is_some_and(|item| toolbar.shows(item))
}

fn menu_entries_from_sets(sets: Vec<Vec<Tool>>) -> Vec<ui::MenuEntry<Choice>> {
    let mut out = Vec::new();
    for set in sets.into_iter().filter(|set| !set.is_empty()) {
        if !out.is_empty() {
            out.push(ui::MenuEntry::Separator);
        }
        out.extend(set.into_iter().map(|tool| ui::MenuEntry::Item(tool.item)));
    }
    out
}

struct MoreToolsCatalog {
    workspace: Vec<Tool>,
    save: Vec<Tool>,
    pdf_export: Vec<Tool>,
    sidebar: Vec<Tool>,
    scan: Vec<Tool>,
    file: Vec<Tool>,
    edit: Vec<Tool>,
    page: Vec<Tool>,
    view: Vec<Vec<Tool>>,
    annotate: Vec<Tool>,
    has_document: bool,
}

impl Viewer {
    pub(super) fn open_more_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_inline_editors(window, cx);
        let compact = f32::from(ui::content_size(window).width) <= COMPACT_WIDTH;
        if !compact {
            if self.menu_opened_by("menu", cx) {
                self.close_menu(window, cx);
                return;
            }
            self.close_menu(window, cx);
            let (entries, findable) = self.more_tools_wide_menu(window, cx);
            let width = ui::menu::search_width(findable.iter().map(|row| &row.item), window)
                .max(WIDE_MENU_MIN_WIDTH);
            let search = ui::MenuSearch {
                placeholder: text(cx, "mobile.searchTools").into(),
                clear_label: text(cx, "search.clearSearchLabel").into(),
                empty_label: text(cx, "searchResults.noResults").into(),
                filter: std::rc::Rc::new(move |query| {
                    (find(&findable, query).into_iter())
                        .map(ui::MenuEntry::Item)
                        .collect()
                }),
            };
            let anchor = if !crate::shell::fullscreen(window)
                && !self.scan_open()
                && let Some((_, bounds)) = self.buttons.iter().find(|(id, _)| *id == "menu")
                && bounds.size.width > px(0.)
            {
                ui::MenuAnchor::BelowEnd(*bounds)
            } else {
                let scale = Look::of(cx).scale(window);
                let viewport_w = f32::from(window.viewport_size().width);
                let x = ((viewport_w - width * scale) / 2.0).max(ui::menu::MENU_MARGIN);
                let y = if crate::shell::fullscreen(window) {
                    ui::menu::MENU_MARGIN
                } else {
                    (tokens::TOOLBAR_ROW_HEIGHT * scale).round() + ui::menu::MENU_MARGIN
                };
                ui::MenuAnchor::Point(point(px(x), px(y)))
            };
            self.open_searchable_menu(
                text(cx, "toolbar.moreTools"),
                entries,
                search,
                anchor,
                width,
                "menu",
                window,
                cx,
            );
            return;
        }
        self.close_menu(window, cx);
        let (entries, findable) = self.more_tools_contents(window, cx);
        let search_label = text(cx, "mobile.searchTools");
        let search = ui::SearchField::new("", search_label, cx);
        let search_focus = search.read(cx).field().focus_handle(cx);
        let search_sub = cx.subscribe(&search, |viewer, _, event: &ui::SearchChanged, cx| {
            if let Some(dialog) = &mut viewer.controls.dialog
                && let Panel::MoreTools(sheet) = &mut dialog.panel
            {
                sheet.query = event.0.clone();
                let rows = sheet.rows();
                let enabled = MoreToolsDialog::enabled_indices(&rows);
                dialog.selected = enabled.first().copied().unwrap_or(0);
                sheet.list_scroll.scroll_to_item(0);
                cx.notify();
            }
        });
        let (document_title, document_details) = self.more_tools_document_summary(cx);
        let sheet = MoreToolsDialog {
            entries,
            findable,
            search,
            _search_sub: search_sub,
            query: String::new(),
            path: Vec::new(),
            document_title,
            document_details,
            list_scroll: ScrollHandle::new(),
        };
        let initial_selected = MoreToolsDialog::enabled_indices(&sheet.rows())
            .first()
            .copied()
            .unwrap_or(0);
        self.show_panel(Panel::MoreTools(Box::new(sheet)), window, cx);
        if let Some(dialog) = &mut self.controls.dialog {
            dialog.selected = initial_selected;
        }
        window.focus(&search_focus, cx);
        cx.notify();
    }

    fn more_tools_catalog(&self, compact: bool, window: &Window, cx: &App) -> MoreToolsCatalog {
        let focus: Focus = self.focus_state(window, cx);
        let tool = |action: Action, key: &'static str, kind: Kind| {
            let state = action.state(focus);
            state.visible.then(|| {
                let mut item = self.command_item(action, key, state, cx);
                item.checked = (kind != Kind::Plain).then_some(state.selected);
                Tool {
                    item,
                    kind,
                    primary: false,
                }
            })
        };
        let plain = |action, key| tool(action, key, Kind::Plain);
        let page_command = |action| {
            plain(
                action,
                crate::shell::menus::page_command_label(action, focus.target_pages > 0),
            )
        };
        let check = |action, key| tool(action, key, Kind::Check);
        let radio = |action, key| tool(action, key, Kind::Radio);
        let icon = |tool: Option<Tool>, name| {
            tool.map(|mut tool| {
                tool.item = tool.item.icon(name);
                tool
            })
        };
        let set = |tools: Vec<Option<Tool>>| tools.into_iter().flatten().collect::<Vec<_>>();
        let reader = Action::Reader;

        let mut workspace = set(vec![
            plain(reader(Command::OpenFile), "menu.openFile"),
            icon(
                plain(Action::CombineFiles, "menu.combineFiles"),
                "ph:stack-plus",
            ),
            plain(reader(Command::Settings), "toolbar.settings"),
        ]);
        if self.tab.context.can_split || self.tab.context.is_split {
            let mut item = ui::MenuItem::new(Choice::SplitView, text(cx, "tabs.splitView"))
                .icon("ph:square-split-horizontal")
                .disabled(self.tab.context.moving);
            if self.tab.context.is_split {
                item.checked = Some(true);
            }
            workspace.push(Tool {
                item,
                kind: Kind::Check,
                primary: false,
            });
        }
        if focus.assistant_enabled {
            workspace.extend(check(Action::ToggleAssistant, "assistant.title"));
        }
        if focus.document.is_none() {
            return MoreToolsCatalog {
                workspace,
                save: Vec::new(),
                pdf_export: Vec::new(),
                sidebar: Vec::new(),
                scan: Vec::new(),
                file: Vec::new(),
                edit: Vec::new(),
                page: Vec::new(),
                view: Vec::new(),
                annotate: Vec::new(),
                has_document: false,
            };
        }

        let save = set(vec![
            plain(reader(Command::Save), "toolbar.save").map(|mut tool| {
                tool.primary = !tool.item.disabled;
                tool
            }),
            plain(reader(Command::SaveAs), "toolbar.saveAs"),
        ]);
        let pdf_export = if focus.pdf {
            set(vec![plain(Action::ExportPdf, "print.exportPdf")])
        } else {
            set(vec![icon(
                plain(Action::ConvertDjvu, "menu.convertToPdf"),
                "ph:arrows-clockwise",
            )])
        };
        let sidebar = set(vec![check(
            reader(Command::ToggleSidebar),
            if compact {
                "mobile.pagesAndBookmarks"
            } else {
                "toolbar.toggleSidebar"
            },
        )]);
        let scan = set(vec![
            check(reader(Command::ScanCleanup), "toolbar.cleanUpScan"),
            plain(reader(Command::Ocr), "toolbar.recognizeText"),
            check(reader(Command::ToggleTextReview), "toolbar.reviewText"),
        ]);
        let images = set(vec![
            plain(Action::Image, "menu.insertImageFromFile"),
            plain(Action::PasteImage, "menu.pasteImageFromClipboard"),
        ]);

        let docx = if focus.exporting_docx {
            icon(
                plain(reader(Command::ExportDocx), "toolbar.cancelDocxExport"),
                "ph:stop",
            )
        } else {
            plain(reader(Command::ExportDocx), "menu.exportDocx")
        };
        let mut file = set(vec![
            plain(reader(Command::Print), "toolbar.print"),
            icon(
                plain(reader(Command::PrintCurrentPage), "menu.printCurrentPage"),
                "evb:print-current-page",
            ),
            docx,
            icon(plain(Action::ExportImages, "menu.exportImages"), "ph:image"),
            plain(Action::ExportTiff, "menu.exportMultiPageTiff"),
        ]);
        if focus.pdf {
            file.extend(set(vec![
                icon(
                    plain(Action::RepairAndSave, "menu.repairAndSave"),
                    "ph:magic-wand",
                ),
                plain(
                    reader(Command::OptimizePdfForInteraction),
                    "menu.optimizePdfForInteraction",
                ),
            ]));
        }
        let mut edit = set(vec![
            plain(reader(Command::Undo), "toolbar.undo"),
            plain(reader(Command::Redo), "toolbar.redo"),
            plain(Action::Find, "menu.find"),
        ]);
        if compact {
            edit.extend(images);
        }
        let page = if focus.pdf {
            set(super::PAGES_MENU
                .iter()
                .map(|&action| match action {
                    Action::Reader(Command::Crop) => check(action, "toolbar.crop"),
                    Action::DeletePages => plain(action, "menu.deleteSelectedPages"),
                    _ => page_command(action),
                })
                .collect())
        } else {
            Vec::new()
        };
        let view = vec![
            set(vec![
                plain(Action::FirstPage, "pageDropdown.firstPage"),
                plain(Action::LastPage, "pageDropdown.lastPage"),
            ]),
            set(vec![
                icon(plain(reader(Command::Zoom), "zoom.zoomIn"), "ph:plus"),
                icon(plain(Action::ZoomOut, "zoom.zoomOut"), "ph:minus"),
                icon(
                    plain(reader(Command::ActualSize), "zoom.actualSize"),
                    "ph:corners-in",
                ),
            ]),
            set(vec![
                radio(reader(Command::FitWidth), "zoom.fitWidth"),
                radio(reader(Command::FitHeight), "zoom.fitHeight"),
            ]),
            set(vec![
                radio(Action::ViewModeSingle, "zoom.singlePage"),
                radio(Action::ViewModeFacing, "zoom.facingPages"),
                icon(
                    radio(
                        Action::ViewModeFacingFirstSingle,
                        "zoom.facingWithFirstSingle",
                    ),
                    "evb:book-open-first-single",
                ),
            ]),
            set(vec![
                check(Action::RightToLeftPages, "zoom.rightToLeftPages"),
                check(Action::EqualizePageWidths, "zoom.equalizePageWidths"),
                check(Action::HideMargins, "zoom.hideMargins"),
                check(reader(Command::ContinuousScroll), "zoom.continuousScroll"),
                plain(Action::RotateRight, "menu.rotateViewClockwise"),
                plain(Action::RotateLeft, "menu.rotateViewCounterclockwise"),
                plain(reader(Command::NavigateBack), "toolbar.navigateBack"),
                plain(reader(Command::NavigateForward), "toolbar.navigateForward"),
            ]),
            set(vec![
                radio(reader(Command::DragMode), "zoom.handTool"),
                radio(reader(Command::TextSelect), "zoom.textSelect"),
            ]),
            set(vec![
                check(reader(Command::CaptureRegion), "toolbar.captureRegion"),
                plain(reader(Command::Fullscreen), "toolbar.fullscreen"),
            ]),
        ];
        let annotate = if focus.pdf {
            set(super::ANNOTATE_MENU
                .iter()
                .filter(|action| !(compact && matches!(action, Action::Image | Action::PasteImage)))
                .map(|&action| match action {
                    Action::Image => plain(action, "menu.insertImageFromFile"),
                    Action::PasteImage => plain(action, action.descriptor().1),
                    _ => check(action, action.descriptor().1),
                })
                .collect())
        } else {
            Vec::new()
        };

        MoreToolsCatalog {
            workspace,
            save,
            pdf_export,
            sidebar,
            scan,
            file,
            edit,
            page,
            view,
            annotate,
            has_document: true,
        }
    }

    /// What the search looks through: the commands of the application menu, each with the name of
    /// its menu, then what only the `…` menu offers.
    fn findable(&self, catalog: &MoreToolsCatalog, window: &Window, cx: &App) -> Vec<Findable> {
        fn add(
            found: &mut Vec<Findable>,
            menu: &SharedString,
            entries: Vec<ui::MenuEntry<Choice>>,
            strings: &crate::shell::catalog::Strings,
        ) {
            for entry in entries {
                let mut item = match entry {
                    ui::MenuEntry::Item(item) => item,
                    ui::MenuEntry::Submenu { entries, .. } => {
                        add(found, menu, entries, strings);
                        continue;
                    }
                    _ => continue,
                };
                let action = item.value.action();
                // The application menu inserts pages at the end, the `…` menu after this page.
                let listed = found.iter().any(|row| match action {
                    Some(Action::InsertPagesAfter) | None => row.item.value == item.value,
                    action => row.item.value.action() == action,
                });
                if !listed && action != Some(Action::SearchCommands) {
                    item.note = menu.clone();
                    let terms = action.map(|action| action.search_terms(strings));
                    found.push(Findable {
                        item,
                        terms: terms.unwrap_or_default(),
                    });
                }
            }
        }
        let strings = &cx.global::<Settings>().active.strings;
        let mut found = Vec::new();
        for entry in self.app_menu_commands(false, window, cx) {
            if let ui::MenuEntry::Submenu { label, entries, .. } = entry {
                add(&mut found, &label, entries, strings);
            }
        }
        let view: Vec<Tool> = catalog.view.iter().flatten().cloned().collect();
        for (menu, tools) in [
            ("menu.file", &catalog.save),
            ("menu.file", &catalog.pdf_export),
            ("menu.file", &catalog.file),
            ("menu.edit", &catalog.edit),
            ("sidebar.pages", &catalog.page),
            ("menu.view", &catalog.sidebar),
            ("menu.view", &view),
            ("mobile.annotate", &catalog.annotate),
            ("toolbar.scanAndOcr", &catalog.scan),
            ("menu.window", &catalog.workspace),
        ] {
            let tools = tools.iter().map(|tool| tool.item.clone().into()).collect();
            add(&mut found, &text(cx, menu).into(), tools, strings);
        }
        found
    }

    /// Wide-window ordinary `…` menu: only commands not currently offered in the
    /// toolbar (determined by [`Viewer::toolbar_state`]), paired with what
    /// "Search tools" looks through.
    fn more_tools_wide_menu(
        &self,
        window: &Window,
        cx: &App,
    ) -> (Vec<ui::MenuEntry<Choice>>, Vec<Findable>) {
        let focus = self.focus_state(window, cx);
        let toolbar = self.toolbar_state(ui::content_size(window).width, focus, window, cx);
        let catalog = self.more_tools_catalog(false, window, cx);
        let findable = self.findable(&catalog, window, cx);
        let keep = |tools: Vec<Tool>| -> Vec<Tool> {
            tools
                .into_iter()
                .filter(|tool| !tool_shown_in_toolbar(tool, &toolbar))
                .collect()
        };

        if !catalog.has_document {
            let entries: Vec<ui::MenuEntry<Choice>> = keep(catalog.workspace)
                .into_iter()
                .map(|tool| ui::MenuEntry::Item(tool.item))
                .collect();
            return (entries, findable);
        }

        let (workspace_top, workspace_edge): (Vec<Tool>, Vec<Tool>) = catalog
            .workspace
            .into_iter()
            .filter(|tool| !tool_shown_in_toolbar(tool, &toolbar))
            .partition(|tool| {
                matches!(
                    tool.item.value,
                    Choice::Command {
                        action: Action::Reader(Command::OpenFile) | Action::CombineFiles,
                        ..
                    }
                )
            });

        let mut top_group = Vec::new();
        top_group.extend(workspace_top);
        top_group.extend(keep(catalog.pdf_export));
        top_group.extend(keep(catalog.save));
        top_group.extend(keep(catalog.sidebar));

        let submenu =
            |label_key: &'static str, icon: &'static str, rows: Vec<ui::MenuEntry<Choice>>| {
                (!rows.is_empty()).then(|| ui::MenuEntry::Submenu {
                    label: text(cx, label_key).into(),
                    icon: Some(icon),
                    disabled: false,
                    entries: rows,
                })
            };

        let mut submenus = Vec::new();
        submenus.extend(submenu(
            "mobile.annotate",
            "ph:pen-nib",
            menu_entries_from_sets(vec![keep(catalog.annotate)]),
        ));
        submenus.extend(submenu(
            "toolbar.scanAndOcr",
            crate::shell::icons::SCAN_TEXT,
            menu_entries_from_sets(vec![keep(catalog.scan)]),
        ));
        submenus.extend(submenu(
            "menu.file",
            "ph:file",
            menu_entries_from_sets(vec![keep(catalog.file)]),
        ));
        submenus.extend(submenu(
            "menu.edit",
            "ph:pencil-simple-line",
            menu_entries_from_sets(vec![keep(catalog.edit)]),
        ));
        submenus.extend(submenu(
            "sidebar.pages",
            "ph:files",
            menu_entries_from_sets(vec![keep(catalog.page)]),
        ));
        submenus.extend(submenu(
            "menu.view",
            "ph:eye",
            menu_entries_from_sets(catalog.view.into_iter().map(keep).collect()),
        ));

        let mut entries: Vec<ui::MenuEntry<Choice>> = Vec::new();
        let push_section = |out: &mut Vec<ui::MenuEntry<Choice>>,
                            section: Vec<ui::MenuEntry<Choice>>| {
            if section.is_empty() {
                return;
            }
            if !out.is_empty() {
                out.push(ui::MenuEntry::Separator);
            }
            out.extend(section);
        };
        push_section(
            &mut entries,
            top_group
                .into_iter()
                .map(|tool| ui::MenuEntry::Item(tool.item))
                .collect(),
        );
        push_section(&mut entries, submenus);
        push_section(
            &mut entries,
            workspace_edge
                .into_iter()
                .map(|tool| ui::MenuEntry::Item(tool.item))
                .collect(),
        );

        (entries, findable)
    }

    /// The compact sheet's sections, as Stable's `CompactTaskMenu` builds them for the reader in
    /// front, and what its search looks through.
    fn more_tools_contents(&self, window: &Window, cx: &App) -> (Vec<Node>, Vec<Findable>) {
        let catalog = self.more_tools_catalog(true, window, cx);
        let findable = self.findable(&catalog, window, cx);
        if !catalog.has_document {
            return (
                catalog.workspace.into_iter().map(Node::Tool).collect(),
                findable,
            );
        }

        let mut save = catalog.save;
        save.extend(catalog.pdf_export);
        let section = |label: &'static str, icon, rows: Vec<Node>| {
            (!rows.is_empty()).then(|| Node::Section {
                label: text(cx, label),
                icon,
                rows,
            })
        };
        let sections = [
            section("menu.file", "ph:file", nodes(vec![catalog.file])),
            section(
                "menu.edit",
                "ph:pencil-simple-line",
                nodes(vec![catalog.edit]),
            ),
            section("sidebar.pages", "ph:files", nodes(vec![catalog.page])),
            section("menu.view", "ph:eye", nodes(catalog.view)),
        ];

        let split = (catalog.workspace.into_iter())
            .filter(|tool| matches!(tool.item.value, Choice::SplitView));
        let mut primary: Vec<Node> = (catalog.sidebar.into_iter().chain(split))
            .map(Node::Tool)
            .collect();
        if !catalog.annotate.is_empty() {
            primary.push(Node::Annotate {
                label: text(cx, "mobile.annotate"),
                disabled: catalog.annotate.iter().all(|tool| tool.item.disabled),
            });
        }
        let mut scan_rows: Vec<Node> = catalog.scan.into_iter().map(Node::Tool).collect();
        if !scan_rows.is_empty() {
            scan_rows.insert(0, Node::Heading(text(cx, "toolbar.scanAndOcr")));
        }
        let mut root = Vec::new();
        for rows in [
            save.into_iter().map(Node::Tool).collect(),
            primary,
            scan_rows,
            sections.into_iter().flatten().collect(),
        ] {
            if rows.is_empty() {
                continue;
            }
            if !root.is_empty() {
                root.push(Node::Separator);
            }
            root.extend(rows);
        }

        (root, findable)
    }

    fn more_tools_document_summary(&self, cx: &App) -> (Option<String>, Option<String>) {
        if self.document.is_none() {
            return (None, None);
        }
        let title = self.title(cx);
        let strings = &cx.global::<Settings>().active.strings;
        let mut parts = Vec::new();
        let total = self.pages().len();
        if total > 0 {
            parts.push(
                strings
                    .text("mobile.pageProgress")
                    .replace("{current}", &self.page.max(1).to_string())
                    .replace("{total}", &total.to_string()),
            );
        }
        if let Some(bytes) = self.document_file_bytes() {
            parts.push(
                strings
                    .text("status.fileSizeValue")
                    .replace("{size}", &strings.format_bytes(bytes)),
            );
        }
        let zoom_pct = self.zoom_percent();
        if zoom_pct > 0 {
            parts.push(
                strings
                    .text("scanCleanup.preview.zoomValue")
                    .replace("{zoom}", &zoom_pct.to_string()),
            );
        }
        let details = (!parts.is_empty()).then(|| parts.join(" · "));
        (Some(title), details)
    }

    /// Runs the highlighted (or first enabled) list row directly from search,
    /// matching the wide searchable `…` menu.
    fn more_tools_commit_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = {
            let Some(dialog) = &self.controls.dialog else {
                return;
            };
            let Panel::MoreTools(sheet) = &dialog.panel else {
                return;
            };
            let rows = sheet.rows();
            let enabled = MoreToolsDialog::enabled_indices(&rows);
            enabled
                .contains(&dialog.selected)
                .then_some(dialog.selected)
                .or_else(|| enabled.first().copied())
        };
        if let Some(target) = target {
            self.more_tools_activate_row(target, window, cx);
        }
    }

    /// Moves focus from the search input into the first or last enabled list
    /// row without executing any command.
    fn more_tools_focus_list(&mut self, last: bool, window: &mut Window, cx: &mut Context<Self>) {
        let dialog_focus = {
            let Some(dialog) = &mut self.controls.dialog else {
                return;
            };
            let Panel::MoreTools(sheet) = &mut dialog.panel else {
                return;
            };
            let rows = sheet.rows();
            let enabled = MoreToolsDialog::enabled_indices(&rows);
            let Some(&target) = (if last {
                enabled.last()
            } else {
                // The first result has the mark while the reader types.
                (enabled.get(usize::from(sheet.filtering()))).or(enabled.first())
            }) else {
                return;
            };
            dialog.selected = target;
            sheet.list_scroll.scroll_to_item(target);
            dialog.focus.clone()
        };
        window.focus(&dialog_focus, cx);
        cx.notify();
    }

    /// Escape while inside the search input clears an active filter first, or
    /// closes the sheet if the filter is already empty.
    fn more_tools_cancel_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let clear_target = {
            let Some(dialog) = &self.controls.dialog else {
                return;
            };
            let Panel::MoreTools(sheet) = &dialog.panel else {
                return;
            };
            sheet.filtering().then(|| sheet.search.clone())
        };
        if let Some(search) = clear_target {
            search.update(cx, |s, cx| s.clear(window, cx));
        } else {
            self.dismiss(window, cx);
        }
    }

    pub(super) fn more_tools_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.controls.dialog else {
            return;
        };
        let Panel::MoreTools(sheet) = &mut dialog.panel else {
            return;
        };
        if let Some(frame) = sheet.path.pop() {
            dialog.selected = frame.saved_selected;
            sheet.list_scroll.scroll_to_item(dialog.selected);
            let focus = dialog.focus.clone();
            window.focus(&focus, cx);
            cx.notify();
        } else {
            self.dismiss(window, cx);
        }
    }

    pub(super) fn more_tools_activate_row(
        &mut self,
        row_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = {
            let Some(dialog) = &mut self.controls.dialog else {
                return;
            };
            let Panel::MoreTools(sheet) = &mut dialog.panel else {
                return;
            };
            let rows = sheet.rows();
            match rows.get(row_index) {
                Some(DisplayRow::Action {
                    label,
                    disabled: false,
                    target,
                    ..
                }) => Some((label.clone(), target.clone())),
                _ => None,
            }
        };
        let Some((label, target)) = action else {
            return;
        };
        match target {
            RowTarget::Annotate => {
                self.controls.dialog = None;
                window.focus(&self.focus, cx);
                self.open_command_menu(
                    super::ANNOTATE_MENU,
                    "toolbar-annotate",
                    "mobile.annotate",
                    window,
                    cx,
                );
                cx.notify();
            }
            RowTarget::Submenu(submenu_index) => {
                let focus = {
                    let Some(dialog) = &mut self.controls.dialog else {
                        return;
                    };
                    let Panel::MoreTools(sheet) = &mut dialog.panel else {
                        return;
                    };
                    sheet.path.push(SectionFrame {
                        index: submenu_index,
                        label,
                        saved_selected: row_index,
                    });
                    let next_rows = sheet.rows();
                    dialog.selected = MoreToolsDialog::enabled_indices(&next_rows)
                        .first()
                        .copied()
                        .unwrap_or(0);
                    sheet.list_scroll.scroll_to_item(0);
                    dialog.focus.clone()
                };
                window.focus(&focus, cx);
                cx.notify();
            }
            RowTarget::Choice(choice) => {
                // Close the sheet without restoring focus to the `…` trigger
                // button, so commands like Find or dialogs keep their focus.
                self.controls.dialog = None;
                window.focus(&self.focus, cx);
                self.chosen(choice, window, cx);
                cx.notify();
            }
        }
    }

    pub(super) fn more_tools_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        let plain = !m.control && !m.platform && !m.alt && !m.shift && !m.function;

        let (search_entity, search_focused, in_section, filtering) = {
            let Some(dialog) = &self.controls.dialog else {
                return false;
            };
            let Panel::MoreTools(sheet) = &dialog.panel else {
                return false;
            };
            let sf = sheet
                .search
                .read(cx)
                .field()
                .focus_handle(cx)
                .is_focused(window);
            (
                sheet.search.clone(),
                sf,
                !sheet.path.is_empty(),
                sheet.filtering(),
            )
        };

        if search_focused {
            if key == "escape" && plain {
                self.more_tools_cancel_search(window, cx);
                return true;
            }
            if matches!(key, "down" | "end") && plain && !event.is_held {
                self.more_tools_focus_list(key == "end", window, cx);
                return true;
            }
            if key == "enter" && plain && !event.is_held {
                self.more_tools_commit_search(window, cx);
                return true;
            }
            if key == "tab" && !m.control && !m.platform && !m.alt && !m.function {
                self.more_tools_focus_list(m.shift, window, cx);
                return true;
            }
            return false;
        }

        if key == "escape" && plain {
            if in_section {
                self.more_tools_back(window, cx);
            } else if filtering {
                search_entity.update(cx, |s, cx| s.clear(window, cx));
            } else {
                self.dismiss(window, cx);
            }
            return true;
        }
        if key == "left" && plain && in_section {
            self.more_tools_back(window, cx);
            return true;
        }
        if key == "/" && plain && !in_section {
            let focus = search_entity.read(cx).field().focus_handle(cx);
            window.focus(&focus, cx);
            cx.notify();
            return true;
        }

        let Some(dialog) = &mut self.controls.dialog else {
            return true;
        };
        let Panel::MoreTools(sheet) = &dialog.panel else {
            return true;
        };
        let rows = sheet.rows();
        let enabled = MoreToolsDialog::enabled_indices(&rows);
        let selected = dialog.selected;

        match key {
            "right" if plain => {
                if matches!(
                    rows.get(selected),
                    Some(DisplayRow::Action {
                        disabled: false,
                        target: RowTarget::Submenu(_),
                        ..
                    })
                ) {
                    self.more_tools_activate_row(selected, window, cx);
                }
            }
            "enter" | "space" if plain && !event.is_held => {
                if enabled.contains(&selected) {
                    self.more_tools_activate_row(selected, window, cx);
                }
            }
            "home" if plain => {
                if let Some(&first) = enabled.first() {
                    dialog.selected = first;
                    sheet.list_scroll.scroll_to_item(first);
                    cx.notify();
                }
            }
            "end" if plain => {
                if let Some(&last) = enabled.last() {
                    dialog.selected = last;
                    sheet.list_scroll.scroll_to_item(last);
                    cx.notify();
                }
            }
            "up" | "down" | "tab" if !enabled.is_empty() => {
                let back = key == "up" || (key == "tab" && m.shift);
                let pos = enabled.iter().position(|&i| i == selected);
                // The search stands before the first row and after the last one.
                let wraps = key == "tab" && pos == Some(if back { 0 } else { enabled.len() - 1 });
                if !in_section && (wraps || (key == "up" && pos == Some(0))) {
                    let focus = search_entity.read(cx).field().focus_handle(cx);
                    window.focus(&focus, cx);
                    cx.notify();
                    return true;
                }
                let by = if back { -1 } else { 1 };
                if let Some(next) = evb_ui::step(pos, enabled.len(), by) {
                    dialog.selected = enabled[next];
                    sheet.list_scroll.scroll_to_item(dialog.selected);
                    cx.notify();
                }
            }
            _ => {}
        }
        true
    }

    pub(super) fn more_tools_overlay(
        &self,
        dialog: &Dialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Panel::MoreTools(sheet) = &dialog.panel else {
            unreachable!();
        };
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = Look::of(cx).scale(window);
        let strings = &active.strings;
        let in_section = !sheet.path.is_empty();
        let filtering = sheet.filtering();
        let rows = sheet.rows();
        let result_count = rows
            .iter()
            .filter(|row| matches!(row, DisplayRow::Action { .. }))
            .count();
        let title = sheet.title(cx);
        let dismiss_label = if in_section {
            text(cx, "common.back")
        } else {
            text(cx, "common.close")
        };

        let dismiss_viewer = cx.entity().downgrade();
        let viewport = window.viewport_size();
        let compact = f32::from(ui::content_size(window).width) <= COMPACT_WIDTH;
        let modal = ui::Dialog::new(&dialog.focus, title.clone())
            .width(SHEET_WIDTH)
            .fullscreen(compact)
            .flush_body()
            .keyboard(false)
            .close_ring(false)
            .on_dismiss(dismiss_label, move |window, cx| {
                let _ = dismiss_viewer.update(cx, |viewer, cx| viewer.dismiss(window, cx));
            })
            .when(in_section, |modal| {
                let viewer = cx.entity().downgrade();
                modal.on_back(move |window, cx| {
                    let _ = viewer.update(cx, |viewer, cx| viewer.more_tools_back(window, cx));
                })
            });

        // Stable's inset of rows from their list, and of the list from the dialog's edges
        // (its scrollbar gutter, which the narrow sheet has none of).
        let inset = px(if compact {
            tokens::COMPACT_PAGE_INSET
        } else {
            tokens::SPACE_16XL
        } * scale);
        let edge = px(if compact {
            0.0
        } else {
            (tokens::SCROLLBAR_SIZE + tokens::SPACE_XS) * scale
        });
        let mut body = div().flex().flex_col().flex_1().min_h_0().px(edge);
        let (row_height, text_size, icon_size, gap) = if compact {
            (
                tokens::COMPACT_LIST_ROW_HEIGHT,
                tokens::FONT_SIZE_BASE,
                tokens::COMPACT_TOPBAR_ICON_SIZE,
                tokens::COMPACT_PAGE_INSET,
            )
        } else {
            (
                tokens::CONTROL_HEIGHT_SM,
                tokens::TEXT_SIZE_BODY,
                tokens::TOOLBAR_ICON_SIZE,
                tokens::SPACE_9XL,
            )
        };

        if !in_section {
            let placeholder = strings.text("mobile.searchTools").to_owned();
            let clear_label = strings.text("search.clearSearchLabel").to_owned();
            let down_field = sheet.search.read(cx).field().clone();
            let end_field = down_field.clone();
            body = body.child(
                div()
                    .flex_none()
                    .w_full()
                    .px(inset)
                    .pt(px(tokens::SPACE_3XL * scale))
                    .capture_action(cx.listener(move |viewer, _: &Down, window, cx| {
                        if !down_field.read(cx).is_composing() {
                            cx.stop_propagation();
                            viewer.more_tools_focus_list(false, window, cx);
                        }
                    }))
                    .capture_action(cx.listener(move |viewer, _: &End, window, cx| {
                        if !end_field.read(cx).is_composing() {
                            cx.stop_propagation();
                            viewer.more_tools_focus_list(true, window, cx);
                        }
                    }))
                    .on_action(cx.listener(|viewer, _: &CommitSearch, window, cx| {
                        cx.stop_propagation();
                        viewer.more_tools_commit_search(window, cx);
                    }))
                    .on_action(cx.listener(|viewer, _: &CancelSearch, window, cx| {
                        cx.stop_propagation();
                        viewer.more_tools_cancel_search(window, cx);
                    }))
                    .child(
                        ui::search_field(
                            &sheet.search,
                            "more-tools-search",
                            placeholder,
                            clear_label,
                            cx,
                        )
                        .touch(compact),
                    ),
            );
        }

        if filtering && result_count == 0 {
            let empty_text = strings.text("searchResults.noResults").to_owned();
            body = body.child(
                div()
                    .id("more-tools-empty")
                    .message(Voice::Status, empty_text.clone())
                    .flex()
                    .items_center()
                    .mt(ui::focus_ring_bleed(scale))
                    .min_h(px(row_height * scale))
                    .px(inset)
                    .text_size(px(text_size * scale))
                    .text_color(theme.muted)
                    .child(empty_text),
            );
            return modal.child(body).into_any_element();
        }

        // Read out, not drawn: a drawn count would push the list down as the reader types.
        if filtering {
            let status_text = strings
                .text("mobile.toolResults")
                .replace("{count}", &result_count.to_string());
            body = body.child(
                div()
                    .id("more-tools-status")
                    .message(Voice::Status, status_text)
                    .h(px(0.0)),
            );
        }

        // Name and details share a line when wide and stack when narrow.
        // In a short window they would leave the list less than one row.
        let short = viewport.height < px(SUMMARY_MIN_HEIGHT * scale);
        let summary = (!in_section && !filtering && !short)
            .then_some(sheet.document_title.as_ref())
            .flatten()
            .map(|doc_title| {
                let (title_size, details_size) = if compact {
                    (tokens::FONT_SIZE_BASE, tokens::FONT_SIZE_BASE)
                } else {
                    (tokens::TEXT_SIZE_BODY_SM, tokens::TEXT_SIZE_META)
                };
                div()
                    .flex_none()
                    .flex()
                    .map(|summary| {
                        if compact {
                            summary
                                .flex_col()
                                .gap(px(tokens::SPACE_XS * scale))
                                .pt(px(tokens::SPACE_12XL * scale))
                                .pb(px(tokens::SPACE_12XL * scale))
                        } else {
                            summary
                                .flex_wrap()
                                .items_baseline()
                                .justify_between()
                                .gap(px(tokens::SPACE_3XL * scale))
                                .pt(px(tokens::SPACE_12XL * scale))
                                .pb(px(tokens::SPACE_3XL * scale))
                        }
                    })
                    .px(inset)
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(title_size * scale))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .truncate()
                            .child(doc_title.clone()),
                    )
                    .when_some(sheet.document_details.clone(), |row, details| {
                        row.child(
                            div()
                                .flex_none()
                                .text_size(px(details_size * scale))
                                .text_color(theme.muted)
                                .child(details),
                        )
                    })
            });

        let has_icons = rows
            .iter()
            .any(|row| matches!(row, DisplayRow::Action { icon: Some(_), .. }));
        let list_focused = dialog.focus.is_focused(window);
        let mut list = div()
            .id("more-tools-list")
            .debug_selector(|| "more-tools-list".into())
            .role(Role::Menu)
            .aria_label(title)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .pt(if in_section && !compact {
                px(tokens::SPACE_3XL * scale).max(ui::focus_ring_bleed(scale))
            } else {
                ui::focus_ring_bleed(scale)
            })
            .pb(ui::focus_ring_bleed(scale));

        for (index, row) in rows.into_iter().enumerate() {
            match row {
                DisplayRow::Separator => {
                    list = list.child(
                        div()
                            .my(px(if compact {
                                tokens::SPACE_3XL
                            } else {
                                tokens::SPACE_SM
                            } * scale))
                            .flex_none()
                            .h(px(1.0))
                            .w_full()
                            .bg(theme.border),
                    );
                }
                DisplayRow::Heading(heading) => {
                    list = list.child(
                        div()
                            .px(inset)
                            .pt(px(if compact {
                                tokens::SPACE_3XL
                            } else {
                                tokens::SPACE_SM
                            } * scale))
                            .pb(px(tokens::SPACE_SM * scale))
                            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.primary)
                            .child(heading),
                    );
                }
                DisplayRow::Action {
                    id,
                    label,
                    note,
                    icon,
                    checked,
                    kind,
                    primary,
                    disabled,
                    target,
                } => {
                    let is_submenu = matches!(target, RowTarget::Submenu(_));
                    let selected =
                        (list_focused || filtering) && !disabled && dialog.selected == index;
                    let text_color = if primary { theme.primary } else { theme.text };
                    let icon_color = theme.muted;
                    let mut el = div()
                        .id(SharedString::from(format!("more-tools-{index}-{id}")))
                        .role(match kind {
                            Kind::Plain => Role::MenuItem,
                            Kind::Check => Role::MenuItemCheckBox,
                            Kind::Radio => Role::MenuItemRadio,
                        })
                        .aria_label(label.clone())
                        .when(!note.is_empty(), |s| s.aria_description(note.clone()))
                        .when(kind != Kind::Plain, |s| {
                            s.aria_toggled(if checked {
                                Toggled::True
                            } else {
                                Toggled::False
                            })
                        })
                        .aria_selected(selected)
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(gap * scale))
                        .min_h(px(row_height * scale))
                        .px(inset)
                        .py(px(tokens::SPACE_SM * scale))
                        .rounded(px(tokens::CONTROL_RADIUS))
                        .text_size(px(text_size * scale))
                        .text_color(text_color)
                        .when(selected, |s| s.bg(theme.raised.hover))
                        .when(selected && list_focused, |s| s.aria_active_descendant())
                        .when(disabled, |s| {
                            s.opacity(tokens::OPACITY_DISABLED)
                                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                        })
                        .when(!disabled, |s| {
                            s.control_states(theme.raised, false)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    |_: &MouseDownEvent, window, _| {
                                        window.prevent_default();
                                    },
                                )
                                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                                    viewer.more_tools_activate_row(index, window, cx);
                                }))
                        });

                    if let Some(icon_name) = icon {
                        el = el.child(
                            svg()
                                .path(icon_name)
                                .size(px(icon_size * scale))
                                .flex_none()
                                .text_color(icon_color),
                        );
                    } else if has_icons {
                        el = el.child(div().size(px(icon_size * scale)).flex_none());
                    }
                    el = el.child(
                        ui::menu::label_with_note(
                            label.into(),
                            note,
                            text_size,
                            scale,
                            theme.muted,
                            window,
                        )
                        .whitespace_normal(),
                    );
                    if checked {
                        el = el.child(
                            svg()
                                .path("ph:check")
                                .size(px(tokens::CONTROL_ICON_SM * scale))
                                .flex_none()
                                .text_color(theme.primary),
                        );
                    } else if is_submenu {
                        el = el.child(
                            svg()
                                .path("ph:caret-right")
                                .size(px(tokens::CONTROL_ICON_SM * scale))
                                .flex_none()
                                .text_color(theme.muted),
                        );
                    }
                    list = list.child(el);
                }
            }
        }

        // The summary sits above the scrolling rows, which keep their own indices.
        let list = ui::scroll_area(list, &sheet.list_scroll);
        modal
            .child(body.children(summary).child(list))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::commands::{Action, Origin};

    #[test]
    fn fold_label_is_case_and_diacritic_insensitive() {
        assert_eq!(evb_ui::fold("Plus d’outils"), "plus d’outils");
        assert_eq!(evb_ui::fold("Más herramientas"), "mas herramientas");
        assert_eq!(evb_ui::fold("И\u{0306}"), evb_ui::fold("й"));
        assert_eq!(evb_ui::fold("Cafe\u{0301}"), evb_ui::fold("café"));
    }

    fn open_compact(
        name: &str,
        cx: &mut gpui::TestAppContext,
    ) -> (std::path::PathBuf, Vec<String>) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab(name, cx);
        cx.simulate_resize(gpui::size(px(600.), px(900.)));
        let rows = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
                sheet(viewer).row_ids()
            })
        });
        (dir, rows)
    }

    fn sheet(viewer: &Viewer) -> &MoreToolsDialog {
        match &viewer.controls.dialog.as_ref().unwrap().panel {
            Panel::MoreTools(sheet) => sheet,
            _ => panic!("expected MoreTools"),
        }
    }

    #[gpui::test]
    fn every_surface_shows_the_same_zoom_percent(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("zoom-percent", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.zoom = crate::viewport::Zoom::Manual(1.125);
                assert_eq!(viewer.zoom_label(), "113%");
                let (_, details) = viewer.more_tools_document_summary(cx);
                assert!(details.unwrap().ends_with("113%"));
                let german =
                    crate::shell::catalog::Strings::new(crate::shell::catalog::language("de"));
                assert_eq!(viewer.zoom_text(&german), "113\u{a0}%");
                viewer.open_zoom_popover(window, cx);
                let field = viewer.controls.zoom_popover_field().unwrap();
                assert_eq!(field.read(cx).text(), "113");
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn only_a_whiteboard_offers_add_page(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-board", cx);
        let page_tool_labels = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                view.read(cx)
                    .more_tools_catalog(false, window, cx)
                    .page
                    .into_iter()
                    .map(|tool| tool.item.label.to_string())
                    .collect::<Vec<_>>()
            })
        };
        let insert_blank = cx.read(|cx| text(cx, "pageOps.insertBlankPage"));
        let add_board = cx.read(|cx| text(cx, "annotations.addWhiteboardPage"));
        let ordinary_labels = page_tool_labels(cx);
        assert_eq!(
            ordinary_labels[0],
            cx.read(|cx| text(cx, "pageOps.insertBefore"))
        );
        assert!(ordinary_labels.contains(&insert_blank));
        assert!(!ordinary_labels.contains(&add_board));
        let board = crate::whiteboard::create_whiteboard_file(&dir).unwrap();
        view.update(cx, |viewer, cx| {
            let shared = viewer.shared().unwrap().clone();
            shared.update(cx, |shared, _| shared.set_test_destination(board));
        });
        let board_labels = page_tool_labels(cx);
        assert_eq!(board_labels[0], add_board);
        assert!(!board_labels.contains(&insert_blank));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn tab_and_shift_tab_come_back_to_the_tool_search(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-tab", cx);
        cx.simulate_resize(gpui::size(px(600.), px(900.)));
        let (search, rows) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
                let sheet = sheet(viewer);
                let rows = MoreToolsDialog::enabled_indices(&sheet.rows()).len();
                (sheet.search.read(cx).field().focus_handle(cx), rows)
            })
        });
        for keys in ["tab", "shift-tab"] {
            for step in 1..=rows + 1 {
                cx.update(|window, cx| window.draw(cx).clear(cx));
                cx.simulate_keystrokes(keys);
                assert_eq!(
                    cx.update(|window, _| search.is_focused(window)),
                    step == rows + 1,
                    "{keys} step {step}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn compact_sheet_keeps_stables_groups_and_takes_full_height_without_sliver_scroll(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, rows) = open_compact("more-tools-open", cx);
        assert_eq!(
            rows,
            [
                // Compact mode keeps the full sheet because the toolbar hides everything.
                "cmd:save",
                "cmd:save-as",
                "cmd:export-pdf",
                "cmd:toggle-sidebar",
                "annotate",
                "cmd:scan-cleanup",
                "cmd:ocr",
                "cmd:toggle-text-review",
                "section:12",
                "section:13",
                "section:14",
                "section:15",
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn compact_sheet_fills_narrow_window_and_scrolls_only_when_short(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-compact", cx);
        cx.simulate_resize(gpui::size(px(600.), px(1200.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        let list = cx
            .debug_bounds("more-tools-list")
            .expect("compact sheet list is drawn");
        assert!(list.bottom() <= px(1200.), "{list:?}");
        let max_scroll = cx.read(|cx| sheet(view.read(cx)).list_scroll.max_offset().y);
        assert_eq!(
            max_scroll,
            px(0.),
            "compact sheet in a tall window must not scroll by a sliver"
        );

        // A 1366x768 screen at 300 %.
        cx.simulate_resize(gpui::size(px(455.), px(230.)));
        cx.run_until_parked();
        let list = cx.debug_bounds("more-tools-list").unwrap();
        assert!(
            list.size.height >= px(2. * tokens::COMPACT_LIST_ROW_HEIGHT),
            "a short window must show two tools at once: {list:?}"
        );

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(view.read(cx).controls.dialog_kind(), None));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn more_tools_sheet_follows_window_width_when_widened_and_narrowed(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("more-tools-resize-width", cx);
        cx.simulate_resize(gpui::size(px(600.), px(900.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Compact width: sheet fills the window.
        let narrow = cx
            .debug_bounds("more-tools-list")
            .expect("compact sheet list is drawn");
        assert!(
            narrow.size.width >= px(580.),
            "narrow sheet should fill the 600 px window, got {narrow:?}"
        );

        // Widening past COMPACT_WIDTH: sheet shrinks to SHEET_WIDTH instead of staying full width.
        cx.simulate_resize(gpui::size(px(1200.), px(900.)));
        cx.refresh().unwrap();
        cx.run_until_parked();
        let widened = cx
            .debug_bounds("more-tools-list")
            .expect("sheet remains open after widening");
        assert!(
            widened.size.width <= px(SHEET_WIDTH),
            "widened window must not leave a full-width sheet, got {widened:?}"
        );

        // Narrowing back restores the full-width compact sheet.
        cx.simulate_resize(gpui::size(px(600.), px(900.)));
        cx.refresh().unwrap();
        cx.run_until_parked();
        let narrow_again = cx
            .debug_bounds("more-tools-list")
            .expect("sheet remains open after narrowing back");
        assert!(
            narrow_again.size.width >= px(580.),
            "narrowing back must restore full-width compact sheet, got {narrow_again:?}"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn wide_more_tools_opens_ordinary_menu_without_toolbar_duplicates_and_without_sliver(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-wide", cx);
        // Wide enough for Pages to sit on the bar even with the test monospace font.
        cx.simulate_resize(gpui::size(px(1600.), px(900.)));
        cx.refresh().unwrap();
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Must open an ordinary anchored menu, NOT a dimmed modal dialog.
        let wide_pages_on_bar = cx.debug_bounds("toolbar-pages").is_some();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.controls.dialog_kind(), None);
            assert!(viewer.menu_opened_by("menu", cx));
            let (menu, _) = viewer.controls.menu.as_ref().unwrap();
            let labels = menu.read(cx).active_row_labels(cx);
            assert_eq!(
                labels,
                vec![
                    "Open File…",
                    "Combine Files to PDF…",
                    "Export PDF…",
                    "File >",
                    "View >",
                ],
                "wide PDF menu must be short, ordered, and free of toolbar duplicates"
            );
            assert!(
                matches!(
                    viewer.controls.choice("export-pdf", cx),
                    Some(Choice::Command { pages: None, .. })
                ),
                "Menus do not pre-fill Export PDF pages"
            );
            assert!(
                viewer
                    .command_targets(Action::ExportPdf, Origin::Menu, None)
                    .pages
                    .is_empty(),
                "A current page alone must not limit Export PDF"
            );
            // None of the commands already on the toolbar may appear in the top-level menu or submenus.
            let choices = viewer.controls.choices(cx);
            for dup in [
                "save",
                "save-as",
                "toggle-sidebar",
                "find",
                "print",
                "undo",
                "redo",
                "scan-cleanup",
                "ocr",
                "toggle-text-review",
                "settings",
                "fullscreen",
                "fit-width",
                "fit-height",
                "continuous-scroll",
                "first-page",
                "last-page",
            ] {
                assert!(
                    !choices.contains(&dup),
                    "toolbar command {dup} must not be duplicated in wide ... menu: {choices:?}"
                );
            }
            assert_eq!(
                menu.read(cx).scroll_max_offset(cx),
                Some(px(0.)),
                "wide ... menu in a tall window must not scroll by a sliver"
            );
        });

        // Search tools inside the ordinary menu still finds toolbar commands (including spaces).
        let before_continuous = cx.read(|cx| view.read(cx).continuous);
        cx.simulate_input("Continuous Scroll");
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            let (menu, _) = viewer.controls.menu.as_ref().unwrap();
            let active = menu.read(cx).active_values(cx);
            assert!(
                matches!(
                    active.first(),
                    Some(Choice::Command {
                        action: Action::Reader(Command::ContinuousScroll),
                        ..
                    })
                ),
                "Search tools must find toolbar commands too: {active:?}"
            );
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(!view.read(cx).menu_open(cx));
            assert_ne!(view.read(cx).continuous, before_continuous);
        });

        // Reopen and verify Tab closes the menu.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).menu_open(cx)));
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        assert!(!cx.read(|cx| view.read(cx).menu_open(cx)));

        // What the `…` menu leaves to the Pages button is all there.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_command_menu(
                    super::super::PAGES_MENU,
                    "toolbar-pages",
                    "sidebar.pages",
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            let (menu, _) = viewer.controls.menu.as_ref().unwrap();
            let shown = menu.read(cx).active_row_labels(cx);
            for tool in viewer.more_tools_catalog(false, window, cx).page {
                assert!(
                    shown.contains(&tool.item.label.to_string()),
                    "{} is missing in {shown:?}",
                    tool.item.label
                );
            }
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        // At 760 px (half-screen @ 1x), Annotate, Scan & OCR and Save stay on the toolbar,
        // while Print, Settings and Fullscreen fold into the `…` menu.
        cx.simulate_resize(gpui::size(px(760.), px(900.)));
        cx.refresh().unwrap();
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        let history = ["undo", "redo"].map(|id| (id, cx.debug_bounds(id).is_some()));
        let narrow_pages_on_bar = cx.debug_bounds("toolbar-pages").is_some();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(viewer.menu_opened_by("menu", cx));
            let (menu, _) = viewer.controls.menu.as_ref().unwrap();
            let labels = menu.read(cx).active_row_labels(cx);
            assert_eq!(
                (
                    wide_pages_on_bar,
                    narrow_pages_on_bar,
                    labels.iter().any(|l| l == "Pages >"),
                ),
                (true, false, true),
                "Pages must sit on the toolbar at 1600 px and move to overflow at 760 px: {labels:?}"
            );
            assert!(
                !labels.iter().any(|l| l == "Annotate >"),
                "Annotate stays on the toolbar at 760 px: {labels:?}"
            );
            assert!(
                !labels.iter().any(|l| l == "Scan & OCR >"),
                "Scan & OCR stays on the toolbar at 760 px: {labels:?}"
            );
            // The diagnostic command list omits disabled items. A new document
            // must still show both grey actions, in Edit or on the bar.
            let (entries, _) = viewer.more_tools_wide_menu(window, cx);
            let edit = entries.iter().find_map(|entry| match entry {
                ui::MenuEntry::Submenu { label, entries, .. } if label.as_ref() == "Edit" => {
                    Some(entries)
                }
                _ => None,
            });
            assert_eq!(edit.is_some(), labels.iter().any(|l| l == "Edit >"));
            for (command, on_bar) in history {
                let in_edit = edit.is_some_and(|rows| {
                    rows.iter().any(|row| {
                        matches!(row, ui::MenuEntry::Item(item) if item.value.name() == command)
                    })
                });
                assert_ne!(
                    on_bar, in_edit,
                    "{command} must be on the bar or in Edit exactly once: {labels:?}"
                );
            }
            assert!(
                labels.iter().any(|l| l == "Settings"),
                "collapsed Settings must appear in ... menu: {labels:?}"
            );
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        // Below the tasks icon threshold (650 px @ 1.25x, above the 640 px compact sheet
        // cutoff), Annotate, Scan & OCR and Save/Save As fold into the wide `…` menu.
        cx.update(|_, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(Some(1.25));
        });
        cx.simulate_resize(gpui::size(px(650.), px(900.)));
        cx.refresh().unwrap();
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.menu_opened_by("menu", cx));
            let (menu, _) = viewer.controls.menu.as_ref().unwrap();
            let labels = menu.read(cx).active_row_labels(cx);
            assert!(
                labels.iter().any(|l| l == "Annotate >"),
                "collapsed Annotate must appear in ... menu: {labels:?}"
            );
            assert!(
                labels.iter().any(|l| l == "Scan & OCR >"),
                "collapsed Scan & OCR must appear in ... menu: {labels:?}"
            );
            assert!(
                labels.iter().any(|l| l == "Save As…"),
                "collapsed Save As must appear in ... menu: {labels:?}"
            );
        });
        cx.update(|_, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(None);
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn wide_more_tools_on_start_page_and_djvu_omits_toolbar_and_pdf_only_items(
        cx: &mut gpui::TestAppContext,
    ) {
        // 1. Start page: only Open File… and Combine Files to PDF… (Settings is in the toolbar).
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("more-tools-start", cx);
        cx.simulate_resize(gpui::size(px(1440.), px(900.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                cx.notify();
            });
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, cx| {
                viewer.dispatch(Action::Menu, Origin::Toolbar, None, window, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.menu_opened_by("menu", cx));
            let (menu, _) = viewer.controls.menu.as_ref().unwrap();
            assert_eq!(
                menu.read(cx).active_row_labels(cx),
                vec!["Open File…", "Combine Files to PDF…"]
            );
        });
        // Search tools on Start page still finds Settings (which is in the toolbar).
        cx.simulate_input("Settings");
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            let (menu, _) = viewer.controls.menu.as_ref().unwrap();
            assert!(
                menu.read(cx).active_values(cx).iter().any(|c| matches!(
                    c,
                    Choice::Command {
                        action: Action::Reader(Command::Settings),
                        ..
                    }
                )),
                "Start page Search tools must still find Settings"
            );
        });
        cx.simulate_keystrokes("escape escape");
        cx.run_until_parked();

        // 2. DjVu document: includes Convert to PDF..., File >, View >; omits Pages > and Edit >.
        let (dir_djvu, view_djvu, cx) =
            crate::viewport::tab::tests::uneditable_tab("more-tools-djvu", cx);
        cx.simulate_resize(gpui::size(px(1440.), px(900.)));
        cx.update(|window, cx| {
            view_djvu.update(cx, |viewer, cx| {
                viewer.become_djvu_for_test(cx);
            });
            window.draw(cx).clear(cx);
            view_djvu.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view_djvu.read(cx);
            assert!(viewer.menu_opened_by("menu", cx));
            let (menu, _) = viewer.controls.menu.as_ref().unwrap();
            let labels = menu.read(cx).active_row_labels(cx);
            assert_eq!(
                labels,
                vec![
                    "Open File…",
                    "Combine Files to PDF…",
                    "Convert to PDF…",
                    "File >",
                    "View >",
                ],
                "wide DjVu menu: {labels:?}"
            );
            assert_eq!(menu.read(cx).scroll_max_offset(cx), Some(px(0.)));
        });

        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(dir_djvu);
    }

    #[gpui::test]
    fn page_tools_act_on_the_current_page_but_delete_needs_a_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-pages", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let count = viewer.pages().len();
                assert!(count > 1);
                for (selected, expected) in [
                    (0, [false, false, false, true]),
                    (1, [false, false, false, false]),
                    (count, [false, false, false, true]),
                ] {
                    viewer.rail.selection.set(1..=selected);
                    let tools = viewer.more_tools_catalog(false, window, cx).page;
                    let disabled = [
                        Action::RotatePagesClockwise,
                        Action::RotatePagesCounterclockwise,
                        Action::ExtractPages,
                        Action::DeletePages,
                    ]
                    .map(|action| {
                        (tools
                            .iter()
                            .find(|tool| tool.item.value.action() == Some(action)))
                        .expect("page command is present")
                        .item
                        .disabled
                    });
                    assert_eq!(disabled, expected, "{selected} selected pages");
                    let crop_pages = tools
                        .iter()
                        .find_map(|tool| match &tool.item.value {
                            Choice::Command {
                                action: Action::Reader(Command::Crop),
                                origin,
                                pages,
                                ..
                            } => Some(
                                viewer
                                    .command_targets(
                                        Action::Reader(Command::Crop),
                                        *origin,
                                        pages.clone(),
                                    )
                                    .pages,
                            ),
                            _ => None,
                        })
                        .expect("Crop is present");
                    assert_eq!(crop_pages, (0..selected as u32).collect::<Vec<_>>());
                }
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn plain_words_find_commands(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-words", cx);
        cx.simulate_resize(gpui::size(px(600.), px(900.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        for (words, first) in [
            ("recognize", "cmd:ocr"),
            ("ocr", "cmd:ocr"),
            ("docx", "cmd:export-docx"),
            ("scan", "cmd:scan-cleanup"),
        ] {
            cx.update(|window, cx| {
                let search = sheet(view.read(cx)).search.clone();
                search.update(cx, |search, cx| search.clear(window, cx));
            });
            cx.simulate_input(words);
            cx.run_until_parked();
            let rows = cx.update(|_, cx| sheet(view.read(cx)).row_ids());
            assert_eq!(
                rows.first().map(String::as_str),
                Some(first),
                "{words}: {rows:?}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn more_tools_search_ranks_direct_matches_and_runs_exact_menu_command(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-search", cx);
        cx.simulate_resize(gpui::size(px(600.), px(900.)));
        let before_continuous = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                let before = viewer.continuous;
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
                before
            })
        });
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Type directly into the auto-focused SearchField through real GPUI input.
        cx.simulate_input("Continuous");
        cx.run_until_parked();
        cx.refresh().unwrap();

        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                let sheet = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => sheet,
                    _ => panic!("expected MoreTools"),
                };
                assert!(
                    sheet.filtering(),
                    "typing into SearchField must activate filtering"
                );
                let ids = sheet.row_ids();
                assert_eq!(
                    ids.first().map(String::as_str),
                    Some("cmd:continuous-scroll"),
                    "direct search match should surface Continuous Scroll first: {ids:?}"
                );
            });
        });

        // Pressing Enter in the search input runs the top match immediately,
        // matching the wide searchable `…` menu.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                assert_eq!(viewer.controls.dialog_kind(), None);
                assert_ne!(
                    viewer.continuous, before_continuous,
                    "Enter in narrow More tools search must run the top match directly"
                );
            });
        });

        // Reopen, filter again, and verify Down still moves focus to the list without executing.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        let after_first = cx.read(|cx| view.read(cx).continuous);
        cx.simulate_input("Continuous Scroll");
        cx.run_until_parked();
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                assert_eq!(viewer.controls.dialog_kind(), Some("more-tools"));
                assert_eq!(viewer.continuous, after_first);
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn more_tools_submenu_drilldown_back_and_escape_clear_filter(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-drill", cx);
        cx.simulate_resize(gpui::size(px(600.), px(900.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Filter then press Escape: first Escape clears the query and keeps the sheet open.
        cx.simulate_input("zoom");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                let sheet = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => sheet,
                    _ => panic!("expected MoreTools"),
                };
                assert!(sheet.filtering(), "query must be active before Escape");
            });
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                assert_eq!(viewer.controls.dialog_kind(), Some("more-tools"));
                let sheet = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => sheet,
                    _ => panic!("expected MoreTools"),
                };
                assert!(
                    !sheet.filtering(),
                    "first Escape must clear the search query"
                );
            });
        });

        // Down moves focus from search input to the list; Up from row 0 returns to search;
        // Down again and Right drills into the first section.
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.read_with(cx, |viewer, _| {
                let dialog = viewer.controls.dialog.as_ref().unwrap();
                assert!(
                    dialog.focus.is_focused(window),
                    "Down in search input must move focus to the list"
                );
            });
        });
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.read_with(cx, |viewer, cx| {
                let sheet = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => sheet,
                    _ => panic!("expected MoreTools"),
                };
                assert!(
                    sheet
                        .search
                        .read(cx)
                        .field()
                        .focus_handle(cx)
                        .is_focused(window),
                    "Up from row 0 at root must return focus to the search input"
                );
            });
        });
        // Save is disabled. From search, pass Save As, Export PDF, Pages & Bookmarks,
        // Annotate, Clean up scan, OCR and Review text to reach File.
        cx.simulate_keystrokes("down down down down down down down down");
        cx.run_until_parked();
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                let in_section = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => !sheet.path.is_empty(),
                    _ => false,
                };
                assert!(
                    in_section,
                    "Right on a section row must drill into that section"
                );
            });
        });

        // Left returns to root and keeps the sheet open.
        cx.simulate_keystrokes("left");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                let at_root = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => sheet.path.is_empty(),
                    _ => false,
                };
                assert!(at_root, "Left inside a section must return to root");
            });
        });

        // Escape at root with empty query closes the sheet.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                assert_eq!(viewer.controls.dialog_kind(), None);
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn every_enabled_menu_command_is_found_by_its_label_and_words_come_first(
        cx: &mut gpui::TestAppContext,
    ) {
        fn items(entries: Vec<ui::MenuEntry<Choice>>) -> Vec<ui::MenuItem<Choice>> {
            (entries.into_iter())
                .flat_map(|entry| match entry {
                    ui::MenuEntry::Item(item) => vec![item],
                    ui::MenuEntry::Submenu { entries, .. } => items(entries),
                    _ => Vec::new(),
                })
                .collect()
        }
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-find", cx);
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            let (_, findable) = viewer.more_tools_wide_menu(window, cx);
            let search = Some(Action::SearchCommands);
            let menu: Vec<_> = items(viewer.app_menu_entries(window, cx))
                .into_iter()
                .filter(|item| !item.disabled && item.value.action() != search)
                .collect();
            assert!(menu.len() > 40);
            for item in menu {
                let found = find(&findable, &item.label);
                assert!(
                    found.iter().any(|row| row.label == item.label),
                    "{}",
                    item.label
                );
            }
            let labels = |query| -> Vec<String> {
                (find(&findable, query).iter())
                    .map(|row| row.label.to_string())
                    .collect()
            };
            assert_eq!(labels("tas"), ["Task Manager"]);
            let found = labels("ta");
            assert_eq!(found[0], "Task Manager");
            assert!(found.iter().any(|label| label == "New Tab"), "{found:?}");
            for query in ["t", "ta"] {
                let found = labels(query);
                assert!(!found.iter().any(|row| row.contains("Rotate")), "{found:?}");
            }
            assert!(labels("otate").iter().all(|row| row.contains("Rotate")));
            assert!(labels("annotate").iter().any(|row| row == "Highlight"));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn nothing_moves_while_the_reader_types_in_search_tools(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-still", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(800.)));
        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        let places = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let first = (cx.debug_bounds("menu-rich-row-0"))
                .or_else(|| cx.debug_bounds("menu-search-empty"));
            ["menu-rich-panel", "menu-search-header"]
                .map(|id| cx.debug_bounds(id).unwrap())
                .into_iter()
                .chain(first)
                .collect::<Vec<_>>()
        };
        let opened = places(cx);
        assert_eq!(opened.len(), 3);
        for letter in ["t", "a", "s", "k"] {
            cx.simulate_input(letter);
            assert_eq!(places(cx), opened, "after {letter}");
        }
        cx.simulate_keystrokes("escape");
        assert_eq!(places(cx), opened, "cleared");
        cx.simulate_input("qqqq");
        assert_eq!(places(cx), opened, "nothing found");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn facing_page_jumps_use_physical_edges_in_toolbar_and_search(cx: &mut gpui::TestAppContext) {
        use crate::layout::ViewMode::{Facing, FacingFirstSingle};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("facing-jumps", cx);
        cx.update(|window, _| window.activate_window());
        // The cover stands alone in FacingFirstSingle. Exercise its first pair,
        // a paired final spread, and an unpaired final page as well.
        for (mode, total, first_end, last_start, pages) in [
            (Facing, 8, 2, 7, &[1, 2, 7, 8][..]),
            (FacingFirstSingle, 7, 1, 6, &[1, 2, 3, 6, 7][..]),
            (FacingFirstSingle, 8, 1, 8, &[7, 8][..]),
        ] {
            for &page in pages {
                for search in [false, true] {
                    cx.simulate_resize(gpui::size(px(if search { 960. } else { 1440. }), px(820.)));
                    cx.update(|window, cx| {
                        view.update(cx, |viewer, cx| {
                            let doc = viewer.document.as_mut().unwrap();
                            doc.pages.resize(total, doc.pages[0]);
                            viewer.set_view_mode(mode);
                            viewer.jump(page);
                            cx.notify();
                        });
                        window.refresh();
                        window.draw(cx).clear(cx);
                    });
                    cx.run_until_parked();
                    let case = format!("{mode:?} page {page}/{total}, search={search}");
                    cx.update(|window, cx| {
                        let viewer = view.read(cx);
                        assert_eq!(viewer.page, page, "{case}");
                        let focus = viewer.focus_state(window, cx);
                        assert_eq!(
                            Action::PreviousPage.state(focus).enabled,
                            page > first_end,
                            "{case}"
                        );
                        assert_eq!(
                            Action::NextPage.state(focus).enabled,
                            page < last_start,
                            "{case}"
                        );
                    });
                    let to_first = page <= total / 2;
                    let target = if to_first { 1 } else { total };
                    let id = if to_first { "first-page" } else { "last-page" };
                    if search {
                        cx.update(|window, cx| {
                            view.update(cx, |viewer, cx| viewer.open_more_tools(window, cx));
                        });
                        cx.run_until_parked();
                        cx.read(|cx| {
                            let choices = view.read(cx).controls.choices(cx);
                            assert_eq!(choices.contains(&"first-page"), page != 1, "{case}");
                            assert_eq!(choices.contains(&"last-page"), page != total, "{case}");
                        });
                        if page == target {
                            cx.simulate_keystrokes("escape");
                        } else {
                            cx.simulate_input(if to_first { "First Page" } else { "Last Page" });
                            cx.simulate_keystrokes("enter");
                        }
                    } else {
                        let button = cx.debug_bounds(id).expect("page edge button");
                        cx.simulate_click(button.center(), gpui::Modifiers::none());
                    }
                    cx.run_until_parked();
                    assert_eq!(cx.read(|cx| view.read(cx).page), target, "{case}: {id}");
                }
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn folded_first_and_last_page_appear_in_more_tools_and_command_search(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("folded-page-edges", cx);
        // 960 px is below the 27 em `page_edges` breakpoint, so First/Last Page fold off the toolbar.
        cx.simulate_resize(gpui::size(px(960.), px(900.)));
        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("first-page").is_none() && cx.debug_bounds("last-page").is_none(),
            "First/Last page buttons must fold off the toolbar at 960 px"
        );

        // Open More tools on page 1: Last Page is enabled in its choices (First Page is disabled on page 1).
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let choices = view.read(cx).controls.choices(cx);
            assert!(
                choices.contains(&"last-page"),
                "folded Last Page must appear in More tools: {choices:?}"
            );
        });

        // Search and run "Last Page", then reopen and verify First Page is enabled and works.
        cx.simulate_input("Last Page");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.page, viewer.pages().len());
            assert!(viewer.page > 1);
        });

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::SearchCommands, Origin::Keyboard, target, window, cx);
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let choices = view.read(cx).controls.choices(cx);
            assert!(
                choices.contains(&"first-page"),
                "folded First Page must appear in More tools when past page 1: {choices:?}"
            );
        });
        cx.simulate_input("First Page");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view.read(cx).page), 1);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn search_commands_during_scan_cleanup_anchors_below_scan_toolbar(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("scan-cmd-search", cx);
        cx.simulate_resize(gpui::size(px(1200.), px(820.)));
        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        // Reader toolbar has painted, populating right-edge `"menu"` bounds.
        let stale_menu_bounds = cx.read(|cx| {
            view.read(cx)
                .buttons
                .iter()
                .find(|(id, _)| *id == "menu")
                .map(|(_, b)| *b)
                .expect("reader toolbar must record menu button bounds")
        });

        // Enter Scan Cleanup (which hides the reader toolbar and its `…` button).
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(
                    Action::Reader(Command::ScanCleanup),
                    Origin::Toolbar,
                    target,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.read(|cx| view.read(cx).scan_open()));
        let scan_bar = cx
            .debug_bounds("scan-toolbar")
            .expect("scan-toolbar must paint");

        // Open Command Search during Scan Cleanup.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::SearchCommands, Origin::Keyboard, target, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let panel = cx
            .debug_bounds("menu-rich-panel")
            .expect("command search panel must paint during Scan Cleanup");
        assert!(
            panel.top() >= scan_bar.bottom(),
            "command search ({panel:?}) must sit below scan-toolbar ({scan_bar:?})"
        );
        assert!(
            panel.right() < stale_menu_bounds.left(),
            "command search ({panel:?}) must be centered, not anchored to stale reader menu bounds ({stale_menu_bounds:?})"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn toolbar_and_more_tools_partition_every_tool_across_all_widths(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::view::{ToolbarItem, diagnostic_id};

        fn collect_menu_items(entries: &[ui::MenuEntry<Choice>], out: &mut Vec<ToolbarItem>) {
            for entry in entries {
                match entry {
                    ui::MenuEntry::Item(item) => {
                        if let Some(id) = ToolbarItem::of(&item.value)
                            && !out.contains(&id)
                        {
                            out.push(id);
                        }
                    }
                    ui::MenuEntry::Submenu { entries, .. } => collect_menu_items(entries, out),
                    _ => {}
                }
            }
        }

        fn catalog_items(catalog: &MoreToolsCatalog) -> Vec<ToolbarItem> {
            let mut out = Vec::new();
            for group in [
                &catalog.workspace,
                &catalog.save,
                &catalog.pdf_export,
                &catalog.sidebar,
                &catalog.scan,
                &catalog.file,
                &catalog.edit,
                &catalog.page,
                &catalog.annotate,
            ]
            .into_iter()
            .chain(catalog.view.iter())
            {
                for tool in group {
                    if let Some(item) = ToolbarItem::of(&tool.item.value)
                        && !out.contains(&item)
                    {
                        out.push(item);
                    }
                }
            }
            out
        }

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-partition", cx);
        view.update(cx, |viewer, _| viewer.tab.context.can_split = true);

        let mut cases: Vec<(f32, Option<f32>)> = vec![(650., Some(1.25)), (720., Some(1.25))];
        cases.extend((650..=1700).step_by(40).map(|w| (w as f32, None)));

        let mut saw_empty_bar = false;
        let mut saw_full_bar = false;
        for (width, scale_override) in cases {
            cx.update(|_, cx| {
                cx.global_mut::<Settings>()
                    .active
                    .set_scale_override_for_test(scale_override);
            });
            cx.simulate_resize(gpui::size(px(width), px(900.)));
            let (all, more_tools, bar_items, has_pages) = cx.update(|window, cx| {
                view.update(cx, |viewer, _| viewer.buttons.clear());
                window.refresh();
                window.draw(cx).clear(cx);
                let viewer = view.read(cx);
                let btns: Vec<&'static str> = viewer.buttons.iter().map(|(id, _)| *id).collect();
                let focus = viewer.focus_state(window, cx);
                let all = catalog_items(&viewer.more_tools_catalog(false, window, cx));
                let (entries, _) = viewer.more_tools_wide_menu(window, cx);
                let mut more_tools = Vec::new();
                collect_menu_items(&entries, &mut more_tools);

                // Direct toolbar buttons painted in this frame (excluding the zoom % popover display).
                let mut bar_items = Vec::new();
                for &item in &all {
                    let drawn = match item {
                        ToolbarItem::SplitView => btns.contains(&"split-view"),
                        ToolbarItem::Action(Action::Reader(Command::ActualSize)) => false,
                        ToolbarItem::Action(action) => btns.contains(&diagnostic_id(action)),
                    };
                    if drawn && !bar_items.contains(&item) {
                        bar_items.push(item);
                    }
                }
                // Actions offered by every currently painted toolbar dropdown menu.
                for (id, actions) in [
                    ("save", super::super::SAVE_MENU),
                    ("toolbar-pages", super::super::PAGES_MENU),
                    ("toolbar-annotate", super::super::ANNOTATE_MENU),
                    ("toolbar-scan-ocr", super::super::SCAN_OCR_MENU),
                ] {
                    if btns.contains(&id) {
                        let entries = viewer.command_entries(actions, focus, cx);
                        collect_menu_items(&entries, &mut bar_items);
                    }
                }
                (all, more_tools, bar_items, btns.contains(&"toolbar-pages"))
            });

            if bar_items.is_empty() {
                saw_empty_bar = true;
            }
            if has_pages {
                saw_full_bar = true;
            }

            let overlap: Vec<_> = bar_items
                .iter()
                .copied()
                .filter(|item| more_tools.contains(item))
                .collect();
            assert!(
                overlap.is_empty(),
                "width={width} scale={scale_override:?}: toolbar and More tools overlap on {overlap:?}"
            );
            let missing: Vec<_> = all
                .iter()
                .copied()
                .filter(|item| !bar_items.contains(item) && !more_tools.contains(item))
                .collect();
            assert!(
                missing.is_empty(),
                "width={width} scale={scale_override:?}: neither toolbar nor More tools offers {missing:?}"
            );
            let extra: Vec<_> = bar_items
                .iter()
                .chain(more_tools.iter())
                .copied()
                .filter(|item| !all.contains(item))
                .collect();
            assert!(
                extra.is_empty(),
                "width={width} scale={scale_override:?}: unexpected items outside catalog {extra:?}"
            );
        }
        assert!(
            saw_empty_bar,
            "sweep must cover a width with all groups folded"
        );
        assert!(
            saw_full_bar,
            "sweep must cover a width with Pages on the toolbar"
        );

        // Start page: painted right-edge controls and More tools partition workspace items too.
        cx.update(|_, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(None);
        });
        cx.simulate_resize(gpui::size(px(1440.), px(900.)));
        let (all, more_tools, bar_items) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.buttons.clear();
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                cx.notify();
            });
            window.refresh();
            window.draw(cx).clear(cx);
            let viewer = view.read(cx);
            let btns: Vec<&'static str> = viewer.buttons.iter().map(|(id, _)| *id).collect();
            let all = catalog_items(&viewer.more_tools_catalog(false, window, cx));
            let (entries, _) = viewer.more_tools_wide_menu(window, cx);
            let mut more_tools = Vec::new();
            collect_menu_items(&entries, &mut more_tools);
            let bar_items: Vec<_> = all
                .iter()
                .copied()
                .filter(|&item| match item {
                    ToolbarItem::SplitView => btns.contains(&"split-view"),
                    ToolbarItem::Action(action) => btns.contains(&diagnostic_id(action)),
                })
                .collect();
            (all, more_tools, bar_items)
        });
        for item in &all {
            assert_ne!(
                bar_items.contains(item),
                more_tools.contains(item),
                "Start page must offer {item:?} on toolbar or in More tools exactly once"
            );
        }

        let _ = std::fs::remove_dir_all(dir);
    }
}
