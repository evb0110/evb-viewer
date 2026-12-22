//! Conversation transcript timeline, markdown rendering, copy, and live status.
use super::{secret_control, text};
use crate::{
    assistant::{
        chat::{Conversation, DocumentTab, Role, Status},
        runtime::{Assistant, CopiedTarget},
    },
    shell::{catalog::Strings, theme::Theme},
};
use gpui::{AnyElement, App, Role as A11y, ScrollHandle, SharedString, div, prelude::*};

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

pub(super) fn render_markdown(
    owner: &DocumentTab,
    message_index: usize,
    body: &str,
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
        ("assistant-markdown", message_index),
        body.to_owned(),
        labels,
        copied_block,
        Some(on_copy),
        cx,
    )
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_timeline(
    owner: &DocumentTab,
    has_document: bool,
    file_name: Option<&str>,
    conversation: Option<&Conversation>,
    scroll: &ScrollHandle,
    panel_copied: Option<CopiedTarget>,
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
            messages = messages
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
                );
        }
        Some(conversation) => {
            for (index, message) in conversation.messages.iter().enumerate() {
                let (who, color) = match message.role {
                    Role::User => (text(cx, "assistant.roleUser"), theme.text),
                    Role::Assistant => (text(cx, "assistant.roleAssistant"), theme.text),
                    Role::Notice => (String::new(), theme.warning),
                };
                let body = message
                    .notice
                    .as_ref()
                    .map_or_else(|| message.text.clone(), |n| n.render(strings));
                let images = message.images.join(", ");
                let mut spoken = if who.is_empty() {
                    body.clone()
                } else {
                    format!("{who}: {body}")
                };
                if !images.is_empty() {
                    spoken = format!(
                        "{spoken} · {}: {images}",
                        text(cx, "assistant.imageAttachments")
                    );
                }
                let can_copy = !matches!(message.role, Role::Notice) && !body.trim().is_empty();
                let is_copied = panel_copied == Some(CopiedTarget::Message(index));
                let copy_label = if is_copied {
                    text(cx, "assistant.copyMessageCopied")
                } else {
                    text(cx, "assistant.copyMessage")
                };
                let copy_owner = owner.clone();
                let copy_body = body.clone();
                let rendered_body = if message.role == Role::Assistant {
                    render_markdown(owner, index, &body, panel_copied, cx)
                } else {
                    div()
                        .text_sm()
                        .text_color(color)
                        .whitespace_normal()
                        .child(body)
                        .into_any_element()
                };
                messages = messages.child(
                    div()
                        .id(("assistant-message", index))
                        .role(A11y::ListItem)
                        .aria_label(SharedString::from(spoken))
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
                                                copy_transcript_text(
                                                    &copy_owner,
                                                    CopiedTarget::Message(index),
                                                    copy_body.clone(),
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
