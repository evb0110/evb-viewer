//! Conversation transcript timeline, markdown rendering, copy, and live status.
use super::{secret_control, text};
use crate::{
    assistant::{
        chat::{Conversation, DocumentTab, Key, Message, Role, Status},
        runtime::{Assistant, CopiedTarget},
    },
    shell::{catalog::Strings, theme::Theme},
};
use gpui::{AnyElement, App, Role as A11y, ScrollHandle, SharedString, div, prelude::*};
use std::sync::Arc;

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
    let mut messages = div()
        .id("assistant-messages")
        .role(A11y::Log)
        .aria_label(SharedString::from(text(cx, "assistant.title")))
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap_2()
        .p_2()
        .overflow_y_scroll()
        .track_scroll(scroll);
    match conversation.filter(|c| !c.messages.is_empty()) {
        None => {
            let (title, body) = if has_document {
                let name = file_name.unwrap_or_default();
                (
                    text(cx, "assistant.emptyDocumentTitle"),
                    strings
                        .text("assistant.emptyDocumentDescriptionNamed")
                        .replace("{name}", name),
                )
            } else {
                (
                    text(cx, "assistant.emptyWorkspaceTitle"),
                    text(cx, "assistant.emptyWorkspaceDescription"),
                )
            };
            messages = messages.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .py_6()
                    .px_2()
                    .text_center()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted)
                            .whitespace_normal()
                            .child(body),
                    )
                    .when_some(empty_presets, |el, presets| el.child(presets)),
            );
        }
        Some(conversation) => {
            for (index, message) in conversation.messages.iter().enumerate() {
                let (who, color) = match message.role {
                    Role::User => (text(cx, "assistant.roleUser"), theme.text),
                    Role::Assistant => (text(cx, "assistant.roleAssistant"), theme.text),
                    Role::Notice => (String::new(), theme.warning),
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
