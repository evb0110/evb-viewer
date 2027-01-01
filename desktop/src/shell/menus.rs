//! Capability-driven native and in-window application menus (`electron/menu.ts`,
//! C4, W31, W32). One builder constructs every menu on every OS from the active
//! window's focus snapshot, and `matches` prevents unnecessary menu replacements
//! so M24's guarantee of one live menu set holds.
use super::{
    catalog::{Command, Strings},
    commands::{self, Action, Focus},
};
use crate::{field, layout::ViewMode};
use gpui::{Menu, MenuItem, OsAction, OwnedMenu, OwnedMenuItem, SystemMenuType};

/// The snapshot `build` reads to construct every top-level menu for the active
/// window (or for the windowless macOS state when `has_window == false`).
pub struct MenuContext {
    pub is_mac: bool,
    pub has_window: bool,
    pub focus: Focus,
    pub text_edit: Option<field::EditState>,
    pub scan_undo: bool,
    pub scan_redo: bool,
    pub updates_supported: bool,
    pub recent: Vec<MenuItem>,
    pub move_targets: Vec<MenuItem>,
    pub merge_targets: Vec<MenuItem>,
    pub has_other_windows: bool,
}

/// Fixed keys for the drawn application menu. Hiding a section must not change another key.
pub(crate) fn section_access_key(strings: &Strings, label: &str) -> Option<char> {
    const SECTIONS: [&str; 8] = [
        "menu.file",
        "menu.edit",
        "sidebar.pages",
        "menu.view",
        "mobile.annotate",
        "toolbar.scanAndOcr",
        "menu.window",
        "menu.help",
    ];
    let keys = match super::catalog::LANGUAGES[strings.language].0 {
        "en" => "fepvaswh",
        "de" => "dbsakofh",
        "es" => "aepvnsty",
        "fr" => "fdpansti",
        "it" => "fmpvasni",
        "nl" => "bepwasvh",
        "pt" => "fepvadju",
        "pt-BR" => "aepxndju",
        "ru" => "фпсвакор",
        _ => return None,
    };
    let index = SECTIONS
        .iter()
        .position(|&key| strings.text(key) == label)?;
    keys.chars().nth(index)
}

/// The words of a page command in the Pages menu and in More tools: it acts on the ticked pages, or
/// with none ticked on the current page. The page's number stays out, so turning a page leaves the
/// native menu alone.
pub(crate) fn page_command_label(action: Action, selected: bool) -> &'static str {
    match (action, selected) {
        (Action::RotatePagesClockwise, true) => "pageOps.rotateCw",
        (Action::RotatePagesClockwise, false) => "menu.rotateCurrentPageClockwise",
        (Action::RotatePagesCounterclockwise, true) => "pageOps.rotateCcw",
        (Action::RotatePagesCounterclockwise, false) => "menu.rotateCurrentPageCounterclockwise",
        (Action::ExtractPages, true) => "menu.extractSelectedPages",
        (Action::ExtractPages, false) => "menu.extractCurrentPage",
        _ => action.descriptor().1,
    }
}

pub(crate) fn build(ctx: MenuContext, strings: &Strings) -> Vec<Menu> {
    let label = |key: &'static str| strings.text(key).to_owned();
    let focus = ctx.focus;
    let enabled = |action: Action| action.state(focus).enabled;
    let open = focus.document.is_some();
    // Unlike Stable, a menu for PDFs stays in the bar for every document and for none, its items grey,
    // so that a reader can learn what the app does. A DjVu's begins with what makes them work.
    let pdf_menu = |key: &'static str, mut items: Vec<MenuItem>| {
        if open && !focus.pdf {
            let convert = MenuItem::action(label("menu.convertToPdf"), commands::ConvertDjvu)
                .disabled(!enabled(Action::ConvertDjvu));
            items.splice(0..0, [convert, MenuItem::separator()]);
        }
        Menu::new(label(key)).items(items)
    };
    let mut menus = Vec::with_capacity(9);

    if ctx.is_mac {
        let mut app_items = vec![
            MenuItem::action(label("menu.about"), commands::About),
            MenuItem::separator(),
            MenuItem::action(label("toolbar.settings"), commands::Preferences),
        ];
        if ctx.updates_supported {
            app_items.push(MenuItem::action(
                label("menu.checkForUpdates"),
                commands::CheckForUpdates,
            ));
        }
        app_items.extend([
            MenuItem::separator(),
            MenuItem::os_submenu(label("menu.services"), SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(label("menu.hideApp"), commands::Hide),
            MenuItem::action(label("menu.hideOthers"), commands::HideOthers),
            MenuItem::action(label("menu.showAll"), commands::ShowAll),
            MenuItem::separator(),
            MenuItem::action(label("menu.quit"), commands::Quit),
        ]);
        menus.push(Menu::new(crate::version::product_name()).items(app_items));
    }

    // File menu (`electron/menu.ts::getFileMenu`).
    let supports_save_as = focus.pdf || (!open && focus.dirty);
    let mut file_items = vec![
        MenuItem::action(label("menu.openFile"), commands::Open)
            .disabled(ctx.has_window && !enabled(Action::Reader(Command::OpenFile))),
        MenuItem::submenu(Menu::new(label("menu.openRecent")).items(ctx.recent)),
        MenuItem::separator(),
        MenuItem::action(label("toolbar.save"), commands::Save)
            .disabled(!enabled(Action::Reader(Command::Save))),
    ];
    if supports_save_as {
        file_items.push(
            MenuItem::action(label("toolbar.saveAs"), commands::SaveAs)
                .disabled(!enabled(Action::Reader(Command::SaveAs))),
        );
    }
    if open {
        file_items.push(
            MenuItem::action(label("menu.print"), commands::Print)
                .disabled(!enabled(Action::Reader(Command::Print))),
        );
        file_items.push(
            MenuItem::action(label("menu.printCurrentPage"), commands::PrintCurrentPage)
                .disabled(!enabled(Action::Reader(Command::PrintCurrentPage))),
        );
        file_items.push(MenuItem::separator());
    }
    if focus.pdf {
        file_items.push(
            MenuItem::action(label("print.exportPdf"), commands::ExportPdf)
                .disabled(!enabled(Action::ExportPdf)),
        );
    } else if open {
        file_items.push(
            MenuItem::action(label("menu.convertToPdf"), commands::ConvertDjvu)
                .disabled(!enabled(Action::ConvertDjvu)),
        );
    }
    if focus.pdf {
        let export_label = if focus.exporting_docx {
            label("toolbar.cancelDocxExport")
        } else {
            label("menu.exportDocx")
        };
        file_items.push(
            MenuItem::action(export_label, commands::ExportDocx)
                .disabled(!enabled(Action::Reader(Command::ExportDocx))),
        );
    }
    if open {
        file_items.push(MenuItem::submenu(
            Menu::new(label("menu.exportRaster")).items([
                MenuItem::action(label("menu.exportImages"), commands::ExportImages)
                    .disabled(!enabled(Action::ExportImages)),
                MenuItem::action(label("menu.exportMultiPageTiff"), commands::ExportTiff)
                    .disabled(!enabled(Action::ExportTiff)),
            ]),
        ));
    }
    file_items.push(
        MenuItem::action(label("menu.combineFiles"), commands::CombineFiles)
            .disabled(ctx.has_window && !enabled(Action::CombineFiles)),
    );
    if focus.pdf {
        file_items.push(MenuItem::submenu(
            Menu::new(label("menu.pdfMaintenance")).items([
                MenuItem::action(label("menu.repairAndSave"), commands::RepairAndSave)
                    .disabled(!enabled(Action::RepairAndSave)),
                MenuItem::action(
                    label("menu.optimizePdfForInteraction"),
                    commands::OptimizePdf,
                )
                .disabled(!enabled(Action::Reader(Command::OptimizePdfForInteraction))),
            ]),
        ));
    }
    file_items.extend([
        MenuItem::separator(),
        MenuItem::action(label("tabs.newTab"), commands::NewTab)
            .disabled(ctx.has_window && !enabled(Action::NewTab)),
        MenuItem::action(label("menu.newWhiteboard"), commands::NewWhiteboard)
            .disabled(ctx.has_window && !enabled(Action::NewWhiteboard)),
        MenuItem::action(label("tabs.reopenClosedTab"), commands::ReopenClosedTab)
            .disabled(!enabled(Action::ReopenClosedTab)),
        MenuItem::action(label("tabs.closeTab"), commands::Close)
            .disabled(!ctx.has_window || !enabled(Action::Close)),
    ]);
    if !ctx.is_mac {
        file_items.extend([
            MenuItem::separator(),
            MenuItem::action(label("toolbar.settings"), commands::Preferences)
                .disabled(ctx.has_window && !enabled(Action::Reader(Command::Settings))),
            MenuItem::separator(),
            MenuItem::action(label("menu.quit"), commands::Quit),
        ]);
    }
    menus.push(Menu::new(label("menu.file")).items(file_items));

    // Edit menu (`electron/menu.ts::getEditMenu`). Undo and Redo act on the focused text field
    // first. Cut/Copy/Paste follow Stable's `ToolbarAppMenu.vue::textEditState` rules.
    let history = |own: fn(field::EditState) -> bool, scan: bool, command: Command| {
        ctx.text_edit.is_some_and(own)
            || ctx.text_edit.is_none_or(|edit| edit.page_history)
                && (scan || enabled(Action::Reader(command)))
    };
    let undo_enabled = history(|edit| edit.can_undo, ctx.scan_undo, Command::Undo);
    let redo_enabled = history(|edit| edit.can_redo, ctx.scan_redo, Command::Redo);
    let can_cut = ctx.text_edit.is_some_and(|e| e.can_cut);
    let can_copy = match ctx.text_edit {
        Some(edit) => edit.can_copy,
        None => enabled(Action::Copy),
    };
    let can_paste = ctx.text_edit.is_some_and(|e| e.can_paste);
    menus.push(
        Menu::new(label("menu.edit")).items([
            MenuItem::os_action(label("toolbar.undo"), field::Undo, OsAction::Undo)
                .disabled(!undo_enabled),
            MenuItem::os_action(label("toolbar.redo"), field::Redo, OsAction::Redo)
                .disabled(!redo_enabled),
            MenuItem::separator(),
            MenuItem::os_action(label("menu.cut"), field::Cut, OsAction::Cut).disabled(!can_cut),
            MenuItem::os_action(label("menu.copy"), field::Copy, OsAction::Copy)
                .disabled(!can_copy),
            MenuItem::action(label("textReview.paragraphs"), commands::CopyAsParagraphs)
                .disabled(!enabled(Action::CopyAsParagraphs)),
            MenuItem::os_action(label("menu.paste"), field::Paste, OsAction::Paste)
                .disabled(!can_paste),
            MenuItem::os_action(
                label("menu.selectAll"),
                field::SelectAll,
                OsAction::SelectAll,
            ),
            MenuItem::separator(),
            MenuItem::action(label("menu.find"), commands::Find).disabled(!enabled(Action::Find)),
            MenuItem::action(label("menu.findNext"), field::NextMatch)
                .disabled(!focus.can_step_match),
            MenuItem::action(label("menu.findPrevious"), field::PreviousMatch)
                .disabled(!focus.can_step_match),
        ]),
    );

    // Pages menu (`electron/menu.ts::getPagesMenu`).
    let selected = focus.target_pages > 0;
    let mut items = vec![
        MenuItem::action(label("menu.insertPages"), commands::InsertPagesAfter)
            .disabled(!enabled(Action::InsertPagesAfter)),
        MenuItem::action(
            label(page_command_label(Action::RotatePagesClockwise, selected)),
            commands::RotatePagesClockwise,
        )
        .disabled(!enabled(Action::RotatePagesClockwise)),
        MenuItem::action(
            label(page_command_label(
                Action::RotatePagesCounterclockwise,
                selected,
            )),
            commands::RotatePagesCounterclockwise,
        )
        .disabled(!enabled(Action::RotatePagesCounterclockwise)),
        MenuItem::action(label("toolbar.crop"), commands::Crop)
            .disabled(!enabled(Action::Reader(Command::Crop))),
        MenuItem::action(label("menu.equalizePageSizes"), commands::EqualizePageSizes)
            .disabled(!enabled(Action::EqualizePageSizes)),
        MenuItem::action(label("menu.splitPages"), commands::SplitPages)
            .disabled(!enabled(Action::SplitPages)),
        MenuItem::action(label("menu.combineTwoPages"), commands::CombinePages)
            .disabled(!enabled(Action::CombinePages)),
        MenuItem::action(label("pageNumbering.numberPages"), commands::NumberPages)
            .disabled(!enabled(Action::NumberPages)),
        MenuItem::separator(),
        MenuItem::action(
            label(page_command_label(Action::ExtractPages, selected)),
            commands::ExtractPages,
        )
        .disabled(!enabled(Action::ExtractPages)),
        MenuItem::separator(),
        MenuItem::action(label("menu.deleteSelectedPages"), commands::DeletePages)
            .disabled(!enabled(Action::DeletePages)),
    ];
    if focus.whiteboard {
        items.insert(
            1,
            MenuItem::action(
                label("annotations.addWhiteboardPage"),
                commands::AddWhiteboardPage,
            )
            .disabled(!enabled(Action::AddWhiteboardPage)),
        );
    } else {
        items.insert(
            1,
            MenuItem::action(label("pageOps.insertBlankPage"), commands::InsertBlankPage)
                .disabled(!enabled(Action::InsertBlankPage)),
        );
    }
    menus.push(pdf_menu("sidebar.pages", items));

    // View menu (`electron/menu.ts::getViewMenu` plus Appendix A commands).
    let mut view_items = vec![
        MenuItem::action(label("zoom.zoomIn"), commands::ZoomIn)
            .disabled(!enabled(Action::Reader(Command::Zoom))),
        MenuItem::action(label("zoom.zoomOut"), commands::ZoomOut)
            .disabled(!enabled(Action::ZoomOut)),
        MenuItem::separator(),
        MenuItem::action(label("zoom.actualSize"), commands::ActualSize)
            .checked(focus.actual_size)
            .disabled(!enabled(Action::Reader(Command::ActualSize))),
        MenuItem::action(label("zoom.fitWidth"), commands::FitWidth)
            .checked(focus.fit_width)
            .disabled(!enabled(Action::Reader(Command::FitWidth))),
        MenuItem::action(label("zoom.fitHeight"), commands::FitHeight)
            .checked(focus.fit_height)
            .disabled(!enabled(Action::Reader(Command::FitHeight))),
        MenuItem::action(
            label("zoom.equalizePageWidths"),
            commands::EqualizePageWidths,
        )
        .checked(focus.equalize_widths)
        .disabled(!enabled(Action::EqualizePageWidths)),
        MenuItem::action(label("zoom.hideMargins"), commands::HideMargins)
            .checked(focus.hide_margins)
            .disabled(!enabled(Action::HideMargins)),
    ];
    view_items.extend([
        MenuItem::separator(),
        MenuItem::action(label("zoom.continuousScroll"), commands::ContinuousScroll)
            .checked(open && focus.continuous)
            .disabled(!enabled(Action::Reader(Command::ContinuousScroll))),
        MenuItem::separator(),
        MenuItem::action(label("zoom.singlePage"), commands::ViewModeSingle)
            .checked(open && focus.view_mode == ViewMode::Single)
            .disabled(!enabled(Action::ViewModeSingle)),
        MenuItem::action(label("zoom.facingPages"), commands::ViewModeFacing)
            .checked(open && focus.view_mode == ViewMode::Facing)
            .disabled(!enabled(Action::ViewModeFacing)),
        MenuItem::action(
            label("zoom.facingWithFirstSingle"),
            commands::ViewModeFacingFirstSingle,
        )
        .checked(open && focus.view_mode == ViewMode::FacingFirstSingle)
        .disabled(!enabled(Action::ViewModeFacingFirstSingle)),
        MenuItem::action(label("zoom.rightToLeftPages"), commands::RightToLeftPages)
            .checked(open && focus.right_to_left)
            .disabled(!enabled(Action::RightToLeftPages)),
        MenuItem::separator(),
        MenuItem::action(
            label("menu.rotateViewClockwise"),
            commands::RotateViewClockwise,
        )
        .disabled(!enabled(Action::RotateRight)),
        MenuItem::action(
            label("menu.rotateViewCounterclockwise"),
            commands::RotateViewCounterclockwise,
        )
        .disabled(!enabled(Action::RotateLeft)),
    ]);
    view_items.extend([
        MenuItem::separator(),
        MenuItem::action(label("toolbar.navigateBack"), commands::NavigateBack)
            .disabled(!enabled(Action::Reader(Command::NavigateBack))),
        MenuItem::action(label("toolbar.navigateForward"), commands::NavigateForward)
            .disabled(!enabled(Action::Reader(Command::NavigateForward))),
        MenuItem::action(
            label(Command::PageNavigation.descriptor().1),
            commands::PageNavigation,
        )
        .disabled(!enabled(Action::Reader(Command::PageNavigation))),
        MenuItem::separator(),
        MenuItem::action(label(Command::DragMode.descriptor().1), commands::DragMode)
            .checked(open && Action::Reader(Command::DragMode).state(focus).selected)
            .disabled(!enabled(Action::Reader(Command::DragMode))),
        MenuItem::action(
            label(Command::TextSelect.descriptor().1),
            commands::TextSelect,
        )
        .checked(open && Action::Reader(Command::TextSelect).state(focus).selected)
        .disabled(!enabled(Action::Reader(Command::TextSelect))),
    ]);
    if focus.pdf {
        view_items.push(
            MenuItem::action(label("toolbar.captureRegion"), commands::CaptureRegion)
                .disabled(!enabled(Action::Reader(Command::CaptureRegion))),
        );
    }
    view_items.extend([
        MenuItem::separator(),
        MenuItem::action(label("toolbar.toggleSidebar"), commands::ToggleSidebar)
            .checked(focus.sidebar)
            .disabled(!enabled(Action::Reader(Command::ToggleSidebar))),
        MenuItem::action(label("toolbar.fullscreen"), commands::Fullscreen)
            .checked(focus.fullscreen)
            .disabled(!ctx.has_window || !enabled(Action::Reader(Command::Fullscreen))),
    ]);
    if focus.assistant_enabled {
        view_items.push(
            MenuItem::action(label("assistant.title"), commands::ToggleAssistant)
                .checked(focus.assistant_open)
                .disabled(!enabled(Action::ToggleAssistant)),
        );
    }
    view_items.extend([
        MenuItem::separator(),
        MenuItem::action(label("annotations.penTabletMode"), commands::PenTabletMode)
            .checked(focus.pen_tablet_mode)
            .disabled(ctx.has_window && !enabled(Action::PenTabletMode)),
    ]);
    menus.push(Menu::new(label("menu.view")).items(view_items));

    // Annotate menu (`electron/menu.ts::getAnnotateMenu`), with every marking
    // tool of the toolbar's Annotate list: the armed one is ticked.
    let tool = |action: Action, item: Box<dyn gpui::Action>| {
        let state = action.state(focus);
        MenuItem::Action {
            name: label(action.descriptor().1).into(),
            action: item,
            os_action: None,
            checked: state.selected,
            disabled: !state.enabled,
        }
    };
    menus.push(pdf_menu(
        "mobile.annotate",
        vec![
            MenuItem::action(label("sidebar.annotations"), commands::ToggleAnnotations)
                .checked(focus.annotations_open)
                .disabled(!enabled(Action::Edit)),
            MenuItem::separator(),
            tool(Action::Draw, Box::new(commands::Draw)),
            tool(Action::TextBox, Box::new(commands::TextBox)),
            tool(
                Action::Reader(Command::QuickNote),
                Box::new(commands::QuickNote),
            ),
            MenuItem::separator(),
            tool(Action::Highlight, Box::new(commands::Highlight)),
            tool(Action::Underline, Box::new(commands::Underline)),
            tool(Action::StrikeOut, Box::new(commands::StrikeOut)),
            tool(Action::Squiggly, Box::new(commands::Squiggly)),
            MenuItem::separator(),
            tool(Action::Rectangle, Box::new(commands::Rectangle)),
            tool(Action::Circle, Box::new(commands::Circle)),
            tool(Action::Line, Box::new(commands::Line)),
            tool(Action::Arrow, Box::new(commands::Arrow)),
            tool(Action::SelectDrawings, Box::new(commands::SelectDrawings)),
            MenuItem::separator(),
            MenuItem::action(label("menu.insertImageFromFile"), commands::InsertImage)
                .disabled(!enabled(Action::Image)),
            MenuItem::action(label("menu.pasteImageFromClipboard"), commands::PasteImage)
                .disabled(!enabled(Action::PasteImage)),
        ],
    ));

    // Scan & OCR menu (`electron/menu.ts::getScanMenu`).
    menus.push(pdf_menu(
        "toolbar.scanAndOcr",
        vec![
            MenuItem::action(label("toolbar.cleanUpScan"), commands::ScanCleanup)
                .disabled(!enabled(Action::Reader(Command::ScanCleanup))),
            MenuItem::action(label("toolbar.recognizeText"), commands::Ocr)
                .disabled(!enabled(Action::Reader(Command::Ocr))),
            MenuItem::action(label("toolbar.reviewText"), commands::ToggleTextReview)
                .checked(focus.review)
                .disabled(!enabled(Action::Reader(Command::ToggleTextReview))),
        ],
    ));

    // Window menu (`electron/menu.ts::getWindowMenu`).
    let can_target_other = ctx.has_window && ctx.has_other_windows && !focus.moving;
    let mut window_items = vec![
        MenuItem::action(label("menu.minimizeWindow"), commands::Minimize)
            .disabled(!ctx.has_window),
        MenuItem::action(label("menu.closeWindow"), commands::CloseWindow)
            .disabled(!ctx.has_window),
        MenuItem::separator(),
        MenuItem::action(label("menu.nextTab"), commands::NextTab)
            .disabled(!ctx.has_window || !enabled(Action::NextTab)),
        MenuItem::action(label("menu.previousTab"), commands::PreviousTab)
            .disabled(!ctx.has_window || !enabled(Action::PreviousTab)),
        MenuItem::separator(),
        MenuItem::action(label("menu.splitEditorRight"), commands::SplitRight)
            .disabled(!enabled(Action::SplitRight)),
        MenuItem::action(label("menu.splitEditorDown"), commands::SplitDown)
            .disabled(!enabled(Action::SplitDown)),
        MenuItem::action(label("menu.newPaneRight"), commands::NewPaneRight)
            .disabled(!ctx.has_window || !enabled(Action::NewPaneRight)),
        MenuItem::action(label("menu.newPaneDown"), commands::NewPaneDown)
            .disabled(!ctx.has_window || !enabled(Action::NewPaneDown)),
        MenuItem::action(label("menu.maximizePane"), commands::MaximizePane)
            .checked(focus.pane_maximized)
            .disabled(!ctx.has_window || !enabled(Action::MaximizePane)),
        MenuItem::separator(),
        MenuItem::action(
            label("menu.moveActiveTabToNewWindow"),
            commands::MoveTabToNewWindow,
        )
        .disabled(!ctx.has_window || !enabled(Action::MoveTabToNewWindow)),
        MenuItem::submenu(
            Menu::new(label("menu.moveActiveTabToWindow"))
                .disabled(!can_target_other)
                .items(ctx.move_targets),
        ),
        MenuItem::submenu(
            Menu::new(label("menu.mergeWindowInto"))
                .disabled(!can_target_other)
                .items(ctx.merge_targets),
        ),
        MenuItem::separator(),
        MenuItem::action(label("menu.taskManager"), commands::TaskManager)
            .disabled(!enabled(Action::TaskManager)),
    ];
    if ctx.is_mac {
        window_items.insert(
            1,
            MenuItem::action(label("menu.zoomWindow"), commands::ZoomWindow)
                .disabled(!ctx.has_window),
        );
        window_items.extend([
            MenuItem::separator(),
            MenuItem::action(label("menu.bringAllToFront"), commands::BringAllToFront)
                .disabled(!ctx.has_window),
        ]);
    }
    menus.push(Menu::new(label("menu.window")).items(window_items));

    // Help menu: command search first, then help and diagnostics together.
    // macOS keeps About and Check for Updates in the application menu only.
    let mut help_items = vec![
        MenuItem::action(label("menu.searchCommands"), commands::SearchCommands)
            .disabled(!ctx.has_window || !enabled(Action::SearchCommands)),
        MenuItem::separator(),
        MenuItem::action(label("menu.guide"), commands::Guide),
        MenuItem::action(label("settings.shortcuts"), commands::KeyboardShortcuts),
        MenuItem::action(label("menu.reportProblem"), commands::ReportProblem),
        MenuItem::separator(),
        MenuItem::submenu(Menu::new(label("menu.troubleshooting")).items([
            MenuItem::action(label("menu.showLog"), commands::ShowLog),
            MenuItem::action(label("menu.saveLog"), commands::SaveLog).disabled(focus.modal),
        ])),
        MenuItem::separator(),
    ];
    if ctx.updates_supported && !ctx.is_mac {
        help_items.push(MenuItem::action(
            label("menu.checkForUpdates"),
            commands::CheckForUpdates,
        ));
    }
    help_items.push(MenuItem::action(
        label("menu.acknowledgements"),
        commands::Acknowledgements,
    ));
    if !ctx.is_mac {
        help_items.push(MenuItem::action(label("menu.about"), commands::About));
    }
    menus.push(Menu::new(label("menu.help")).items(help_items));

    menus
}

pub(super) fn matches(current: &[OwnedMenu], next: &[Menu]) -> bool {
    current.len() == next.len() && current.iter().zip(next).all(|(a, b)| same_menu(a, b))
}

fn same_menu(a: &OwnedMenu, b: &Menu) -> bool {
    a.name == b.name
        && a.disabled == b.disabled
        && a.items.len() == b.items.len()
        && a.items.iter().zip(&b.items).all(|(a, b)| same_item(a, b))
}

fn same_item(a: &OwnedMenuItem, b: &MenuItem) -> bool {
    match (a, b) {
        (OwnedMenuItem::Separator, MenuItem::Separator) => true,
        (OwnedMenuItem::Submenu(a), MenuItem::Submenu(b)) => same_menu(a, b),
        (OwnedMenuItem::SystemMenu(a), MenuItem::SystemMenu(b)) => {
            a.name == b.name && a.menu_type == b.menu_type
        }
        (
            OwnedMenuItem::Action {
                name,
                action,
                os_action,
                checked,
                disabled,
            },
            MenuItem::Action {
                name: new_name,
                action: new_action,
                os_action: new_os_action,
                checked: new_checked,
                disabled: new_disabled,
            },
        ) => {
            name.as_str() == new_name.as_ref()
                && os_action == new_os_action
                && checked == new_checked
                && disabled == new_disabled
                && action.partial_eq(new_action.as_ref())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::actions::OpenRecent;

    fn file(label: &str, path: &str, disabled: bool) -> Menu {
        Menu::new(label.to_owned()).items([MenuItem::submenu(Menu::new("Recent").items([
            MenuItem::action("Book.pdf", OpenRecent { path: path.into() }).disabled(disabled),
        ]))])
    }

    /// The user may choose from an open menu after the app has rebuilt it, so an item keeps
    /// the action it was shown with. A released item releases its action too.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_open_native_menu_keeps_its_actions_when_it_is_rebuilt() {
        use gpui::Action;
        use gpui_platform_macos::MenuCommand;
        use objc2_app_kit::NSMenuItem;
        // SAFETY: AppKit menu items need no run loop, and only this thread sees these.
        let main = unsafe { objc2::MainThreadMarker::new_unchecked() };
        let recent = |path: &str| OpenRecent { path: path.into() };
        let show = |path| {
            let item = NSMenuItem::new(main);
            MenuCommand::attach(&item, recent(path).boxed_clone(), false);
            item
        };
        let open = show("first.pdf");
        let rebuilt = show("second.pdf");
        let chosen = |item: &NSMenuItem| MenuCommand::of(item).expect("the item owns its action");
        assert!(chosen(&open).action().partial_eq(&recent("first.pdf")));
        assert!(chosen(&rebuilt).action().partial_eq(&recent("second.pdf")));
        // An entry AppKit adds itself has no action to run.
        assert!(MenuCommand::of(&NSMenuItem::new(main)).is_none());
        let action = objc2::rc::autoreleasepool(|_| {
            let item = show("closed.pdf");
            let weak = objc2::rc::Weak::from_retained(&chosen(&item));
            assert!(weak.load().is_some());
            weak
        });
        assert!(action.load().is_none());
    }

    fn collect_actions<'a>(
        menus: &'a [Menu],
        out: &mut Vec<(&'a str, &'a dyn gpui::Action, bool)>,
    ) {
        for menu in menus {
            collect_items(&menu.items, out);
        }
    }

    fn collect_items<'a>(
        items: &'a [MenuItem],
        out: &mut Vec<(&'a str, &'a dyn gpui::Action, bool)>,
    ) {
        for item in items {
            match item {
                MenuItem::Action {
                    name,
                    action,
                    disabled,
                    ..
                } => out.push((name.as_ref(), action.as_ref(), *disabled)),
                MenuItem::Submenu(sub) => collect_items(&sub.items, out),
                MenuItem::Separator | MenuItem::SystemMenu(_) => {}
            }
        }
    }

    fn pdf_context(is_mac: bool) -> MenuContext {
        MenuContext {
            is_mac,
            has_window: true,
            focus: Focus {
                document: Some(1),
                pdf: true,
                editable: true,
                dirty: false,
                undo: false,
                redo: false,
                labels: true,
                can_split: true,
                tabs: 2,
                total_pages: 4,
                target_pages: 1,
                assistant_enabled: true,
                ..Focus::default()
            },
            text_edit: None,
            scan_undo: false,
            scan_redo: false,
            updates_supported: true,
            recent: Vec::new(),
            move_targets: Vec::new(),
            merge_targets: Vec::new(),
            has_other_windows: false,
        }
    }

    #[test]
    fn unchanged_activation_is_a_noop_but_locale_target_and_availability_matter() {
        let current = [file("File", "a/Book.pdf", false).owned()];
        assert!(matches(&current, &[file("File", "a/Book.pdf", false)]));
        assert!(!matches(&current, &[file("Fichier", "a/Book.pdf", false)]));
        assert!(!matches(&current, &[file("File", "b/Book.pdf", false)]));
        assert!(!matches(&current, &[file("File", "a/Book.pdf", true)]));
        assert!(!matches(&current, &[Menu::new("File")]));
        assert!(!matches(&current, &[]));
    }

    /// C4 Done when: every command in Appendix A is reachable from the menu bar
    /// on each OS, and menus follow Stable's platform and capability conditions.
    #[test]
    fn every_appendix_a_command_is_reachable_on_each_os_and_capabilities_gate_menus() {
        let strings = Strings::default();
        for is_mac in [true, false] {
            let menus = build(pdf_context(is_mac), &strings);
            let mut items = Vec::new();
            collect_actions(&menus, &mut items);

            let commands: Vec<Action> = items
                .iter()
                .filter_map(|(_, action, _)| Action::from_gpui_action(*action))
                .collect();
            for &cmd in Command::ALL {
                let reachable = if cmd == Command::ViewMode {
                    commands.contains(&Action::ViewModeSingle)
                        && commands.contains(&Action::ViewModeFacing)
                        && commands.contains(&Action::ViewModeFacingFirstSingle)
                } else {
                    commands.contains(&Action::Reader(cmd))
                };
                assert!(
                    reachable,
                    "Appendix A command {cmd:?} missing from menu bar (is_mac={is_mac})"
                );
            }

            // Clean PDF: Save is disabled, Save As is enabled (C4 second review).
            let save_disabled = items
                .iter()
                .find(|(_, a, _)| {
                    Action::from_gpui_action(*a) == Some(Action::Reader(Command::Save))
                })
                .unwrap()
                .2;
            let save_as_disabled = items
                .iter()
                .find(|(_, a, _)| {
                    Action::from_gpui_action(*a) == Some(Action::Reader(Command::SaveAs))
                })
                .unwrap()
                .2;
            assert!(save_disabled, "Save must be disabled on a clean PDF");
            assert!(!save_as_disabled, "Save As must be enabled on a clean PDF");

            let first = if is_mac {
                crate::version::product_name()
            } else {
                strings.text("menu.file")
            };
            assert_eq!(menus[0].name.as_ref(), first);
            assert!(
                menus
                    .iter()
                    .any(|menu| menu.name.as_ref() == strings.text("menu.help"))
            );
        }

        // Undo and Redo follow the focused text field, and the page only where it passes them on.
        let history = |text_edit, undo| {
            let mut context = pdf_context(true);
            context.text_edit = Some(text_edit);
            context.focus.undo = undo;
            let menus = build(context, &strings);
            let mut items = Vec::new();
            collect_actions(&menus, &mut items);
            [Command::Undo, Command::Redo].map(|command| {
                let action = Some(Action::Reader(command));
                let row = items
                    .iter()
                    .find(|(_, a, _)| Action::from_gpui_action(*a) == action);
                !row.unwrap().2
            })
        };
        let empty = field::EditState::default();
        let typed = field::EditState {
            can_undo: true,
            ..empty
        };
        let label = field::EditState {
            page_history: true,
            ..empty
        };
        assert_eq!(history(empty, true), [false, false]);
        assert_eq!(history(typed, false), [true, false]);
        assert_eq!(history(label, true), [true, false]);

        // Behind an open window neither answers.
        let mut context = pdf_context(true);
        (context.focus.modal, context.focus.can_reopen_closed_tab) = (true, true);
        let menus = build(context, &strings);
        let mut items = Vec::new();
        collect_actions(&menus, &mut items);
        for action in [Action::ReopenClosedTab, Action::TaskManager] {
            let row = items
                .iter()
                .find(|(_, a, _)| Action::from_gpui_action(*a) == Some(action));
            assert!(row.unwrap().2, "{action:?}");
        }
    }

    /// The titles of the menu bar never change with the document, and a menu whose items cannot run
    /// shows them grey. A DjVu's PDF menus begin with the conversion that makes them work.
    #[test]
    fn the_menu_bar_keeps_its_menus_without_a_pdf() {
        let strings = Strings::default();
        for is_mac in [true, false] {
            let bar = |focus: Focus| {
                build(
                    MenuContext {
                        focus,
                        ..pdf_context(is_mac)
                    },
                    &strings,
                )
            };
            let names = |menus: &[Menu]| -> Vec<String> {
                menus.iter().map(|menu| menu.name.to_string()).collect()
            };
            let pdf = bar(pdf_context(is_mac).focus);
            let start = bar(Focus::default());
            let djvu = bar(Focus {
                document: Some(2),
                ..Focus::default()
            });
            assert_eq!(names(&start), names(&pdf));
            assert_eq!(names(&djvu), names(&pdf));

            for key in ["sidebar.pages", "mobile.annotate", "toolbar.scanAndOcr"] {
                let actions = |menus: &[Menu]| -> Vec<(String, bool)> {
                    let menu = menus
                        .iter()
                        .find(|menu| menu.name.as_ref() == strings.text(key))
                        .unwrap();
                    let mut items = Vec::new();
                    collect_items(&menu.items, &mut items);
                    items
                        .into_iter()
                        .map(|(name, _, disabled)| (name.to_owned(), disabled))
                        .collect()
                };
                assert!(actions(&start).iter().all(|(_, disabled)| *disabled));
                assert_eq!(actions(&start).len(), actions(&pdf).len());
                let djvu = actions(&djvu);
                assert_eq!(
                    djvu[0],
                    (strings.text("menu.convertToPdf").to_owned(), false)
                );
                assert!(djvu[1..].iter().all(|(_, disabled)| *disabled), "{key}");
            }

            // The page layouts are named on Start too, and none is ticked for a missing document.
            let view = start
                .iter()
                .find(|menu| menu.name.as_ref() == strings.text("menu.view"))
                .unwrap();
            let layout = view.items.iter().find_map(|item| match item {
                MenuItem::Action {
                    action,
                    checked,
                    disabled,
                    ..
                } if Action::from_gpui_action(action.as_ref()) == Some(Action::ViewModeSingle) => {
                    Some((*checked, *disabled))
                }
                _ => None,
            });
            assert_eq!(layout, Some((false, true)));
        }
    }

    #[test]
    fn find_next_and_previous_wait_for_a_match() {
        let strings = Strings::default();
        for found in [false, true] {
            let mut context = pdf_context(false);
            context.focus.can_step_match = found;
            // A Text Review paragraph with the keyboard stops Find, and F3 still steps.
            context.focus.composition = Some(commands::Composition::Review);
            let menus = build(context, &strings);
            let mut items = Vec::new();
            collect_actions(&menus, &mut items);
            let at = items
                .iter()
                .position(|(_, action, _)| Action::from_gpui_action(*action) == Some(Action::Find))
                .unwrap();
            assert!(items[at + 1].1.as_any().is::<field::NextMatch>());
            assert!(items[at + 2].1.as_any().is::<field::PreviousMatch>());
            assert_eq!((items[at + 1].2, items[at + 2].2), (!found, !found));
        }
    }

    /// C4 Done when: every menu action and its keymap binding dispatch the exact
    /// same command, and Stable's shortcuts are bound to those menu actions.
    #[gpui::test]
    fn every_menu_action_and_its_key_binding_dispatch_the_same_command(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            crate::field::install(cx);
            commands::bind_keys(cx);
            let strings = Strings::default();
            let menus = build(pdf_context(cfg!(target_os = "macos")), &strings);
            let mut items = Vec::new();
            collect_actions(&menus, &mut items);

            let bindings = cx.key_bindings();
            let keymap = bindings.borrow();
            let mut bound_count = 0usize;
            for (name, menu_action, _) in &items {
                let bindings: Vec<_> = keymap.bindings_for_action(*menu_action).collect();
                if bindings.is_empty() {
                    continue;
                }
                bound_count += 1;
                let expected = Action::from_gpui_action(*menu_action);
                for binding in bindings {
                    assert_eq!(
                        Action::from_gpui_action(binding.action()),
                        expected,
                        "menu item '{name}' and binding '{:?}' disagree",
                        binding.keystrokes()
                    );
                }
            }
            // All ~29+ shortcut-bearing menu items must resolve to keymap bindings.
            assert!(
                bound_count >= 25,
                "expected at least 25 menu items with keymap bindings, got {bound_count}"
            );
        });
    }

    #[test]
    fn each_localized_section_has_a_unique_reachable_key() {
        for (index, (code, _)) in crate::shell::catalog::LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            for pdf in [false, true] {
                let mut context = pdf_context(false);
                context.focus.pdf = pdf;
                let mut keys = std::collections::HashSet::new();
                for menu in build(context, &strings) {
                    let key = section_access_key(&strings, menu.name.as_ref()).unwrap();
                    assert!(menu.name.to_lowercase().contains(key), "{code}: {key}");
                    assert!(keys.insert(key), "{code}: {key}");
                }
            }
        }
    }

    #[test]
    fn pane_commands_are_only_in_window_and_follow_the_active_pane() {
        use Action::{MaximizePane, NewPaneDown, NewPaneRight, SplitDown, SplitRight};
        let strings = Strings::default();
        let panes = [
            SplitRight,
            SplitDown,
            NewPaneRight,
            NewPaneDown,
            MaximizePane,
        ];
        for is_mac in [true, false] {
            for maximized in [false, true] {
                let mut ctx = pdf_context(is_mac);
                ctx.focus.can_split = !maximized;
                ctx.focus.pane_maximized = maximized;
                ctx.focus.can_maximize_pane = !maximized;
                let menus = build(ctx, &strings);
                let mut found = Vec::new();
                for menu in &menus {
                    let mut items = Vec::new();
                    collect_items(&menu.items, &mut items);
                    for (_, item, disabled) in items {
                        if let Some(action) = Action::from_gpui_action(item)
                            && panes.contains(&action)
                        {
                            assert_eq!(menu.name.as_ref(), strings.text("menu.window"));
                            assert_eq!(disabled, maximized && action != MaximizePane);
                            found.push(action);
                        }
                    }
                }
                assert_eq!(found, panes);
            }
        }
    }

    #[test]
    fn window_menu_items_are_localized_across_all_nine_locales() {
        for (index, (code, _)) in crate::shell::catalog::LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            let menus = build(pdf_context(true), &strings);
            let window_menu = menus
                .iter()
                .find(|m| m.name.as_ref() == strings.text("menu.window"))
                .expect("Window menu present");
            let mut items = Vec::new();
            collect_actions(std::slice::from_ref(window_menu), &mut items);

            let minimize = items
                .iter()
                .find(|(_, a, _)| a.type_id() == std::any::TypeId::of::<commands::Minimize>())
                .map(|(name, _, _)| *name)
                .expect("Minimize item present");
            let front = items
                .iter()
                .find(|(_, a, _)| {
                    a.type_id() == std::any::TypeId::of::<commands::BringAllToFront>()
                })
                .map(|(name, _, _)| *name)
                .expect("Bring All to Front item present");

            assert_ne!(
                minimize, "menu.minimizeWindow",
                "{code} missing minimizeWindow"
            );
            assert_ne!(
                front, "menu.bringAllToFront",
                "{code} missing bringAllToFront"
            );
            if *code != "en" {
                assert_ne!(minimize, "Minimize", "{code} Minimize stayed English");
                assert_ne!(
                    front, "Bring All to Front",
                    "{code} Bring All to Front stayed English"
                );
            }
        }
    }

    #[test]
    fn pages_menu_acts_on_the_current_page_when_nothing_is_selected() {
        let strings = Strings::default();
        let disabled_for = |selected: usize, total: usize, action: Action| -> bool {
            let mut ctx = pdf_context(false);
            ctx.focus.target_pages = selected;
            ctx.focus.total_pages = total;
            let menus = build(ctx, &strings);
            let pages = menus
                .iter()
                .find(|m| m.name.as_ref() == strings.text("sidebar.pages"))
                .expect("Pages menu present");
            let mut items = Vec::new();
            collect_actions(std::slice::from_ref(pages), &mut items);
            items
                .iter()
                .find(|(_, a, _)| Action::from_gpui_action(*a) == Some(action))
                .map(|(_, _, disabled)| *disabled)
                .unwrap_or_else(|| panic!("missing {action:?} in Pages menu"))
        };

        assert!(!disabled_for(0, 3, Action::InsertPagesAfter));
        assert!(!disabled_for(0, 3, Action::InsertBlankPage));
        assert!(!disabled_for(0, 3, Action::RotatePagesClockwise));
        assert!(!disabled_for(0, 3, Action::RotatePagesCounterclockwise));
        assert!(!disabled_for(0, 3, Action::ExtractPages));
        assert!(disabled_for(0, 3, Action::DeletePages));

        assert!(!disabled_for(1, 3, Action::InsertPagesAfter));
        assert!(!disabled_for(1, 3, Action::RotatePagesClockwise));
        assert!(!disabled_for(1, 3, Action::RotatePagesCounterclockwise));
        assert!(!disabled_for(1, 3, Action::ExtractPages));
        assert!(!disabled_for(1, 3, Action::DeletePages));

        assert!(!disabled_for(3, 3, Action::RotatePagesClockwise));
        assert!(!disabled_for(3, 3, Action::RotatePagesCounterclockwise));
        assert!(!disabled_for(3, 3, Action::ExtractPages));
        assert!(disabled_for(3, 3, Action::DeletePages));

        // Whiteboard keeps AddWhiteboardPage in Pages menu; ordinary PDF offers InsertBlankPage.
        let actions_for = |whiteboard: bool| -> Vec<Action> {
            let mut ctx = pdf_context(false);
            ctx.focus.whiteboard = whiteboard;
            let menus = build(ctx, &strings);
            let pages = menus
                .iter()
                .find(|m| m.name.as_ref() == strings.text("sidebar.pages"))
                .unwrap();
            let mut items = Vec::new();
            collect_actions(std::slice::from_ref(pages), &mut items);
            items
                .into_iter()
                .filter_map(|(_, action, _)| Action::from_gpui_action(action))
                .collect()
        };
        let ordinary = actions_for(false);
        assert!(ordinary.contains(&Action::InsertBlankPage));
        assert!(!ordinary.contains(&Action::AddWhiteboardPage));
        let board = actions_for(true);
        assert!(board.contains(&Action::AddWhiteboardPage));
        assert!(!board.contains(&Action::InsertBlankPage));
    }

    /// The Pages menu says what a click does: the ticked pages, or with none ticked the current page.
    #[test]
    fn pages_menu_names_the_pages_it_acts_on() {
        for (index, (code, _)) in crate::shell::catalog::LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            let name_for = |selected: usize, action: Action| -> String {
                let mut ctx = pdf_context(false);
                ctx.focus.target_pages = selected;
                let menus = build(ctx, &strings);
                let mut items = Vec::new();
                collect_actions(&menus, &mut items);
                items
                    .iter()
                    .find(|(_, a, _)| Action::from_gpui_action(*a) == Some(action))
                    .map(|(name, _, _)| (*name).to_owned())
                    .expect("page command present")
            };
            for action in [
                Action::RotatePagesClockwise,
                Action::RotatePagesCounterclockwise,
                Action::ExtractPages,
            ] {
                let (current, ticked) = (name_for(0, action), name_for(2, action));
                assert_ne!(current, ticked, "{code} {action:?}");
                assert!(!current.starts_with("menu."), "{code}: {current}");
            }
            if *code == "en" {
                assert_eq!(
                    name_for(0, Action::RotatePagesClockwise),
                    "Rotate Current Page Clockwise"
                );
            }
        }
    }

    /// Every marking tool is in the Annotate menu, and the armed one alone is ticked there.
    #[test]
    fn annotate_menu_offers_every_tool_and_ticks_the_armed_one() {
        let strings = Strings::default();
        let tools = [
            Action::Draw,
            Action::TextBox,
            Action::Reader(Command::QuickNote),
            Action::Highlight,
            Action::Underline,
            Action::StrikeOut,
            Action::Squiggly,
            Action::Rectangle,
            Action::Circle,
            Action::Line,
            Action::Arrow,
        ];
        for armed in tools {
            let mut ctx = pdf_context(false);
            ctx.focus.tool = Some(armed);
            let menus = build(ctx, &strings);
            let annotate = menus
                .iter()
                .find(|m| m.name.as_ref() == strings.text("mobile.annotate"))
                .expect("Annotate menu present");
            let mut offered = Vec::new();
            for item in &annotate.items {
                if let MenuItem::Action {
                    action,
                    checked,
                    disabled,
                    ..
                } = item
                    && let Some(action) = Action::from_gpui_action(action.as_ref())
                    && tools.contains(&action)
                {
                    assert!(!disabled, "{action:?}");
                    assert_eq!(*checked, action == armed, "{action:?} with {armed:?} armed");
                    offered.push(action);
                }
            }
            assert_eq!(offered, tools);
        }
    }

    #[test]
    fn view_menu_does_not_tick_text_select_or_hand_while_draw_or_zoom_area_is_active() {
        let strings = Strings::default();
        let checked_in_view = |focus: Focus, target: Action| -> bool {
            let mut ctx = pdf_context(false);
            ctx.focus = focus;
            let menus = build(ctx, &strings);
            let view = menus
                .iter()
                .find(|m| m.name.as_ref() == strings.text("menu.view"))
                .expect("View menu present");
            view.items
                .iter()
                .find_map(|item| match item {
                    MenuItem::Action {
                        action, checked, ..
                    } if Action::from_gpui_action(action.as_ref()) == Some(target) => {
                        Some(*checked)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {target:?} in View menu"))
        };

        let base = pdf_context(false).focus;
        assert!(checked_in_view(base, Action::Reader(Command::TextSelect)));
        assert!(!checked_in_view(base, Action::Reader(Command::DragMode)));

        let drawing = Focus {
            tool: Some(Action::Draw),
            ..base
        };
        assert!(!checked_in_view(
            drawing,
            Action::Reader(Command::TextSelect)
        ));
        assert!(!checked_in_view(drawing, Action::Reader(Command::DragMode)));

        let hand_drawing = Focus {
            hand: true,
            tool: Some(Action::Draw),
            ..base
        };
        assert!(!checked_in_view(
            hand_drawing,
            Action::Reader(Command::TextSelect)
        ));
        assert!(!checked_in_view(
            hand_drawing,
            Action::Reader(Command::DragMode)
        ));

        let zooming = Focus {
            area: Some(Action::ZoomToArea),
            ..base
        };
        assert!(!checked_in_view(
            zooming,
            Action::Reader(Command::TextSelect)
        ));
        assert!(!checked_in_view(zooming, Action::Reader(Command::DragMode)));
    }

    #[test]
    fn edit_menu_disables_cut_copy_paste_when_nothing_is_selected_or_editable() {
        let strings = Strings::default();
        let edit_disabled = |ctx: MenuContext| -> (bool, bool, bool) {
            let menus = build(ctx, &strings);
            let edit = menus
                .iter()
                .find(|m| m.name.as_ref() == strings.text("menu.edit"))
                .expect("Edit menu present");
            let state = |want: OsAction| -> bool {
                edit.items
                    .iter()
                    .find_map(|item| match item {
                        MenuItem::Action {
                            os_action,
                            disabled,
                            ..
                        } if *os_action == Some(want) => Some(*disabled),
                        _ => None,
                    })
                    .expect("missing OS action in Edit menu")
            };
            (
                state(OsAction::Cut),
                state(OsAction::Copy),
                state(OsAction::Paste),
            )
        };

        // PDF focused, nothing selected: Cut, Copy, Paste all disabled.
        assert_eq!(edit_disabled(pdf_context(false)), (true, true, true));

        // PDF focused with text selection: Copy enabled; Cut and Paste stay disabled.
        let mut with_pdf_selection = pdf_context(false);
        with_pdf_selection.focus.has_selection = true;
        assert_eq!(edit_disabled(with_pdf_selection), (true, false, true));

        // Editable text field with no selection: Paste enabled; Cut and Copy disabled.
        let field_empty = MenuContext {
            text_edit: Some(field::EditState {
                can_cut: false,
                can_copy: false,
                can_paste: true,
                ..Default::default()
            }),
            ..pdf_context(false)
        };
        assert_eq!(edit_disabled(field_empty), (true, true, false));

        // Editable text field with selection: Cut, Copy, Paste all enabled.
        let field_selected = MenuContext {
            text_edit: Some(field::EditState {
                can_cut: true,
                can_copy: true,
                can_paste: true,
                ..Default::default()
            }),
            ..pdf_context(false)
        };
        assert_eq!(edit_disabled(field_selected), (false, false, false));

        // Read-only text field with selection: Copy enabled; Cut and Paste disabled.
        let field_readonly = MenuContext {
            text_edit: Some(field::EditState {
                can_cut: false,
                can_copy: true,
                can_paste: false,
                ..Default::default()
            }),
            ..pdf_context(false)
        };
        assert_eq!(edit_disabled(field_readonly), (true, false, true));
    }

    #[test]
    fn save_log_follows_show_log_even_without_a_document() {
        for (index, (code, _)) in super::super::catalog::LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            assert!(strings.text("menu.saveLog").ends_with('…'), "{code}");
            assert_ne!(
                strings.text("menu.logFileName"),
                "menu.logFileName",
                "{code}"
            );
            for is_mac in [false, true] {
                for (start, modal) in [(false, false), (true, false), (false, true), (true, true)] {
                    let mut context = pdf_context(is_mac);
                    if start {
                        context.focus = Focus::default();
                    }
                    context.focus.modal = modal;
                    let menus = build(context, &strings);
                    let help = menus
                        .iter()
                        .find(|menu| menu.name.as_ref() == strings.text("menu.help"))
                        .unwrap();
                    let mut actions = Vec::new();
                    collect_items(&help.items, &mut actions);
                    let show = actions
                        .iter()
                        .position(|(_, action, _)| action.as_any().is::<commands::ShowLog>())
                        .unwrap();
                    let (name, action, disabled) = actions[show + 1];
                    assert_eq!(name, strings.text("menu.saveLog"));
                    assert!(action.as_any().is::<commands::SaveLog>());
                    assert_eq!(disabled, modal);
                    assert_eq!(
                        crate::shell::menu_icons::gpui_action(action),
                        "ph:floppy-disk"
                    );
                }
            }
        }
    }

    /// The rows of a menu as a reader sees them; a submenu lists its own rows.
    fn rows(items: &[MenuItem]) -> Vec<String> {
        let mut rows = Vec::new();
        for item in items {
            match item {
                MenuItem::Separator => rows.push("-".to_owned()),
                MenuItem::Action { name, .. } => rows.push(name.to_string()),
                MenuItem::SystemMenu(menu) => rows.push(menu.name.to_string()),
                MenuItem::Submenu(menu) => {
                    rows.push(format!("{} >", menu.name));
                    rows.extend(self::rows(&menu.items));
                    rows.push("<".to_owned());
                }
            }
        }
        rows
    }

    #[test]
    fn help_starts_with_help_and_keeps_diagnostics_together() {
        let help = |is_mac| {
            let menus = build(pdf_context(is_mac), &Strings::default());
            rows(&menus.last().expect("Help menu present").items)
        };
        let first = [
            "Search Commands…",
            "-",
            "EVB Viewer Guide",
            "Keyboard Shortcuts",
            "Report a Problem…",
            "-",
            "Troubleshooting >",
            "Show Log",
            "Save Log…",
            "<",
            "-",
        ];
        assert_eq!(
            help(false),
            [
                &first[..],
                &["Check for Updates…", "Acknowledgements", "About EVB Viewer"]
            ]
            .concat()
        );
        // macOS has About and Check for Updates in the application menu.
        assert_eq!(help(true), [&first[..], &["Acknowledgements"]].concat());

        // Search Commands is enabled whenever a window is open (even on Start) and disabled without one.
        for (has_window, expected_disabled) in [(true, false), (false, true)] {
            let mut ctx = pdf_context(false);
            ctx.has_window = has_window;
            ctx.focus = Focus::default();
            let menus = build(ctx, &Strings::default());
            let mut actions = Vec::new();
            collect_actions(&menus, &mut actions);
            let row = actions
                .iter()
                .find(|(_, a, _)| Action::from_gpui_action(*a) == Some(Action::SearchCommands))
                .expect("Search Commands in Help menu");
            assert_eq!(row.2, expected_disabled, "has_window={has_window}");
        }
    }

    #[test]
    fn task_manager_stands_once_near_the_end_of_window() {
        for (is_mac, end) in [
            (true, &["-", "Task Manager", "-", "Bring All to Front"][..]),
            (false, &["-", "Task Manager"][..]),
        ] {
            let menus = build(pdf_context(is_mac), &Strings::default());
            let window = menus.iter().find(|menu| menu.name == "Window").unwrap();
            assert!(
                rows(&window.items)
                    .ends_with(&end.iter().map(|s| s.to_string()).collect::<Vec<_>>())
            );
            let all = menus.iter().flat_map(|menu| rows(&menu.items));
            assert_eq!(all.filter(|row| row == "Task Manager").count(), 1);
        }
    }

    #[test]
    fn help_and_macos_items_are_translated_in_every_language() {
        let english = Strings::default();
        for (index, (code, _)) in super::super::catalog::LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            let menus = build(pdf_context(true), &strings);
            let app = rows(&menus[0].items);
            let hide = strings.text("menu.hideApp");
            assert!(hide.contains(crate::version::product_name()), "{code}");
            assert!(app.contains(&hide.to_owned()), "{code}");
            let mut shown = app;
            shown.extend(menus.iter().flat_map(|menu| rows(&menu.items)));
            for key in [
                "menu.searchCommands",
                "menu.guide",
                "menu.reportProblem",
                "menu.hideApp",
                "menu.hideOthers",
                "menu.showAll",
                "menu.nextTab",
                "menu.previousTab",
            ] {
                assert!(
                    shown.contains(&strings.text(key).to_owned()),
                    "{code}: {key}"
                );
                if *code != "en" {
                    assert_ne!(strings.text(key), english.text(key), "{code}: {key}");
                }
            }
            assert!(shown.contains(&strings.text("menu.services").to_owned()));
            assert!(shown.contains(&strings.text("menu.zoomWindow").to_owned()));
        }
    }

    #[test]
    fn new_whiteboard_lives_in_file_menu_below_new_tab_not_view_menu() {
        let strings = Strings::default();
        for is_mac in [true, false] {
            for has_window in [true, false] {
                let mut ctx = pdf_context(is_mac);
                ctx.has_window = has_window;
                if !has_window {
                    ctx.focus = Focus::default();
                }
                let menus = build(ctx, &strings);
                let file = menus
                    .iter()
                    .find(|m| m.name.as_ref() == strings.text("menu.file"))
                    .expect("File menu present");
                let mut file_actions = Vec::new();
                collect_items(&file.items, &mut file_actions);
                let new_tab = file_actions
                    .iter()
                    .position(|(_, a, _)| Action::from_gpui_action(*a) == Some(Action::NewTab))
                    .expect("New Tab in File menu");
                let (name, action, disabled) = file_actions[new_tab + 1];
                assert_eq!(name, strings.text("menu.newWhiteboard"));
                assert_eq!(
                    Action::from_gpui_action(action),
                    Some(Action::NewWhiteboard)
                );
                assert!(
                    !disabled,
                    "File > New Whiteboard must stay enabled (is_mac={is_mac}, has_window={has_window})"
                );

                let view = menus
                    .iter()
                    .find(|m| m.name.as_ref() == strings.text("menu.view"))
                    .expect("View menu present");
                let mut view_actions = Vec::new();
                collect_items(&view.items, &mut view_actions);
                assert!(
                    view_actions.iter().all(
                        |(_, a, _)| Action::from_gpui_action(*a) != Some(Action::NewWhiteboard)
                    ),
                    "View menu must not contain New Whiteboard (is_mac={is_mac})"
                );
            }
        }
    }

    #[test]
    fn window_menu_turns_tabs_only_when_there_is_another_one() {
        let strings = Strings::default();
        for (tabs, disabled) in [(1, true), (2, false)] {
            let mut context = pdf_context(false);
            context.focus.tabs = tabs;
            let menus = build(context, &strings);
            let mut actions = Vec::new();
            collect_actions(&menus, &mut actions);
            for action in [Action::NextTab, Action::PreviousTab] {
                let row = actions
                    .iter()
                    .find(|(_, a, _)| Action::from_gpui_action(*a) == Some(action))
                    .unwrap_or_else(|| panic!("{action:?} in the Window menu"));
                assert_eq!(row.2, disabled, "{action:?} with {tabs} tabs");
            }
        }
    }
}
