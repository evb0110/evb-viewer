//! Conversation transcript timeline, markdown rendering, copy, and live status.
use super::{Target, composer, picker, secret_control, text};
use crate::{
    assistant::{
        chat::{Conversation, DocumentTab, Key, Message, Notice, Role, Status},
        runtime::{Assistant, CopiedTarget},
    },
    shell::{
        catalog::Strings,
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::tokens,
};
use gpui::{
    AnyElement, App, ClickEvent, FontWeight, KeyDownEvent, Role as A11y, ScrollHandle,
    SharedString, div, prelude::*, px, rgba, svg,
};
use std::{rc::Rc, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ErrorAction {
    ChangeModel,
    Retry,
}

/// Classifies a `Notice` into a timeline error card (with Change model or Retry)
/// vs a neutral status notice (`assistant.interrupted`, `dialogs.agentAssistant.freshContext`).
pub(super) fn classify_error_notice(notice: &Notice, rendered: &str) -> Option<ErrorAction> {
    if !notice.key.starts_with("dialogs.agentAssistant.")
        || notice.key == "dialogs.agentAssistant.freshContext"
    {
        return None;
    }
    if matches!(
        notice.key,
        "dialogs.agentAssistant.nodeMissing"
            | "dialogs.agentAssistant.codexMissing"
            | "dialogs.agentAssistant.claudeMissing"
            | "dialogs.agentAssistant.piMissing"
            | "dialogs.agentAssistant.instanceUnavailable"
    ) {
        return Some(ErrorAction::ChangeModel);
    }
    let lower = rendered.to_lowercase();
    if lower.contains("model_not_found")
        || lower.contains("no such file or directory")
        || lower.contains("not installed")
        || (lower.contains("model")
            && (lower.contains("not supported")
                || lower.contains("unavailable")
                || lower.contains("not found")
                || lower.contains("unknown")))
    {
        Some(ErrorAction::ChangeModel)
    } else {
        Some(ErrorAction::Retry)
    }
}

pub(super) fn busy_status_text(status: &Status, tool: Option<&str>, cx: &App) -> String {
    if matches!(status, Status::Stopping) {
        return text(cx, "assistant.stopping");
    }
    let mut working = text(cx, "assistant.working");
    if let Some(tool) = tool {
        working = format!("{working} · {tool}");
    }
    working
}

pub(super) fn copy_transcript_text(
    owner: &DocumentTab,
    target: CopiedTarget,
    content: String,
    cx: &mut App,
) {
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(content));
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        panel.copied = Some(target);
    }
    cx.refresh_windows();
}

#[cfg(test)]
pub(super) fn render_markdown(
    owner: &DocumentTab,
    message_index: usize,
    body: impl Into<SharedString>,
    copied: Option<CopiedTarget>,
    cx: &App,
) -> AnyElement {
    render_markdown_block(owner, message_index, 0, body.into(), copied, cx)
}

fn render_markdown_block(
    owner: &DocumentTab,
    message_index: usize,
    block_index: usize,
    body: SharedString,
    copied: Option<CopiedTarget>,
    cx: &App,
) -> AnyElement {
    let copied_block = match copied {
        Some(CopiedTarget::Code(msg, block)) if msg == message_index => Some(block),
        _ => None,
    };
    let copy_owner = owner.clone();
    let on_copy: crate::ui::CodeCopyHandler = std::sync::Arc::new(move |block_key, code, cx| {
        copy_transcript_text(
            &copy_owner,
            CopiedTarget::Code(message_index, block_key),
            code,
            cx,
        );
    });
    let labels = crate::ui::MarkdownLabels {
        copy_code: text(cx, "assistant.copyCode").into(),
        copied_code: text(cx, "assistant.copyMessageCopied").into(),
    };
    crate::ui::markdown(
        (
            "assistant-markdown",
            message_index.wrapping_mul(1024).wrapping_add(block_index),
        ),
        body,
        labels,
        copied_block,
        Some(on_copy),
        cx,
    )
    .into_any_element()
}

/// Renders an assistant message using its sealed `Arc<str>` blocks + active tail
/// so streamed deltas and repaints never copy earlier paragraphs.
fn render_assistant_message(
    owner: &DocumentTab,
    message_index: usize,
    message: &Message,
    copied: Option<CopiedTarget>,
    cx: &App,
) -> AnyElement {
    let committed = message.committed_blocks();
    let tail = message.streaming_tail();
    let total = committed.len() + usize::from(tail.is_some());
    if total <= 1 {
        let slice = committed
            .first()
            .cloned()
            .or(tail)
            .unwrap_or_else(|| Arc::from(""));
        return render_markdown_block(
            owner,
            message_index,
            0,
            SharedString::from(slice),
            copied,
            cx,
        );
    }
    let mut stack = div().flex().flex_col().gap_1().min_w_0();
    for (block_idx, block) in committed.iter().enumerate() {
        stack = stack.child(render_markdown_block(
            owner,
            message_index,
            block_idx,
            SharedString::from(Arc::clone(block)),
            copied,
            cx,
        ));
    }
    if let Some(tail) = tail {
        stack = stack.child(render_markdown_block(
            owner,
            message_index,
            committed.len(),
            SharedString::from(tail),
            copied,
            cx,
        ));
    }
    stack.into_any_element()
}

fn copy_message_by_index(owner: &DocumentTab, key: Option<Key>, index: usize, cx: &mut App) {
    let content = key
        .as_ref()
        .and_then(|key| cx.global::<Assistant>().chats.as_ref()?.get(key))
        .and_then(|chat| chat.messages.get(index))
        .map(|msg| {
            msg.notice.as_ref().map_or_else(
                || msg.text.clone(),
                |notice| {
                    notice.render(
                        &cx.global::<crate::shell::settings::Settings>()
                            .active
                            .strings,
                    )
                },
            )
        });
    if let Some(content) = content {
        copy_transcript_text(owner, CopiedTarget::Message(index), content, cx);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_timeline(
    owner: &DocumentTab,
    target: Rc<Target>,
    key: Option<&Key>,
    has_document: bool,
    file_name: Option<&str>,
    conversation: Option<&Conversation>,
    scroll: &ScrollHandle,
    panel_copied: Option<CopiedTarget>,
    empty_presets: Option<AnyElement>,
    strings: &Strings,
    theme: Theme,
    cx: &App,
) -> AnyElement {
    let dark = cx.global::<Settings>().active.dark;
    let palette = if dark { tokens::DARK } else { tokens::LIGHT };
    let mut messages = div()
        .id("assistant-messages")
        .role(A11y::Log)
        .aria_label(SharedString::from(text(cx, "assistant.conversation")))
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap_2()
        .px(px(tokens::SPACE_9XL))
        .py(px(tokens::SPACE_12XL))
        .overflow_y_scroll()
        .track_scroll(scroll);
    match conversation.filter(|c| !c.messages.is_empty()) {
        None => {
            let (title, body) = if has_document {
                let name = file_name.unwrap_or_default();
                (
                    text(cx, "assistant.emptyDocumentTitle"),
                    if name.is_empty() {
                        text(cx, "assistant.emptyDocumentDescription")
                    } else {
                        strings
                            .text("assistant.emptyDocumentDescriptionNamed")
                            .replace("{name}", name)
                    },
                )
            } else {
                (
                    text(cx, "assistant.emptyWorkspaceTitle"),
                    text(cx, "assistant.emptyWorkspaceDescription"),
                )
            };
            messages = messages.child(
                div()
                    .id("assistant-empty-state")
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(tokens::SPACE_3XL))
                    .py(px(tokens::SPACE_16XL))
                    .text_center()
                    .child(
                        div()
                            .font_family(crate::ui::display_font(cx))
                            .text_size(px(tokens::TEXT_SIZE_TITLE_LG))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(theme.text)
                            .child(title),
                    )
                    .child(
                        div()
                            .mb(px(tokens::SPACE_3XL))
                            .text_size(px(tokens::TEXT_SIZE_BODY))
                            .line_height(px(
                                (tokens::TEXT_SIZE_BODY * tokens::LINE_HEIGHT_TEXT).round()
                            ))
                            .text_color(theme.muted)
                            .whitespace_normal()
                            .child(body),
                    )
                    .when_some(empty_presets, |el, presets| el.child(presets)),
            );
        }
        Some(conversation) => {
            for (index, message) in conversation.messages.iter().enumerate() {
                if message.role == Role::Notice {
                    let rendered = message
                        .notice
                        .as_ref()
                        .map_or_else(|| message.text.clone(), |n| n.render(strings));
                    if let Some(action) = message
                        .notice
                        .as_ref()
                        .and_then(|n| classify_error_notice(n, &rendered))
                    {
                        let (btn_label, btn_icon) = match action {
                            ErrorAction::ChangeModel => {
                                (text(cx, "assistant.changeModel"), "ph:caret-up-down")
                            }
                            ErrorAction::Retry => (
                                text(cx, "assistant.turnRetry"),
                                "ph:arrow-counter-clockwise",
                            ),
                        };
                        let act_owner = owner.clone();
                        let act_target = target.clone();
                        let key_owner = owner.clone();
                        let key_target = target.clone();
                        messages = messages.child(
                            div()
                                .id(("assistant-error", index))
                                .role(A11y::Alert)
                                .aria_label(SharedString::from(rendered.clone()))
                                .mb(px(tokens::SPACE_12XL))
                                .px(px(tokens::SPACE_9XL))
                                .py(px(tokens::SPACE_3XL))
                                .rounded(px(tokens::RADIUS_2XL))
                                .border_1()
                                .border_color(theme.error.opacity(0.28))
                                .bg(theme.error.opacity(0.08))
                                .flex()
                                .flex_col()
                                .gap(px(tokens::SPACE_LG))
                                .child(
                                    div()
                                        .flex()
                                        .items_start()
                                        .gap(px(tokens::SPACE_3XL))
                                        .child(
                                            svg()
                                                .path("ph:warning-circle")
                                                .size(px(tokens::ICON_SIZE_MD))
                                                .flex_none()
                                                .mt(px(tokens::SPACE_XS))
                                                .text_color(theme.error),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(px(tokens::TEXT_SIZE_BODY_SM))
                                                .text_color(theme.text)
                                                .whitespace_normal()
                                                .child(rendered),
                                        ),
                                )
                                .child(
                                    div()
                                        .pl(px(tokens::ICON_SIZE_MD + tokens::SPACE_3XL))
                                        .flex()
                                        .items_center()
                                        .child(
                                            div()
                                                .id(("assistant-error-action", index))
                                                .role(A11y::Button)
                                                .aria_label(SharedString::from(btn_label.clone()))
                                                .keyboard_control(theme)
                                                .flex()
                                                .items_center()
                                                .gap(px(tokens::SPACE_SM))
                                                .px(px(tokens::SPACE_3XL))
                                                .py(px(tokens::SPACE_SM))
                                                .rounded(px(tokens::RADIUS_SM))
                                                .bg(rgba(palette.bg_muted))
                                                .text_size(px(tokens::TEXT_SIZE_KICKER))
                                                .text_color(theme.text)
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(theme.hover))
                                                .on_click(move |_: &ClickEvent, window, cx| {
                                                    match action {
                                                        ErrorAction::ChangeModel => {
                                                            picker::open_picker(
                                                                &act_owner, window, cx,
                                                            );
                                                        }
                                                        ErrorAction::Retry => {
                                                            composer::retry_last(
                                                                &act_target,
                                                                window,
                                                                cx,
                                                            );
                                                        }
                                                    }
                                                })
                                                .on_key_down(
                                                    move |event: &KeyDownEvent, window, cx| {
                                                        if matches!(
                                                            event.keystroke.key.as_str(),
                                                            "enter" | "space"
                                                        ) && !event
                                                            .keystroke
                                                            .modifiers
                                                            .modified()
                                                        {
                                                            match action {
                                                                ErrorAction::ChangeModel => {
                                                                    picker::open_picker(
                                                                        &key_owner, window, cx,
                                                                    );
                                                                }
                                                                ErrorAction::Retry => {
                                                                    composer::retry_last(
                                                                        &key_target,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                }
                                                            }
                                                            cx.stop_propagation();
                                                        }
                                                    },
                                                )
                                                .child(
                                                    svg()
                                                        .path(btn_icon)
                                                        .size(px(tokens::ICON_SIZE_XS))
                                                        .text_color(theme.muted),
                                                )
                                                .child(btn_label),
                                        ),
                                ),
                        );
                    } else {
                        messages = messages.child(
                            div()
                                .id(("assistant-notice", index))
                                .role(A11y::Status)
                                .aria_label(SharedString::from(rendered.clone()))
                                .py(px(tokens::SPACE_3XL))
                                .text_size(px(tokens::TEXT_SIZE_KICKER))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(rendered),
                        );
                    }
                    continue;
                }
                let (who, color) = match message.role {
                    Role::User => (text(cx, "assistant.roleUser"), theme.text),
                    Role::Assistant => (text(cx, "assistant.roleAssistant"), theme.text),
                    Role::Notice => unreachable!(),
                };
                let notice_body = message.notice.as_ref().map(|n| n.render(strings));
                let has_text = notice_body
                    .as_deref()
                    .map_or_else(|| !message.text.trim().is_empty(), |t| !t.trim().is_empty());
                let images = message.images.join(", ");
                // Avoid copying the entire streaming answer into an accessibility string on every delta.
                let spoken: SharedString = if !message.finalized && message.role == Role::Assistant
                {
                    SharedString::from(who.clone())
                } else {
                    let body_ref = notice_body.as_deref().unwrap_or(&message.text);
                    let mut label = if who.is_empty() {
                        body_ref.to_owned()
                    } else {
                        format!("{who}: {body_ref}")
                    };
                    if !images.is_empty() {
                        label = format!(
                            "{label} · {}: {images}",
                            text(cx, "assistant.imageAttachments")
                        );
                    }
                    SharedString::from(label)
                };
                let can_copy = !matches!(message.role, Role::Notice) && has_text;
                let is_copied = panel_copied == Some(CopiedTarget::Message(index));
                let copy_label = if is_copied {
                    text(cx, "assistant.copyMessageCopied")
                } else {
                    text(cx, "assistant.copyMessage")
                };
                let copy_owner = owner.clone();
                let copy_key = key.cloned();
                let rendered_body = if message.role == Role::Assistant {
                    render_assistant_message(owner, index, message, panel_copied, cx)
                } else {
                    let shared: SharedString = match notice_body {
                        Some(rendered) => SharedString::from(rendered),
                        None => SharedString::from(message.shared_text()),
                    };
                    div()
                        .text_sm()
                        .text_color(color)
                        .whitespace_normal()
                        .child(shared)
                        .into_any_element()
                };
                messages = messages.child(
                    div()
                        .id(("assistant-message", index))
                        .role(A11y::ListItem)
                        .aria_label(spoken)
                        .flex()
                        .flex_col()
                        .gap_1()
                        .when(!who.is_empty() || can_copy, |d| {
                            d.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(div().text_xs().text_color(theme.muted).child(who))
                                    .when(can_copy, |row| {
                                        row.child(secret_control(
                                            ("assistant-copy-message", index),
                                            copy_label.clone(),
                                            theme,
                                            move |_, cx| {
                                                copy_message_by_index(
                                                    &copy_owner,
                                                    copy_key.clone(),
                                                    index,
                                                    cx,
                                                );
                                            },
                                            copy_label,
                                        ))
                                    }),
                            )
                        })
                        .child(rendered_body)
                        .when(!images.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted)
                                    .child(format!("🖼 {images}")),
                            )
                        }),
                );
            }
        }
    }
    // A steer waits, shown, until the interrupted turn settles.
    for (index, queued) in conversation
        .map(|c| c.queued())
        .unwrap_or_default()
        .into_iter()
        .enumerate()
    {
        let who = text(cx, "assistant.roleUser");
        let line = format!("{who} · {}", text(cx, "assistant.sending"));
        messages = messages.child(
            div()
                .id(("assistant-queued", index))
                .role(A11y::ListItem)
                .aria_label(SharedString::from(format!("{line}: {queued}")))
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().text_color(theme.muted).child(line))
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(queued.to_owned()),
                ),
        );
    }
    if let Some(conversation) = conversation.filter(|c| !c.tool_history.is_empty()) {
        let trail = conversation.tool_history.join(" → ");
        messages = messages.child(
            div()
                .id("assistant-tool-activity")
                .role(A11y::Status)
                .aria_label(SharedString::from(trail.clone()))
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.overlay)
                .text_xs()
                .text_color(theme.muted)
                .whitespace_normal()
                .child(trail),
        );
    }
    if let Some(conversation) = conversation.filter(|c| c.busy()) {
        let working = busy_status_text(&conversation.status, conversation.tool.as_deref(), cx);
        let show_tool =
            conversation.tool.is_some() && !matches!(conversation.status, Status::Stopping);
        messages = messages.child(
            div()
                .id("assistant-status")
                .role(A11y::Status)
                .aria_label(SharedString::from(working.clone()))
                .px_2()
                .py_1()
                .rounded_md()
                .when(show_tool, |d| {
                    d.border_1().border_color(theme.primary).bg(theme.selected)
                })
                .text_xs()
                .text_color(if show_tool {
                    theme.primary
                } else {
                    theme.muted
                })
                .child(working),
        );
    }
    messages.into_any_element()
}
