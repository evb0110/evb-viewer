//! Composer input, presets, pasted image attachments, and send/stop dispatch.
use super::{
    Pasted, SendMessage, Target, control, focus_composer, key_of, picker, secret_control,
    selected_instance, text,
};
use crate::{
    assistant::{
        attachments,
        chat::{DocumentTab, Outgoing},
        mcp,
        runtime::{self, Assistant},
    },
    field::Field,
    shell::{settings::Settings, theme::Theme},
};
use gpui::{
    AnyElement, App, Entity, FocusHandle, Role as A11y, SharedString, Window, div, prelude::*, px,
};
use std::rc::Rc;

/// Electron's presets (`assistantPresets.ts`) and the MCP prompt carrying
/// each one's workflow: the captured `promptTexts` are byte-identical to
/// `resolveAssistantPresetInstructions` at the pin.
pub(super) const PRESETS: [(&str, &str, &str); 3] = [
    (
        "add-bookmarks",
        "assistant.presetAddBookmarks",
        "evb_rebuild_verified_bookmarks",
    ),
    (
        "number-pages",
        "assistant.presetNumberPages",
        "evb_number_pages_from_printed_pages",
    ),
    (
        "check-ocr-readiness",
        "assistant.presetCheckOcr",
        "evb_check_document_prep",
    ),
];

pub(super) fn workflow(prompt: &str) -> &'static str {
    mcp::contract()
        .prompt_texts
        .get(prompt)
        .and_then(|t| t.as_str())
        .unwrap_or_default()
}

/// Content width inside the composer field for a panel of `panel_width` px:
/// subtracts the panel border, two 8 px composer insets, and the field's own
/// 6 px horizontal padding.
pub(super) fn composer_field_width(panel_width: f32) -> f32 {
    (panel_width - 1. - 16. - 12.).max(1.)
}

pub(super) fn sync_composer_width(field: &Entity<Field>, panel_width: f32, cx: &mut App) {
    let width = composer_field_width(panel_width);
    field.update(cx, |field, _| field.set_composer_width(width));
}

/// Sends `outgoing` for the tab's document; a refusal stays in the composer.
pub(super) fn deliver(
    target: &Target,
    outgoing: Outgoing,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some((key, guard)) = key_of(target, cx) else {
        return false;
    };
    let Some(instance) = selected_instance(&target.owner, cx) else {
        return false;
    };
    let window_id = window.window_handle().window_id().as_u64();
    let Some(chats) = runtime::chats(cx) else {
        return false;
    };
    let result = chats.send(&key, &instance, window_id, guard, outgoing);
    let strings = cx.global::<Settings>().active.strings.clone();
    let sent = match result {
        Ok(()) => true,
        Err(refused) => {
            if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&target.owner) {
                panel.error = Some(refused.render(&strings));
            }
            false
        }
    };
    runtime::trace(cx);
    cx.refresh_windows();
    sent
}

/// The composer's draft and images. While a turn runs this steers it.
pub(super) fn send(target: &Target, window: &mut Window, cx: &mut App) {
    let Some((field, images)) = cx
        .global::<Assistant>()
        .panels
        .get(&target.owner)
        .filter(|p| p.open)
        .map(|p| {
            (
                p.field.clone(),
                p.images
                    .iter()
                    .map(|i| i.attachment.clone())
                    .collect::<Vec<_>>(),
            )
        })
    else {
        return;
    };
    let message = field.read(cx).entry().unwrap_or_default().trim().to_owned();
    if message.is_empty() && images.is_empty() {
        return;
    }
    let Some(instance) = selected_instance(&target.owner, cx) else {
        return;
    };
    let outgoing = Outgoing {
        shown: message.clone(),
        text: message,
        images,
        settings: runtime::settings_for(&target.owner, &instance, cx),
    };
    if deliver(target, outgoing, window, cx) {
        field.update(cx, |field, cx| field.clear_text(cx));
        if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&target.owner) {
            panel.images.clear();
            panel.error = None;
        }
        runtime::trace(cx);
        cx.refresh_windows();
    }
}

/// A preset sends its label, which the transcript shows, with its workflow.
/// The composer keeps what is being typed.
pub(super) fn send_preset(
    target: &Target,
    label: String,
    prompt: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(instance) = selected_instance(&target.owner, cx) else {
        return;
    };
    let outgoing = Outgoing {
        text: format!("{label}\n\n{}", workflow(prompt)),
        shown: label,
        images: Vec::new(),
        settings: runtime::settings_for(&target.owner, &instance, cx),
    };
    deliver(target, outgoing, window, cx);
}

static NEXT_IMAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Ctrl+V with an image on the clipboard attaches it; text pastes as before.
pub(super) fn paste_image(owner: &DocumentTab, cx: &mut App) -> bool {
    let Some(item) = cx.read_from_clipboard() else {
        return false;
    };
    let pasted: Vec<gpui::Image> = item
        .entries()
        .iter()
        .filter_map(|e| match e {
            gpui::ClipboardEntry::Image(image) => Some(image.clone()),
            _ => None,
        })
        .collect();
    if pasted.is_empty() {
        return false;
    }
    let strings = cx.global::<Settings>().active.strings.clone();
    let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) else {
        return true;
    };
    panel.error = None;
    for image in pasted {
        let name = strings
            .text("assistant.imageAttachmentFallbackName")
            .replace("{count}", &(panel.images.len() + 1).to_string());
        let id = NEXT_IMAGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match attachments::admit(
            panel.images.len(),
            id,
            name,
            image.format.mime_type(),
            image.bytes.clone(),
        ) {
            Ok(attachment) => panel.images.push(Pasted {
                attachment,
                thumb: std::sync::Arc::new(image),
            }),
            Err(refused) => {
                let limit = refused == attachments::Refused::Limit;
                panel.error = Some(refused.render(&strings));
                if limit {
                    break;
                }
            }
        }
    }
    runtime::trace(cx);
    cx.refresh_windows();
    true
}

pub(super) fn remove_image(owner: &DocumentTab, id: u64, window: &mut Window, cx: &mut App) {
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        panel.images.retain(|i| i.attachment.id != id);
        panel.error = None;
    }
    focus_composer(owner, window, cx);
    runtime::trace(cx);
    cx.refresh_windows();
}

pub(super) fn stop(target: &Target, cx: &mut App) {
    if let Some((key, _)) = key_of(target, cx)
        && let Some(chats) = cx.global_mut::<Assistant>().chats.as_mut()
    {
        chats.stop(&key);
    }
    runtime::trace(cx);
    cx.refresh_windows();
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_composer(
    owner: &DocumentTab,
    target: Rc<Target>,
    has_document: bool,
    busy: bool,
    field: Entity<Field>,
    action_focus: FocusHandle,
    pasted: Vec<(u64, String, std::sync::Arc<gpui::Image>)>,
    composer_error: Option<String>,
    picker_open: bool,
    theme: Theme,
    cx: &App,
) -> AnyElement {
    let act_target = target.clone();
    let draft_empty = field.read(cx).entry().is_none_or(|t| t.trim().is_empty());
    // While a turn runs, an empty composer stops it and a draft steers it.
    let action = if busy && draft_empty && pasted.is_empty() {
        control(
            "assistant-stop",
            text(cx, "assistant.stop"),
            &action_focus,
            theme,
            div()
                .text_sm()
                .child(text(cx, "assistant.stop"))
                .into_any_element(),
            move |_, cx| stop(&act_target, cx),
        )
    } else {
        let key = if busy {
            "assistant.sendSteer"
        } else {
            "assistant.send"
        };
        control(
            "assistant-send",
            text(cx, key),
            &action_focus,
            theme,
            div().text_sm().child(text(cx, key)).into_any_element(),
            move |window, cx| send(&act_target, window, cx),
        )
    };
    let placeholder = if has_document {
        text(cx, "assistant.documentPlaceholder")
    } else {
        text(cx, "assistant.workspacePlaceholder")
    };
    let send_target = target.clone();
    let paste_owner = owner.clone();
    let mut chips = div()
        .id("assistant-images")
        .role(A11y::List)
        .aria_label(SharedString::from(text(cx, "assistant.imageAttachments")))
        .flex()
        .flex_wrap()
        .gap_1();
    for (index, (id, name, thumb)) in pasted.iter().cloned().enumerate() {
        let remove_owner = owner.clone();
        chips = chips.child(
            div()
                .id(("assistant-image", index))
                .role(A11y::ListItem)
                .aria_label(SharedString::from(name.clone()))
                .flex()
                .items_center()
                .gap_1()
                .p_1()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .child(
                    gpui::img(thumb)
                        .size(px(32.))
                        .object_fit(gpui::ObjectFit::Cover),
                )
                .child(div().text_xs().child(name.clone()))
                .child(secret_control(
                    ("assistant-image-remove", index),
                    text(cx, "assistant.removeImageAttachment").replace("{name}", &name),
                    theme,
                    move |window, cx| remove_image(&remove_owner, id, window, cx),
                    "✕".into(),
                )),
        );
    }
    let mut presets = div().flex().flex_wrap().gap_1();
    for (index, (_, label, prompt)) in PRESETS.iter().enumerate() {
        let label = text(cx, label);
        let preset_target = target.clone();
        let sent = label.clone();
        presets = presets.child(secret_control(
            ("assistant-preset", index),
            label.clone(),
            theme,
            move |window, cx| send_preset(&preset_target, sent.clone(), prompt, window, cx),
            label,
        ));
    }
    let picker_owner = owner.clone();
    let summary = picker::model_summary(owner, cx);
    let model_button = secret_control(
        ("assistant-model-choice", 0),
        format!("{}: {summary}", text(cx, "assistant.model")),
        theme,
        move |_, cx| picker::toggle_picker(&picker_owner, cx),
        summary,
    );
    div()
        .id("assistant-composer")
        .key_context("AssistantComposer")
        .aria_label(SharedString::from(placeholder))
        .border_t_1()
        .border_color(theme.border)
        .p_2()
        .flex()
        .flex_col()
        .gap_1()
        .when(has_document, |d| d.child(presets))
        .when(!pasted.is_empty(), |d| d.child(chips))
        .when(has_document, |d| d.child(field))
        .when_some(composer_error, |d, error| {
            d.child(
                div()
                    .id("assistant-composer-error")
                    .role(A11y::Alert)
                    .aria_label(SharedString::from(error.clone()))
                    .text_xs()
                    .text_color(theme.warning)
                    .whitespace_normal()
                    .child(error),
            )
        })
        .when(picker_open, |d| d.child(picker::picker(owner, theme, cx)))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .child(model_button),
                )
                .child(action),
        )
        .capture_action(move |_: &crate::field::Paste, _, cx| {
            if paste_image(&paste_owner, cx) {
                cx.stop_propagation();
            }
        })
        .on_action(move |_: &SendMessage, window, cx| {
            send(&send_target, window, cx);
        })
        .into_any_element()
}
