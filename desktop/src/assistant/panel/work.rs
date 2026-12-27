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
    Completed,
    Failed,
    Interrupted,
}

impl WorkState {
    pub(super) const fn status_key(self) -> Option<&'static str> {
        match self {
            Self::Running | Self::Completed | Self::Unconfirmed => None,
            Self::Failed => Some("assistant.toolPhaseFailed"),
            Self::Interrupted => Some("assistant.interrupted"),
        }
    }

    pub(super) const fn icon(self) -> &'static str {
        match self {
            Self::Running => "ph:circle-notch",
            Self::Completed => "ph:check",
            Self::Unconfirmed => "ph:info",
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
    ("evb_read_action", WorkKind::Preview),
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

fn present(kind: WorkKind, state: WorkState) -> WorkPresentation {
    let (active, done) = kind.label_keys();
    WorkPresentation {
        state,
        label_key: if state == WorkState::Unconfirmed {
            "assistant.work.toolDone"
        } else if state == WorkState::Running {
            active
        } else {
            done
        },
        status_key: state.status_key(),
    }
}

pub(super) fn describe_work_item(item: &WorkItem) -> WorkPresentation {
    present(work_kind(item), work_state(item.status))
}

/// A retry can recover a failed step. Only another action can recover a failed
/// action: a read after a failed write may just be checking what happened.
pub(super) fn summarize_work<T: std::borrow::Borrow<WorkItem>>(items: &[T]) -> WorkPresentation {
    if let Some(running) = items
        .iter()
        .map(std::borrow::Borrow::borrow)
        .rfind(|item| item.status == WorkItemStatus::Streaming)
    {
        return present(work_kind(running), WorkState::Running);
    }
    let mut succeeded = false;
    for item in items.iter().rev().map(std::borrow::Borrow::borrow) {
        let kind = work_kind(item);
        match item.status {
            WorkItemStatus::Completed if kind == WorkKind::Action => break,
            WorkItemStatus::Completed => succeeded = true,
            WorkItemStatus::Failed if !succeeded || kind == WorkKind::Action => {
                return present(kind, WorkState::Failed);
            }
            _ => {}
        }
    }
    let kind = SUMMARY_PRIORITY
        .iter()
        .copied()
        .find(|candidate| {
            items
                .iter()
                .map(std::borrow::Borrow::borrow)
                .any(|item| item.status != WorkItemStatus::Failed && work_kind(item) == *candidate)
        })
        .unwrap_or(WorkKind::Tool);
    let state = if items
        .iter()
        .map(std::borrow::Borrow::borrow)
        .any(|item| item.status == WorkItemStatus::Interrupted)
    {
        WorkState::Interrupted
    } else if items
        .iter()
        .map(std::borrow::Borrow::borrow)
        .any(|item| item.status == WorkItemStatus::Unconfirmed)
    {
        WorkState::Unconfirmed
    } else {
        WorkState::Completed
    };
    present(kind, state)
}

type WorkToggleHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

#[derive(IntoElement)]
struct WorkGroupTrigger {
    group_id: u64,
    spoken: SharedString,
    summary_label: String,
    summary_status: Option<String>,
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

#[allow(clippy::too_many_arguments)]
pub(super) fn render_work_group(
    owner: &DocumentTab,
    group_id: u64,
    items: &[&WorkItem],
    open: bool,
    on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static,
    panel_copied: Option<CopiedTarget>,
    strings: &Strings,
    theme: Theme,
    cx: &App,
) -> AnyElement {
    let summary = summarize_work(items);
    let summary_label = strings.text(summary.label_key).to_owned();
    let summary_status = summary
        .status_key
        .map(|status_key| strings.text(status_key).to_owned());
    let steps_label = (items.len() > 1).then(|| strings.count("assistant.work.steps", items.len()));
    let mono = mono_font(cx);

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
            let icon_color = if desc.state == WorkState::Failed {
                theme.error
            } else {
                theme.muted
            };
            let status_color = if desc.state == WorkState::Failed {
                theme.error
            } else {
                theme.dimmed
            };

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
                        markdown_slot,
                        &item.text,
                        panel_copied,
                        cx,
                    )));
                }
            } else {
                if let Some(tool_name) = item.tool_name.as_deref().filter(|t| !t.is_empty()) {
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

    if open && !entries.is_empty() {
        group = group.child(
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .pl(px(tokens::ASSISTANT_WORK_INDENT))
                .children(entries),
        );
    }

    group.into_any_element()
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
            detail: None,
            text: String::new(),
        }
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
    fn recovered_steps_keep_their_own_failure_without_marking_the_group() {
        let mut steps = [
            tool_item(1, "evb_read_action", WorkItemStatus::Failed),
            tool_item(2, "evb_read_document_pages", WorkItemStatus::Completed),
        ];
        let summary = summarize_work(&steps);
        assert_eq!(summary.state, WorkState::Completed);
        assert_eq!(summary.label_key, "assistant.work.readDone");
        assert_eq!(describe_work_item(&steps[0]).state, WorkState::Failed);
        steps[0] = tool_item(1, "mcp__evb__evb_run_action", WorkItemStatus::Failed);
        assert_eq!(summarize_work(&steps).state, WorkState::Failed);
        steps[1] = tool_item(2, "evb_run_action", WorkItemStatus::Completed);
        assert_eq!(summarize_work(&steps).state, WorkState::Completed);
    }

    #[test]
    fn summarize_work_prefers_running_then_failed_then_priority_order() {
        // Running overrides completed high-priority action and failed items.
        let running = summarize_work(&[
            tool_item(1, "evb_run_action", WorkItemStatus::Failed),
            tool_item(2, "evb_read_document_pages", WorkItemStatus::Streaming),
        ]);
        assert_eq!(
            running,
            WorkPresentation {
                state: WorkState::Running,
                label_key: "assistant.work.readActive",
                status_key: None,
            }
        );

        // Failed overrides higher-priority completed action.
        let failed = summarize_work(&[
            tool_item(1, "evb_run_action", WorkItemStatus::Completed),
            tool_item(2, "evb_inspect_document_text", WorkItemStatus::Failed),
        ]);
        assert_eq!(
            failed,
            WorkPresentation {
                state: WorkState::Failed,
                label_key: "assistant.work.inspectDone",
                status_key: Some("assistant.toolPhaseFailed"),
            }
        );

        // Finished group uses SUMMARY_PRIORITY: action > search > read > reasoning.
        let priority = summarize_work(&[
            reasoning_item(1, WorkItemStatus::Completed, "Plan"),
            tool_item(2, "evb_read_document_pages", WorkItemStatus::Completed),
            tool_item(3, "evb_search_document", WorkItemStatus::Completed),
            tool_item(4, "evb_run_action", WorkItemStatus::Completed),
        ]);
        assert_eq!(
            priority,
            WorkPresentation {
                state: WorkState::Completed,
                label_key: "assistant.work.actionDone",
                status_key: None,
            }
        );

        // Interrupted propagates on finished groups while preserving priority verb.
        let interrupted = summarize_work(&[
            tool_item(1, "evb_workspace_snapshot", WorkItemStatus::Completed),
            tool_item(2, "evb_go_to_page", WorkItemStatus::Interrupted),
        ]);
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
            for status_key in ["assistant.toolPhaseFailed", "assistant.interrupted"] {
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
            let refs: Vec<&WorkItem> = self.items.iter().collect();
            div().p(px(12.)).w(px(340.)).child(render_work_group(
                &owner,
                1,
                &refs,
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
}
