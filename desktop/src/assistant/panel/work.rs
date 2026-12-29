//! Collapsible work groups (`AssistantWorkGroup.vue` + `assistantWorkPresentation.ts`
//! parity): groups consecutive tool and reasoning steps into a Track H `ui::Disclosure`
//! with Stable's verb presentation, priority ordering, step count badge, and nested
//! monospace tool details.
use super::timeline::render_markdown;
use crate::{
    assistant::{
        chat::{DocumentTab, WorkItem, WorkItemKind, WorkItemStatus},
        runtime::CopiedTarget,
    },
    shell::{
        catalog::Strings,
        status::{Message as _, Voice},
        theme::{KeyboardControl, Theme},
    },
    ui::{mono_font, tokens},
};
use gpui::{
    AnyElement, App, ClickEvent, FocusHandle, MouseButton, Role, SharedString, Window, div,
    prelude::*, px, svg,
};
use std::rc::Rc;

/// Phosphor stop-circle icon registered in `icons.rs` (matches `AssistantWorkGroup.vue`).
pub(super) const INTERRUPTED_WORK_ICON: &str = "ph:stop-circle";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkState {
    Running,
    Unconfirmed,
    ReadFailed,
    Completed,
    Failed,
    Interrupted,
}

impl WorkState {
    pub(super) const fn status_key(self) -> Option<&'static str> {
        match self {
            Self::Running | Self::Completed | Self::ReadFailed => None,
            Self::Unconfirmed => Some("assistant.toolPhaseUnconfirmed"),
            Self::Failed => Some("assistant.toolPhaseFailed"),
            Self::Interrupted => Some("assistant.interrupted"),
        }
    }

    pub(super) const fn icon(self) -> &'static str {
        match self {
            Self::Running => "ph:circle-notch",
            Self::Completed => "ph:check",
            Self::Unconfirmed | Self::ReadFailed => "ph:info",
            Self::Failed => "ph:warning-circle",
            Self::Interrupted => INTERRUPTED_WORK_ICON,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum WorkKind {
    Workspace,
    Inspect,
    Read,
    Search,
    Navigate,
    Capabilities,
    Preview,
    Action,
    Web,
    Tool,
    Reasoning,
}

impl WorkKind {
    pub(super) const fn label_keys(self) -> (&'static str, &'static str) {
        match self {
            Self::Workspace => (
                "assistant.work.workspaceActive",
                "assistant.work.workspaceDone",
            ),
            Self::Inspect => ("assistant.work.inspectActive", "assistant.work.inspectDone"),
            Self::Read => ("assistant.work.readActive", "assistant.work.readDone"),
            Self::Search => ("assistant.work.searchActive", "assistant.work.searchDone"),
            Self::Navigate => (
                "assistant.work.navigateActive",
                "assistant.work.navigateDone",
            ),
            Self::Capabilities => (
                "assistant.work.capabilitiesActive",
                "assistant.work.capabilitiesDone",
            ),
            Self::Preview => ("assistant.work.previewActive", "assistant.work.previewDone"),
            Self::Action => ("assistant.work.actionActive", "assistant.work.actionDone"),
            Self::Web => ("assistant.work.webActive", "assistant.work.webDone"),
            Self::Tool => ("assistant.work.toolActive", "assistant.work.toolDone"),
            Self::Reasoning => (
                "assistant.work.reasoningActive",
                "assistant.work.reasoningDone",
            ),
        }
    }
}

/// EVB's MCP tool names and Codex item types mapped to work categories
/// (matches `TOOL_KINDS` in `assistantWorkPresentation.ts`).
pub(super) const TOOL_KINDS: &[(&str, WorkKind)] = &[
    ("evb_workspace_snapshot", WorkKind::Workspace),
    ("evb_viewer_open_documents", WorkKind::Workspace),
    ("evb_document_readiness", WorkKind::Inspect),
    ("evb_inspect_document_text", WorkKind::Inspect),
    ("evb_job_status", WorkKind::Inspect),
    ("evb_read_document_pages", WorkKind::Read),
    ("evb_read_resource", WorkKind::Read),
    ("evb_search_document", WorkKind::Search),
    ("evb_viewer_search_open_document", WorkKind::Search),
    ("evb_activate_tab", WorkKind::Navigate),
    ("evb_go_to_page", WorkKind::Navigate),
    ("evb_list_capabilities", WorkKind::Capabilities),
    ("evb_describe_capability", WorkKind::Capabilities),
    ("evb_read_action", WorkKind::Read),
    ("evb_run_action", WorkKind::Action),
    ("webSearch", WorkKind::Web),
];

/// Finished group summary priority: most impactful action wins
/// (matches `SUMMARY_PRIORITY` in `assistantWorkPresentation.ts`).
pub(super) const SUMMARY_PRIORITY: &[WorkKind] = &[
    WorkKind::Action,
    WorkKind::Preview,
    WorkKind::Navigate,
    WorkKind::Search,
    WorkKind::Read,
    WorkKind::Inspect,
    WorkKind::Workspace,
    WorkKind::Capabilities,
    WorkKind::Web,
    WorkKind::Tool,
    WorkKind::Reasoning,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WorkPresentation {
    pub state: WorkState,
    pub label_key: &'static str,
    pub status_key: Option<&'static str>,
}

fn work_state(status: WorkItemStatus) -> WorkState {
    match status {
        WorkItemStatus::Streaming => WorkState::Running,
        WorkItemStatus::Unconfirmed => WorkState::Unconfirmed,
        WorkItemStatus::Completed => WorkState::Completed,
        WorkItemStatus::Failed => WorkState::Failed,
        WorkItemStatus::Interrupted => WorkState::Interrupted,
    }
}

fn work_kind(item: &WorkItem) -> WorkKind {
    if item.kind == WorkItemKind::Reasoning {
        return WorkKind::Reasoning;
    }
    if item.dry_run {
        return WorkKind::Preview;
    }
    // Claude reports MCP tools as `mcp__<server>__<tool>`.
    let name = item
        .tool_name
        .as_deref()
        .and_then(|raw| raw.rsplit("__").next())
        .unwrap_or("");
    TOOL_KINDS
        .iter()
        .find_map(|(tool, kind)| (*tool == name).then_some(*kind))
        .unwrap_or(WorkKind::Tool)
}

fn write_label_key(item: &WorkItem) -> Option<&'static str> {
    if item.dry_run || work_kind(item) != WorkKind::Action {
        return None;
    }
    let Some(id) = item.action.as_deref() else {
        return Some("assistant.work.actionDone");
    };
    let (_, risk) = crate::assistant::mcp::capability_info(id)?;
    matches!(risk, "write" | "destructive" | "longRunning").then_some(match id {
        "file.save" => "toolbar.save",
        "file.save_as" => "toolbar.saveAs",
        "file.repair_save" => "menu.repairAndSave",
        "history.undo" => "toolbar.undo",
        "history.redo" => "toolbar.redo",
        _ if id.starts_with("bookmarks.") => "sidebar.bookmarks",
        _ if id.starts_with("annotation.") => "toolbar.annotations",
        _ if id.starts_with("page_labels.") => "pageNumbering.numberPages",
        _ => "assistant.work.actionDone",
    })
}

fn present(kind: WorkKind, state: WorkState, label: Option<&'static str>) -> WorkPresentation {
    let (active, done) = kind.label_keys();
    WorkPresentation {
        state,
        label_key: label.unwrap_or(match state {
            WorkState::Running => active,
            WorkState::ReadFailed => "assistant.work.readFailed",
            WorkState::Unconfirmed => "assistant.work.toolDone",
            _ => done,
        }),
        status_key: state.status_key(),
    }
}

/// Plain-word active phase for the single busy line of a running turn, derived
/// from the latest action so tool completions and model waits never flash "done".
pub(super) fn active_phase_key(items: &[&WorkItem]) -> Option<&'static str> {
    let item = items
        .iter()
        .rev()
        .find(|i| i.kind != WorkItemKind::Reasoning)
        .or_else(|| items.last())?;
    // A finished write would claim to go on, such as "Saving" through a long answer.
    if item.status != WorkItemStatus::Streaming && write_label_key(item).is_some() {
        return Some(WorkKind::Reasoning.label_keys().0);
    }
    if let Some(id) = item.action.as_deref() {
        if let Some(sub) = id
            .strip_prefix("bookmarks.")
            .or_else(|| id.strip_prefix("toc."))
        {
            return Some(match sub {
                "read" | "preview_tree" => "assistant.work.phaseMatchingContents",
                "add" | "add_batch" | "apply_plan" | "set_tree" if !item.dry_run => {
                    "assistant.work.phaseAddingBookmarks"
                }
                _ if item.dry_run => "assistant.work.previewActive",
                _ => "assistant.work.actionActive",
            });
        }
        if let Some(sub) = id
            .strip_prefix("page_labels.")
            .or_else(|| id.strip_prefix("page_numbering."))
        {
            return Some(match sub {
                "read" | "preview" => "assistant.work.phaseCheckingPageNumbers",
                _ if item.dry_run => "assistant.work.previewActive",
                _ => "assistant.work.actionActive",
            });
        }
        if matches!(id, "file.save" | "file.save_as" | "file.repair_save") && !item.dry_run {
            return Some("assistant.work.phaseSaving");
        }
        if matches!(
            id.strip_prefix("document."),
            Some("read_pages" | "read_opening_page" | "capture_page_image")
        ) {
            return Some("assistant.work.phaseReadingPages");
        }
    }
    if let Some(target) = item.target.as_deref()
        && target.contains("page-labels")
    {
        return Some("assistant.work.phaseCheckingPageNumbers");
    }
    let kind = work_kind(item);
    Some(match kind {
        WorkKind::Read | WorkKind::Navigate => "assistant.work.phaseReadingPages",
        _ => kind.label_keys().0,
    })
}

pub(super) fn describe_work_item(item: &WorkItem) -> WorkPresentation {
    let label = write_label_key(item).filter(|&k| k != "assistant.work.actionDone");
    present(work_kind(item), work_state(item.status), label)
}

pub(super) type Settlements<'a> = std::collections::HashMap<(u64, &'a str, &'a str), u64>;

/// Records, in a single O(n) pass over a conversation's work items, the highest
/// completed `WorkItem.id` for each `(turn, action, target)` allowlisted write.
pub(super) fn write_settlements(items: &[WorkItem]) -> Settlements<'_> {
    let mut map = Settlements::new();
    for item in items {
        if !item.dry_run
            && item.status == WorkItemStatus::Completed
            && write_label_key(item).is_some()
            && let (Some(action), Some(target)) = (item.action.as_deref(), item.target.as_deref())
            && crate::assistant::mcp::can_settle_write(action)
        {
            map.entry((item.turn, action, target))
                .and_modify(|last| *last = (*last).max(item.id))
                .or_insert(item.id);
        }
    }
    map
}

pub(super) fn summarize_work<T: std::borrow::Borrow<WorkItem>>(
    items: &[T],
    turn_outcome: Option<WorkItemStatus>,
    settlements: &Settlements<'_>,
) -> WorkPresentation {
    use WorkItemStatus::{Failed, Interrupted, Streaming, Unconfirmed};
    let all = || items.iter().map(std::borrow::Borrow::borrow);
    if let Some(running) = all().rfind(|i| i.status == Streaming) {
        return describe_work_item(running);
    }
    if let Some(w) = all().rfind(|i| {
        write_label_key(i).is_some()
            && (i.status == Unconfirmed
                || (matches!(i.status, Failed | Interrupted)
                    && !matches!(
                        (i.action.as_deref(), i.target.as_deref()),
                        (Some(id), Some(target))
                            if crate::assistant::mcp::can_settle_write(id)
                                && settlements
                                    .get(&(i.turn, id, target))
                                    .is_some_and(|&last| last > i.id)
                    )))
    }) {
        return describe_work_item(w);
    }
    let pick = |ok: bool| {
        SUMMARY_PRIORITY
            .iter()
            .copied()
            .find(|c| all().any(|i| (!ok || i.status != Failed) && work_kind(i) == *c))
    };
    let kind = pick(true).or_else(|| pick(false)).unwrap_or(WorkKind::Tool);
    // A later group may recover. Describe only this attempt, without a success check.
    if kind == WorkKind::Read && all().all(|i| i.status == Failed) {
        return present(kind, WorkState::ReadFailed, None);
    }
    let state = match turn_outcome {
        Some(outcome) => work_state(outcome),
        None if all().any(|i| i.status == Interrupted) => WorkState::Interrupted,
        None if all().any(|i| i.status == Unconfirmed) => WorkState::Unconfirmed,
        None => WorkState::Completed,
    };
    present(kind, state, None)
}

type WorkToggleHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

#[derive(IntoElement)]
struct WorkGroupTrigger {
    group_id: u64,
    spoken: SharedString,
    summary_label: String,
    summary_status: Option<String>,
    elapsed_label: Option<String>,
    mono: &'static str,
    steps_label: Option<String>,
    summary_icon: &'static str,
    summary_icon_color: gpui::Hsla,
    summary_status_color: gpui::Hsla,
    open: bool,
    theme: Theme,
    on_toggle: WorkToggleHandler,
}

impl RenderOnce for WorkGroupTrigger {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let group_id = self.group_id;
        let open = self.open;
        let theme = self.theme;
        let focus_handle: FocusHandle = window
            .use_keyed_state(("assistant-work-focus", group_id), cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();
        let click_focus = focus_handle.clone();
        let click_toggle = self.on_toggle.clone();
        let hover_fg = theme.text;

        div()
            .id(SharedString::from(format!(
                "assistant-work-disclosure-{group_id}-trigger"
            )))
            .debug_selector(move || format!("assistant-work-disclosure-{group_id}-trigger"))
            .role(Role::Button)
            .aria_label(self.spoken)
            .aria_expanded(open)
            .track_focus(&focus_handle)
            .keyboard_control(theme)
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .min_h(px(tokens::SPACE_16XL))
            .gap(px(tokens::SPACE_LG))
            .rounded(px(tokens::RADIUS_MD))
            .text_size(px(tokens::TEXT_SIZE_BODY_SM))
            .text_color(theme.muted)
            .hover(move |s| s.text_color(hover_fg))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(move |_: &ClickEvent, window, cx| {
                window.focus(&click_focus, cx);
                click_toggle(!open, window, cx);
            })
            .child(
                div()
                    .debug_selector(move || format!("assistant-work-icon-{group_id}"))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(tokens::ICON_SIZE_XS))
                    .child(crate::ui::motion::icon(
                        self.summary_icon,
                        px(tokens::ICON_SIZE_XS),
                        self.summary_icon_color,
                    )),
            )
            .child(
                div()
                    .debug_selector(move || format!("assistant-work-label-{group_id}"))
                    .min_w_0()
                    .truncate()
                    .child(self.summary_label),
            )
            .when_some(self.elapsed_label, |row, elapsed| {
                row.child(
                    div()
                        .debug_selector(move || format!("assistant-work-elapsed-{group_id}"))
                        .flex_none()
                        .font_family(self.mono)
                        .text_size(px(tokens::TEXT_SIZE_KICKER))
                        .text_color(theme.dimmed)
                        .child(elapsed),
                )
            })
            .when_some(self.summary_status, |row, status| {
                row.child(
                    div()
                        .flex_none()
                        .text_color(self.summary_status_color)
                        .child(status),
                )
            })
            .when_some(self.steps_label, |row, steps| {
                row.child(
                    div()
                        .debug_selector(move || format!("assistant-work-steps-{group_id}"))
                        .flex_none()
                        .text_color(theme.dimmed)
                        .child(steps),
                )
            })
            .child(
                div()
                    .debug_selector(move || format!("assistant-work-caret-{group_id}"))
                    .flex()
                    .flex_none()
                    .items_center()
                    .child(crate::ui::motion::caret(
                        svg()
                            .size(px(tokens::ICON_SIZE_XS))
                            .flex_none()
                            .text_color(theme.dimmed),
                        open,
                    )),
            )
    }
}

/// Colour for one inner step row's icon and status word. The step's name
/// always stays in normal muted ink; red is reserved strictly for the final
/// unrecovered error of a failed turn.
fn work_entry_colors(
    summary_state: WorkState,
    entry_state: WorkState,
    is_final_error: bool,
    theme: Theme,
) -> (gpui::Hsla, gpui::Hsla) {
    if summary_state == WorkState::Failed && entry_state == WorkState::Failed && is_final_error {
        (theme.error, theme.error)
    } else {
        (theme.muted, theme.dimmed)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_work_group(
    owner: &DocumentTab,
    instance: &str,
    group_id: u64,
    items: &[&WorkItem],
    turn_outcome: Option<WorkItemStatus>,
    settlements: &Settlements<'_>,
    open: bool,
    on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static,
    panel_copied: Option<&CopiedTarget>,
    strings: &Strings,
    theme: Theme,
    cx: &App,
) -> AnyElement {
    let summary = summarize_work(items, turn_outcome, settlements);
    let summary_label = strings.text(summary.label_key).to_owned();
    let summary_status = summary
        .status_key
        .map(|status_key| strings.text(status_key).to_owned());
    let steps_label = (items.len() > 1).then(|| strings.count("assistant.work.steps", items.len()));

    let summary_icon_color = if summary.state == WorkState::Failed {
        theme.error
    } else {
        theme.muted
    };
    let summary_status_color = if summary.state == WorkState::Failed {
        theme.error
    } else {
        theme.dimmed
    };

    let mut spoken = summary_label.clone();
    if let Some(status) = &summary_status {
        spoken.push(' ');
        spoken.push_str(status);
    }
    if let Some(steps) = &steps_label {
        spoken.push(' ');
        spoken.push_str(steps);
    }

    // When expanded, the running child entry owns the single spinner so the group
    // header and child never spin two loading circles simultaneously.
    let summary_icon = if open && summary.state == WorkState::Running {
        "ph:dots-three"
    } else {
        summary.state.icon()
    };
    let trigger = WorkGroupTrigger {
        group_id,
        spoken: SharedString::from(spoken),
        summary_label,
        summary_status,
        elapsed_label: None,
        mono: mono_font(cx),
        steps_label,
        summary_icon,
        summary_icon_color,
        summary_status_color,
        open,
        theme,
        on_toggle: Rc::new(on_toggle),
    };

    let mut group = div()
        .id(("assistant-work-group", group_id))
        .debug_selector(move || format!("assistant-work-group-{group_id}"))
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .pb(px(tokens::SPACE_3XL))
        .child(trigger);

    if open && !items.is_empty() {
        group = group.child(render_work_entries(
            owner,
            instance,
            group_id,
            items,
            summary.state,
            panel_copied,
            strings,
            theme,
            cx,
        ));
    }

    group.into_any_element()
}

/// One stable busy line for the active turn, from send to final answer.
/// Never shows a checkmark or "done" before the turn ends; single actions stay
/// expandable underneath.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_active_turn_work(
    owner: &DocumentTab,
    instance: &str,
    group_id: u64,
    label: String,
    elapsed_label: Option<String>,
    items: &[&WorkItem],
    open: bool,
    on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static,
    panel_copied: Option<&CopiedTarget>,
    strings: &Strings,
    theme: Theme,
    cx: &App,
) -> AnyElement {
    let steps_label = (items.len() > 1).then(|| strings.count("assistant.work.steps", items.len()));
    let mut spoken = label.clone();
    if let Some(steps) = &steps_label {
        spoken.push(' ');
        spoken.push_str(steps);
    }
    let mono = mono_font(cx);
    if items.is_empty() {
        return div()
            .id("assistant-status")
            .debug_selector(|| "assistant-status".to_owned())
            .message(Voice::Status, spoken)
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .min_h(px(tokens::SPACE_16XL))
            .pb(px(tokens::SPACE_3XL))
            .gap(px(tokens::SPACE_LG))
            .text_size(px(tokens::TEXT_SIZE_BODY_SM))
            .text_color(theme.muted)
            .child(crate::ui::motion::icon(
                WorkState::Running.icon(),
                px(tokens::ICON_SIZE_XS),
                theme.muted,
            ))
            .child(div().min_w_0().truncate().child(label))
            .when_some(elapsed_label, |row, elapsed| {
                row.child(
                    div()
                        .flex_none()
                        .font_family(mono)
                        .text_size(px(tokens::TEXT_SIZE_KICKER))
                        .text_color(theme.dimmed)
                        .child(elapsed),
                )
            })
            .into_any_element();
    }

    let child_spinning = open && items.iter().any(|i| i.status == WorkItemStatus::Streaming);
    let summary_icon = if child_spinning {
        "ph:dots-three"
    } else {
        WorkState::Running.icon()
    };
    let live_status = label.clone();
    let trigger = WorkGroupTrigger {
        group_id,
        spoken: SharedString::from(spoken),
        summary_label: label,
        summary_status: None,
        elapsed_label,
        mono,
        steps_label,
        summary_icon,
        summary_icon_color: theme.muted,
        summary_status_color: theme.dimmed,
        open,
        theme,
        on_toggle: Rc::new(on_toggle),
    };
    let mut group = div()
        .id("assistant-status")
        .debug_selector(|| "assistant-status".to_owned())
        .relative()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .pb(px(tokens::SPACE_3XL))
        .child(
            div()
                .id("assistant-status-live")
                .absolute()
                .top_0()
                .left_0()
                .size(px(1.))
                .overflow_hidden()
                .opacity(0.)
                .message(Voice::Status, live_status),
        )
        .child(trigger);
    if open {
        group = group.child(render_work_entries(
            owner,
            instance,
            group_id,
            items,
            WorkState::Running,
            panel_copied,
            strings,
            theme,
            cx,
        ));
    }
    group.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_work_entries(
    owner: &DocumentTab,
    instance: &str,
    group_id: u64,
    items: &[&WorkItem],
    summary_state: WorkState,
    panel_copied: Option<&CopiedTarget>,
    strings: &Strings,
    theme: Theme,
    cx: &App,
) -> AnyElement {
    #[cfg(test)]
    BUILT_WORK_ENTRIES.with(|n| n.set(n.get() + items.len()));
    let mono = mono_font(cx);
    let final_error_id = (summary_state == WorkState::Failed)
        .then(|| {
            items
                .iter()
                .rev()
                .find(|i| i.status == WorkItemStatus::Failed)
                .map(|i| i.id)
        })
        .flatten();
    let entries: Vec<AnyElement> = items
        .iter()
        .enumerate()
        .map(|(entry_index, item)| {
            let desc = describe_work_item(item);
            let entry_label = strings.text(desc.label_key).to_owned();
            let entry_status = desc.status_key.map(|key| strings.text(key).to_owned());
            let detail_text = item
                .detail
                .as_deref()
                .filter(|detail| !detail.trim().is_empty())
                .or_else(|| (!item.text.trim().is_empty()).then_some(item.text.as_str()));
            let (icon_color, status_color) = work_entry_colors(
                summary_state,
                desc.state,
                final_error_id == Some(item.id),
                theme,
            );

            let mut entry = div()
                .id(("assistant-work-entry", item.id))
                .debug_selector(move || format!("assistant-work-entry-{group_id}-{entry_index}"))
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(px(tokens::SPACE_SM))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .w_full()
                        .min_w_0()
                        .min_h(px(tokens::SPACE_16XL))
                        .gap(px(tokens::SPACE_LG))
                        .child(crate::ui::motion::icon(
                            desc.state.icon(),
                            px(tokens::ICON_SIZE_XS),
                            icon_color,
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM))
                                .text_color(theme.muted)
                                .child(entry_label),
                        )
                        .when_some(entry_status, |row, status| {
                            row.child(
                                div()
                                    .flex_none()
                                    .text_size(px(tokens::TEXT_SIZE_BODY_SM))
                                    .text_color(status_color)
                                    .child(status),
                            )
                        }),
                );

            if item.kind == WorkItemKind::Reasoning {
                if !item.text.trim().is_empty() {
                    let markdown_slot = usize::MAX.saturating_sub(item.id as usize);
                    entry = entry.child(div().w_full().min_w_0().child(render_markdown(
                        owner,
                        instance,
                        markdown_slot,
                        &item.text,
                        panel_copied,
                        cx,
                    )));
                }
            } else {
                let tool_label = item.action.as_deref().or(item.tool_name.as_deref());
                if let Some(tool_name) = tool_label.filter(|t| !t.is_empty()) {
                    entry = entry.child(
                        div()
                            .debug_selector(move || {
                                format!("assistant-work-tool-{group_id}-{entry_index}")
                            })
                            .mt(px(tokens::SPACE_SM))
                            .font_family(mono)
                            .text_size(px(tokens::TEXT_SIZE_MICRO))
                            .text_color(theme.dimmed)
                            .whitespace_normal()
                            .child(tool_name.to_owned()),
                    );
                }
                if let Some(detail) = detail_text {
                    entry = entry.child(
                        div()
                            .debug_selector(move || {
                                format!("assistant-work-detail-{group_id}-{entry_index}")
                            })
                            .mt(px(tokens::SPACE_SM))
                            .mb(px(tokens::SPACE_3XL))
                            .text_size(px(tokens::TEXT_SIZE_KICKER))
                            .text_color(theme.muted)
                            .whitespace_normal()
                            .child(detail.to_owned()),
                    );
                }
            }

            entry.into_any_element()
        })
        .collect();
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .ml(px(tokens::SPACE_LG))
        .pl(px(tokens::SPACE_9XL))
        .border_l_1()
        .border_color(theme.border)
        .children(entries)
        .into_any_element()
}

#[cfg(test)]
thread_local! {
    static BUILT_WORK_ENTRIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::{
        catalog::{LANGUAGES, Strings},
        settings::Settings,
    };
    use gpui::{Context, Modifiers, Render, TestAppContext, VisualTestContext, size};

    fn tool_item(id: u64, tool: &str, status: WorkItemStatus) -> WorkItem {
        WorkItem {
            id,
            turn: 1,
            before_message: 1,
            kind: WorkItemKind::Tool,
            status,
            call: None,
            tool_name: Some(tool.to_owned()),
            action: None,
            target: None,
            dry_run: false,
            detail: None,
            text: String::new(),
        }
    }

    fn action_item(id: u64, action: &str, status: WorkItemStatus) -> WorkItem {
        let mut item = tool_item(id, "evb_run_action", status);
        item.action = Some(action.to_owned());
        item.target = Some("canonical-default".into());
        item
    }

    fn summarize(items: &[WorkItem], turn_outcome: Option<WorkItemStatus>) -> WorkPresentation {
        let settlements = write_settlements(items);
        summarize_work(items, turn_outcome, &settlements)
    }

    fn reasoning_item(id: u64, status: WorkItemStatus, text: &str) -> WorkItem {
        WorkItem {
            id,
            turn: 1,
            before_message: 1,
            kind: WorkItemKind::Reasoning,
            status,
            call: None,
            tool_name: None,
            action: None,
            target: None,
            dry_run: false,
            detail: None,
            text: text.to_owned(),
        }
    }

    #[test]
    fn describe_work_item_maps_mcp_prefixed_known_tools_reasoning_and_fallback() {
        let mcp_search = describe_work_item(&tool_item(
            1,
            "mcp__evb-viewer__evb_search_document",
            WorkItemStatus::Streaming,
        ));
        assert_eq!(
            mcp_search,
            WorkPresentation {
                state: WorkState::Running,
                label_key: "assistant.work.searchActive",
                status_key: None,
            }
        );

        let web = describe_work_item(&tool_item(2, "webSearch", WorkItemStatus::Completed));
        assert_eq!(
            web,
            WorkPresentation {
                state: WorkState::Completed,
                label_key: "assistant.work.webDone",
                status_key: None,
            }
        );

        let unknown = describe_work_item(&tool_item(3, "custom_tool", WorkItemStatus::Failed));
        assert_eq!(
            unknown,
            WorkPresentation {
                state: WorkState::Failed,
                label_key: "assistant.work.toolDone",
                status_key: Some("assistant.toolPhaseFailed"),
            }
        );

        let reasoning = describe_work_item(&reasoning_item(
            4,
            WorkItemStatus::Interrupted,
            "Analyzing...",
        ));
        assert_eq!(
            reasoning,
            WorkPresentation {
                state: WorkState::Interrupted,
                label_key: "assistant.work.reasoningDone",
                status_key: Some("assistant.interrupted"),
            }
        );
    }

    #[test]
    fn recovered_read_uses_neutral_heading_while_unresolved_save_stays_named() {
        // Failed read, then successful retry in a completed turn -> neutral heading;
        // failed step stays visible in its own row.
        let read_retry = [
            tool_item(1, "evb_read_action", WorkItemStatus::Failed),
            tool_item(2, "evb_read_document_pages", WorkItemStatus::Completed),
        ];
        let failed_only = summarize(&read_retry[..1], Some(WorkItemStatus::Completed));
        assert_eq!(failed_only.label_key, "assistant.work.readFailed");
        assert_eq!(failed_only.state.icon(), "ph:info");
        assert_eq!(failed_only.status_key, None);
        let summary = summarize(&read_retry, Some(WorkItemStatus::Completed));
        assert_eq!(summary.state, WorkState::Completed);
        assert_eq!(summary.label_key, "assistant.work.readDone");
        assert_eq!(summary.status_key, None);
        assert_eq!(describe_work_item(&read_retry[0]).state, WorkState::Failed);

        // Even a failed read at the end of a group stays neutral when the turn ended Done.
        let trailing_failed_read = [
            action_item(1, "bookmarks.apply_plan", WorkItemStatus::Completed),
            tool_item(2, "evb_inspect_document_text", WorkItemStatus::Failed),
        ];
        let done_summary = summarize(&trailing_failed_read, Some(WorkItemStatus::Completed));
        assert_eq!(done_summary.state, WorkState::Completed);
        assert_eq!(done_summary.label_key, "assistant.work.actionDone");
        assert_eq!(
            describe_work_item(&trailing_failed_read[1]).state,
            WorkState::Failed
        );

        // 1. Failed write settled by a later Completed step with the SAME action id -> neutral
        // heading; failed step stays visible in its own row.
        let retried_write = [
            action_item(1, "bookmarks.apply_plan", WorkItemStatus::Failed),
            action_item(2, "bookmarks.apply_plan", WorkItemStatus::Completed),
        ];
        assert_eq!(
            summarize(&retried_write, Some(WorkItemStatus::Completed)),
            WorkPresentation {
                state: WorkState::Completed,
                label_key: "assistant.work.actionDone",
                status_key: None,
            }
        );
        assert_eq!(
            describe_work_item(&retried_write[0]),
            WorkPresentation {
                state: WorkState::Failed,
                label_key: "sidebar.bookmarks",
                status_key: Some("assistant.toolPhaseFailed"),
            }
        );
        // Earlier Completed does NOT settle a later Failed write.
        let failed_after_ok = [
            action_item(1, "bookmarks.apply_plan", WorkItemStatus::Completed),
            action_item(2, "bookmarks.apply_plan", WorkItemStatus::Failed),
        ];
        assert_eq!(
            summarize(&failed_after_ok, Some(WorkItemStatus::Completed)).state,
            WorkState::Failed
        );

        // 2. Unconfirmed write is NEVER settled by a later step (even the SAME action id).
        for later in [
            action_item(2, "file.save", WorkItemStatus::Completed),
            action_item(2, "bookmarks.apply_plan", WorkItemStatus::Completed),
        ] {
            let steps = [
                action_item(1, "file.save", WorkItemStatus::Unconfirmed),
                later,
            ];
            assert_eq!(
                summarize(&steps, Some(WorkItemStatus::Completed)),
                WorkPresentation {
                    state: WorkState::Unconfirmed,
                    label_key: "toolbar.save",
                    status_key: Some("assistant.toolPhaseUnconfirmed"),
                }
            );
        }

        // 3. Another action NEVER settles a Failed write.
        let other_action = [
            action_item(1, "file.save", WorkItemStatus::Failed),
            action_item(2, "bookmarks.apply_plan", WorkItemStatus::Completed),
        ];
        assert_eq!(
            summarize(&other_action, Some(WorkItemStatus::Completed)),
            WorkPresentation {
                state: WorkState::Failed,
                label_key: "toolbar.save",
                status_key: Some("assistant.toolPhaseFailed"),
            }
        );

        // 4. A write step WITHOUT a provable identity (missing action id or missing target)
        // is settled by nothing.
        for later in [
            tool_item(2, "evb_run_action", WorkItemStatus::Completed),
            action_item(2, "bookmarks.apply_plan", WorkItemStatus::Completed),
        ] {
            let steps = [
                tool_item(1, "evb_run_action", WorkItemStatus::Failed),
                later,
            ];
            assert_eq!(
                summarize(&steps, Some(WorkItemStatus::Completed)),
                WorkPresentation {
                    state: WorkState::Failed,
                    label_key: "assistant.work.actionDone",
                    status_key: Some("assistant.toolPhaseFailed"),
                }
            );
        }
        let mut missing_target_fail = action_item(1, "file.save", WorkItemStatus::Failed);
        missing_target_fail.target = None;
        let mut missing_target_ok = action_item(2, "file.save", WorkItemStatus::Completed);
        missing_target_ok.target = None;
        assert_eq!(
            summarize(
                &[missing_target_fail, missing_target_ok],
                Some(WorkItemStatus::Completed)
            )
            .state,
            WorkState::Failed
        );

        // 5. Same allowlisted action on a DIFFERENT tab does NOT settle; a corrected retry of
        // bookmarks.apply_plan on the SAME tab DOES settle.
        let save_t1 = crate::assistant::providers::action_target(
            "file.save",
            &serde_json::json!({"id": "file.save", "tabId": "t1"}),
        );
        let save_t2 = crate::assistant::providers::action_target(
            "file.save",
            &serde_json::json!({"id": "file.save", "tabId": "t2"}),
        );
        let mut failed_t1 = action_item(1, "file.save", WorkItemStatus::Failed);
        failed_t1.target = save_t1.clone();
        let mut ok_t2 = action_item(2, "file.save", WorkItemStatus::Completed);
        ok_t2.target = save_t2;
        assert_eq!(
            summarize(&[failed_t1.clone(), ok_t2], Some(WorkItemStatus::Completed)).state,
            WorkState::Failed
        );
        let mut ok_t1 = action_item(3, "file.save", WorkItemStatus::Completed);
        ok_t1.target = save_t1;
        assert_eq!(
            summarize(&[failed_t1, ok_t1], Some(WorkItemStatus::Completed)).state,
            WorkState::Completed
        );

        let mut bad_plan = action_item(1, "bookmarks.apply_plan", WorkItemStatus::Failed);
        bad_plan.target = crate::assistant::providers::action_target(
            "bookmarks.apply_plan",
            &serde_json::json!({"id": "bookmarks.apply_plan", "tabId": "t1", "input": {"items": [{"title": ""}]}}),
        );
        let mut fixed_plan = action_item(2, "bookmarks.apply_plan", WorkItemStatus::Completed);
        fixed_plan.target = crate::assistant::providers::action_target(
            "bookmarks.apply_plan",
            &serde_json::json!({"id": "bookmarks.apply_plan", "tabId": "t1", "input": {"items": [{"title": "Ch 1", "page": 1}]}}),
        );
        assert_eq!(
            summarize(&[bad_plan, fixed_plan], Some(WorkItemStatus::Completed)).state,
            WorkState::Completed
        );

        // 5b. Dot 722.1: selection-dependent writes (page 1 selected -> Delete Selected refused
        // during OCR; then page 2 selected -> identical arguments succeed) NEVER settle, even
        // when both steps carry identical arguments and targets.
        let delete_args = serde_json::json!({"id": "page_ops.delete_selected", "tabId": "t1"});
        let crate::assistant::providers::Event::Tool {
            action: del_action,
            target: del_target,
            ..
        } = crate::assistant::providers::tool_event(Some("d1"), "evb_run_action", &delete_args)
        else {
            panic!("expected Tool event");
        };
        assert_eq!(del_action.as_deref(), Some("page_ops.delete_selected"));
        assert_eq!(del_target, None);
        let mut del_p1 = action_item(1, "page_ops.delete_selected", WorkItemStatus::Failed);
        del_p1.target = Some("|t1".into());
        let mut del_p2 = action_item(2, "page_ops.delete_selected", WorkItemStatus::Completed);
        del_p2.target = Some("|t1".into());
        assert_eq!(
            summarize(&[del_p1, del_p2], Some(WorkItemStatus::Completed)),
            WorkPresentation {
                state: WorkState::Failed,
                label_key: "assistant.work.actionDone",
                status_key: Some("assistant.toolPhaseFailed"),
            }
        );
        // Non-allowlisted writes (bookmarks.delete, history.undo, ocr.start) never settle either.
        for non_settleable in ["bookmarks.delete", "history.undo", "ocr.start"] {
            let f = action_item(1, non_settleable, WorkItemStatus::Failed);
            let ok = action_item(2, non_settleable, WorkItemStatus::Completed);
            assert_eq!(
                summarize(&[f, ok], Some(WorkItemStatus::Completed)).state,
                WorkState::Failed,
                "{non_settleable} must never settle an earlier failure"
            );
        }

        // 6. Retry in a LATER work group of the same turn (after commentary splits the groups)
        // settles the earlier group's heading via turn-wide write_settlements.
        let mut group1_save = action_item(10, "file.save", WorkItemStatus::Failed);
        group1_save.before_message = 1;
        let mut group2_save = action_item(11, "file.save", WorkItemStatus::Completed);
        group2_save.before_message = 2;
        let turn_items = [group1_save.clone(), group2_save];
        let settlements = write_settlements(&turn_items);
        let group1_summary = summarize_work(
            &[&group1_save],
            Some(WorkItemStatus::Completed),
            &settlements,
        );
        assert_eq!(group1_summary.state, WorkState::Completed);
        assert_eq!(group1_summary.status_key, None);
        assert_eq!(describe_work_item(&group1_save).state, WorkState::Failed);

        // 7. Refused OCR start (Failed) and stopped OCR run (Interrupted) are NEVER completed,
        // even when the turn ends Done.
        let refused_ocr = [action_item(1, "ocr.start", WorkItemStatus::Failed)];
        assert_eq!(
            summarize(&refused_ocr, Some(WorkItemStatus::Completed)),
            WorkPresentation {
                state: WorkState::Failed,
                label_key: "assistant.work.actionDone",
                status_key: Some("assistant.toolPhaseFailed"),
            }
        );
        let stopped_ocr = [action_item(1, "ocr.start", WorkItemStatus::Interrupted)];
        assert_eq!(
            summarize(&stopped_ocr, Some(WorkItemStatus::Completed)),
            WorkPresentation {
                state: WorkState::Interrupted,
                label_key: "assistant.work.actionDone",
                status_key: Some("assistant.interrupted"),
            }
        );

        // 8. Read action uses ordinary read wording (not "Prepared a preview") and never counts
        // as a write even if a write capability id was passed.
        let mut read_action = tool_item(1, "evb_read_action", WorkItemStatus::Completed);
        assert_eq!(
            describe_work_item(&read_action),
            WorkPresentation {
                state: WorkState::Completed,
                label_key: "assistant.work.readDone",
                status_key: None,
            }
        );
        read_action.status = WorkItemStatus::Failed;
        read_action.action = Some("file.save".into());
        assert_eq!(
            summarize(&[read_action], Some(WorkItemStatus::Completed)).state,
            WorkState::ReadFailed
        );

        // 9. Dry-run Save is a preview, never a failed write, and never settles a real failed Save.
        let mut dry_save = tool_item(1, "evb_run_action", WorkItemStatus::Failed);
        dry_save.dry_run = true;
        assert_eq!(
            describe_work_item(&dry_save).label_key,
            "assistant.work.previewDone"
        );
        assert_eq!(
            summarize(&[dry_save.clone()], Some(WorkItemStatus::Completed)).state,
            WorkState::Completed
        );
        dry_save.status = WorkItemStatus::Completed;
        dry_save.action = Some("file.save".into());
        dry_save.target = Some("canonical-default".into());
        let failed_save = action_item(1, "file.save", WorkItemStatus::Failed);
        assert_eq!(
            summarize(&[failed_save, dry_save], Some(WorkItemStatus::Completed)),
            WorkPresentation {
                state: WorkState::Failed,
                label_key: "toolbar.save",
                status_key: Some("assistant.toolPhaseFailed"),
            }
        );
    }

    #[test]
    fn summarize_work_prefers_running_then_terminal_outcome_and_priority_order() {
        // Running overrides completed high-priority action and failed items.
        let running = summarize(
            &[
                tool_item(1, "evb_run_action", WorkItemStatus::Failed),
                tool_item(2, "evb_read_document_pages", WorkItemStatus::Streaming),
            ],
            None,
        );
        assert_eq!(
            running,
            WorkPresentation {
                state: WorkState::Running,
                label_key: "assistant.work.readActive",
                status_key: None,
            }
        );

        // Terminal Failed event marks the heading Failed.
        let failed = summarize(
            &[
                tool_item(1, "evb_read_document_pages", WorkItemStatus::Completed),
                tool_item(2, "evb_inspect_document_text", WorkItemStatus::Failed),
            ],
            Some(WorkItemStatus::Failed),
        );
        assert_eq!(
            failed,
            WorkPresentation {
                state: WorkState::Failed,
                label_key: "assistant.work.readDone",
                status_key: Some("assistant.toolPhaseFailed"),
            }
        );

        // Finished group uses SUMMARY_PRIORITY: action > search > read > reasoning.
        let priority = summarize(
            &[
                reasoning_item(1, WorkItemStatus::Completed, "Plan"),
                tool_item(2, "evb_read_document_pages", WorkItemStatus::Completed),
                tool_item(3, "evb_search_document", WorkItemStatus::Completed),
                tool_item(4, "evb_run_action", WorkItemStatus::Completed),
            ],
            Some(WorkItemStatus::Completed),
        );
        assert_eq!(
            priority,
            WorkPresentation {
                state: WorkState::Completed,
                label_key: "assistant.work.actionDone",
                status_key: None,
            }
        );

        // Interrupted propagates on finished groups while preserving priority verb.
        let interrupted = summarize(
            &[
                tool_item(1, "evb_workspace_snapshot", WorkItemStatus::Completed),
                tool_item(2, "evb_go_to_page", WorkItemStatus::Interrupted),
            ],
            Some(WorkItemStatus::Interrupted),
        );
        assert_eq!(
            interrupted,
            WorkPresentation {
                state: WorkState::Interrupted,
                label_key: "assistant.work.navigateDone",
                status_key: Some("assistant.interrupted"),
            }
        );
    }

    #[test]
    fn all_nine_locales_define_every_work_label_status_and_steps_plural() {
        assert_eq!(LANGUAGES.len(), 9);
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            for &kind in SUMMARY_PRIORITY {
                let (active, done) = kind.label_keys();
                assert_ne!(strings.text(active), active, "{code} missing {active}");
                assert_ne!(strings.text(done), done, "{code} missing {done}");
            }
            for status_key in [
                "assistant.work.readFailed",
                "assistant.toolPhaseFailed",
                "assistant.toolPhaseUnconfirmed",
                "assistant.interrupted",
                "toolbar.save",
            ] {
                assert_ne!(
                    strings.text(status_key),
                    status_key,
                    "{code} missing {status_key}"
                );
            }
            for count in [1usize, 2, 5] {
                let steps = strings.count("assistant.work.steps", count);
                assert_ne!(steps, "assistant.work.steps", "{code} missing steps");
                assert!(
                    steps.contains(&count.to_string()),
                    "{code} steps({count}) = {steps:?}"
                );
            }
        }
    }

    struct WorkGroupHarness {
        open: bool,
        items: Vec<WorkItem>,
    }

    impl Render for WorkGroupHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let view = cx.entity();
            let owner = DocumentTab {
                tab: "work-tab".into(),
                document: Some(1),
            };
            let strings = cx.global::<Settings>().active.strings.clone();
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            let settlements = write_settlements(&self.items);
            let refs: Vec<&WorkItem> = self.items.iter().collect();
            div().p(px(12.)).w(px(340.)).child(render_work_group(
                &owner,
                "codex",
                1,
                &refs,
                None,
                &settlements,
                self.open,
                move |next, _, cx| {
                    view.update(cx, |this, cx| {
                        this.open = next;
                        cx.notify();
                    });
                },
                None,
                &strings,
                theme,
                cx,
            ))
        }
    }

    #[gpui::test]
    fn work_group_disclosure_toggles_and_changes_status_icon_with_zero_shift(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let mut search = tool_item(2, "evb_search_document", WorkItemStatus::Streaming);
        search.detail = Some("query: chapter 2".into());
        let handle = cx.open_window(size(px(380.), px(300.)), |_, _| WorkGroupHarness {
            open: false,
            items: vec![
                tool_item(1, "evb_workspace_snapshot", WorkItemStatus::Completed),
                search,
            ],
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        let trigger_before = cx
            .debug_bounds("assistant-work-disclosure-1-trigger")
            .unwrap();
        let icon_before = cx.debug_bounds("assistant-work-icon-1").unwrap();
        let label_before = cx.debug_bounds("assistant-work-label-1").unwrap();
        let steps_before = cx.debug_bounds("assistant-work-steps-1").unwrap();
        let caret_before = cx.debug_bounds("assistant-work-caret-1").unwrap();
        // Stable inline layout: "✓ Searching the document  2 steps  >" with count and caret right after text.
        assert!(
            f32::from(steps_before.left()) >= f32::from(label_before.right()) - 0.5
                && f32::from(steps_before.left()) - f32::from(label_before.right()) <= 16.0,
            "step count must sit directly after label: label={label_before:?} steps={steps_before:?}"
        );
        assert!(
            f32::from(caret_before.left()) >= f32::from(steps_before.right()) - 0.5
                && f32::from(caret_before.left()) - f32::from(steps_before.right()) <= 16.0,
            "caret must sit directly after step count (not pushed to far right): steps={steps_before:?} caret={caret_before:?}"
        );
        assert!(cx.debug_bounds("assistant-work-entry-1-0").is_none());

        // Click to expand: trigger and leading icon keep identical bounds, nested entries appear.
        cx.simulate_click(trigger_before.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(view.read_with(&cx, |h, _| h.open));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            cx.debug_bounds("assistant-work-disclosure-1-trigger")
                .unwrap(),
            trigger_before
        );
        assert_eq!(
            cx.debug_bounds("assistant-work-icon-1").unwrap(),
            icon_before
        );
        assert!(cx.debug_bounds("assistant-work-entry-1-0").is_some());
        assert!(cx.debug_bounds("assistant-work-tool-1-0").is_some());
        assert!(cx.debug_bounds("assistant-work-detail-1-1").is_some());

        // Status transitions (Running -> Completed -> Failed) must not shift trigger or icon.
        for next_status in [WorkItemStatus::Completed, WorkItemStatus::Failed] {
            cx.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.items[1].status = next_status;
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
            assert_eq!(
                cx.debug_bounds("assistant-work-icon-1").unwrap(),
                icon_before
            );
            assert_eq!(
                cx.debug_bounds("assistant-work-disclosure-1-trigger")
                    .unwrap(),
                trigger_before
            );
        }

        // Keyboard Enter collapses without shifting trigger.
        cx.update(|window, cx| {
            window.blur(cx);
            window.focus_next(cx);
            window.draw(cx).clear(cx);
            let keystroke = gpui::Keystroke::parse("enter").unwrap();
            window.dispatch_keystroke(keystroke.clone(), cx);
            window.dispatch_event(
                gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
                cx,
            );
        });
        cx.run_until_parked();
        assert!(!view.read_with(&cx, |h, _| h.open));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            cx.debug_bounds("assistant-work-disclosure-1-trigger")
                .unwrap(),
            trigger_before
        );
        assert!(cx.debug_bounds("assistant-work-entry-1-0").is_none());
    }

    #[gpui::test]
    fn collapsed_work_group_skips_building_detail_entries(cx: &mut gpui::TestAppContext) {
        struct BulkHost {
            items: Vec<WorkItem>,
            open: bool,
        }

        impl gpui::Render for BulkHost {
            fn render(
                &mut self,
                _: &mut Window,
                cx: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                let owner = DocumentTab {
                    tab: "bulk-tab".into(),
                    document: Some(1),
                };
                let strings = Strings::new(crate::shell::catalog::language("en"));
                let refs: Vec<&WorkItem> = self.items.iter().collect();
                let settlements = write_settlements(&self.items);
                div().w(px(360.)).p_2().child(render_work_group(
                    &owner,
                    "codex",
                    99,
                    &refs,
                    Some(WorkItemStatus::Completed),
                    &settlements,
                    self.open,
                    |_, _, _| {},
                    None,
                    &strings,
                    Theme::new(false),
                    cx,
                ))
            }
        }

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let items: Vec<WorkItem> = (0..200u64)
            .map(|id| WorkItem {
                id,
                turn: 1,
                before_message: 1,
                kind: WorkItemKind::Reasoning,
                status: WorkItemStatus::Completed,
                tool_name: None,
                action: None,
                target: None,
                dry_run: false,
                call: None,
                detail: None,
                text: format!("Step **{id}**: inspected `page_{id}` and verified layout."),
            })
            .collect();
        let (view, cx) = cx.add_window_view(|_, _| BulkHost { items, open: false });

        BUILT_WORK_ENTRIES.with(|n| n.set(0));
        let t_collapsed = std::time::Instant::now();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let collapsed_us = t_collapsed.elapsed().as_micros();
        let collapsed_built = BUILT_WORK_ENTRIES.with(|n| n.get());
        assert_eq!(
            collapsed_built, 0,
            "collapsed work group must build 0 detail entries"
        );

        BUILT_WORK_ENTRIES.with(|n| n.set(0));
        let t_open = std::time::Instant::now();
        cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.open = true;
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        let open_us = t_open.elapsed().as_micros();
        let open_built = BUILT_WORK_ENTRIES.with(|n| n.get());
        assert_eq!(
            open_built, 200,
            "expanded work group builds all 200 entries"
        );
        eprintln!(
            "work_group_200_items: collapsed_built={collapsed_built} ({collapsed_us}us) vs open_built={open_built} ({open_us}us)"
        );
    }

    #[test]
    fn failed_inner_step_uses_muted_color_in_finished_turn_and_red_only_for_final_error() {
        for dark in [false, true] {
            let theme = Theme::new(dark);
            // Finished (succeeded) turn: failed inner step keeps muted icon & dimmed "Failed" word.
            assert_eq!(
                work_entry_colors(WorkState::Completed, WorkState::Failed, false, theme),
                (theme.muted, theme.dimmed)
            );
            assert_eq!(
                work_entry_colors(WorkState::Completed, WorkState::Failed, true, theme),
                (theme.muted, theme.dimmed)
            );
            // Failed turn: earlier inner failed step stays muted; only the final error is red.
            assert_eq!(
                work_entry_colors(WorkState::Failed, WorkState::Failed, false, theme),
                (theme.muted, theme.dimmed)
            );
            assert_eq!(
                work_entry_colors(WorkState::Failed, WorkState::Failed, true, theme),
                (theme.error, theme.error)
            );
        }
    }

    #[test]
    fn active_phase_does_not_mislabel_bookmark_edits_or_page_label_writes() {
        let make = |tool: &str, action: &str, dry_run: bool| WorkItem {
            id: 1,
            turn: 1,
            before_message: 1,
            kind: WorkItemKind::Tool,
            status: WorkItemStatus::Streaming,
            tool_name: Some(tool.into()),
            action: Some(action.into()),
            target: None,
            dry_run,
            call: None,
            detail: None,
            text: String::new(),
        };

        // Rename, delete, and style of bookmarks must NEVER say "Adding bookmarks".
        for action in [
            "bookmarks.update",
            "bookmarks.delete",
            "bookmarks.delete_batch",
            "bookmarks.set_style",
            "toc.update",
            "toc.delete",
            "toc.set_style",
        ] {
            let item = make("evb_run_action", action, false);
            assert_eq!(
                active_phase_key(&[&item]),
                Some("assistant.work.actionActive"),
                "{action} must use a general action phase, not Adding bookmarks"
            );
        }

        // Writing or clearing page labels must NEVER say "Checking page numbers".
        for action in [
            "page_labels.apply_plan",
            "page_labels.set_ranges",
            "page_labels.apply_range",
            "page_labels.set_labels",
            "page_labels.clear",
            "page_numbering.apply_plan",
            "page_numbering.clear",
        ] {
            let item = make("evb_run_action", action, false);
            assert_eq!(
                active_phase_key(&[&item]),
                Some("assistant.work.actionActive"),
                "{action} must use a general action phase, not Checking page numbers"
            );
        }

        // Dry-run destructive/edit actions use preview phase, not add/check.
        let dry_del = make("evb_run_action", "bookmarks.delete", true);
        assert_eq!(
            active_phase_key(&[&dry_del]),
            Some("assistant.work.previewActive")
        );
        let dry_clear = make("evb_run_action", "page_labels.clear", true);
        assert_eq!(
            active_phase_key(&[&dry_clear]),
            Some("assistant.work.previewActive")
        );

        // Reads, previews, and actual bookmark additions keep their specific phases.
        for (action, expected) in [
            ("bookmarks.read", "assistant.work.phaseMatchingContents"),
            (
                "bookmarks.preview_tree",
                "assistant.work.phaseMatchingContents",
            ),
            ("toc.read", "assistant.work.phaseMatchingContents"),
            ("bookmarks.add", "assistant.work.phaseAddingBookmarks"),
            ("bookmarks.add_batch", "assistant.work.phaseAddingBookmarks"),
            (
                "bookmarks.apply_plan",
                "assistant.work.phaseAddingBookmarks",
            ),
            (
                "page_labels.read",
                "assistant.work.phaseCheckingPageNumbers",
            ),
            (
                "page_labels.preview",
                "assistant.work.phaseCheckingPageNumbers",
            ),
        ] {
            let item = make("evb_run_action", action, false);
            assert_eq!(active_phase_key(&[&item]), Some(expected), "{action}");
        }
    }
}
