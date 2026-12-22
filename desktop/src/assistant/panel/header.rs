//! Panel header, provider switcher bar, new-chat action, and secret fields.
use super::{Target, control, key_of, secret_control, set_open, text};
use crate::{
    assistant::{
        chat::DocumentTab,
        runtime::{self, Assistant},
        secrets::Secret,
    },
    shell::theme::Theme,
    viewport::Viewer,
};
use gpui::{AnyElement, App, Entity, FocusHandle, Role as A11y, div, prelude::*, px};
use std::rc::Rc;

pub(super) fn new_chat(target: &Target, cx: &mut App) {
    if let Some((key, _)) = key_of(target, cx)
        && let Some(chats) = cx.global_mut::<Assistant>().chats.as_mut()
    {
        chats.discard(&key);
    }
    runtime::trace(cx);
    cx.refresh_windows();
}

pub(super) fn next_instance(owner: &DocumentTab, cx: &mut App) {
    runtime::load_instances(cx);
    let current = runtime::selected_for(owner, cx);
    let assistant = cx.global::<Assistant>();
    let Some(instances) = &assistant.instances else {
        return;
    };
    let enabled: Vec<&String> = instances
        .iter()
        .filter(|i| i.enabled)
        .map(|i| &i.id)
        .collect();
    if enabled.is_empty() {
        return;
    }
    let at = current
        .as_ref()
        .and_then(|s| enabled.iter().position(|id| *id == s))
        .map_or(0, |i| (i + 1) % enabled.len());
    let next = enabled[at].clone();
    runtime::select_instance(owner, next, cx);
    runtime::trace(cx);
    cx.refresh_windows();
}

/// One secret field of the selected instance. A value comes from the
/// clipboard and goes straight to the credential service: it is never shown
/// or placed in a text field.
pub(super) fn secret_row(
    instance: &str,
    index: usize,
    name: &str,
    secret: &Secret,
    theme: Theme,
    cx: &App,
) -> AnyElement {
    let state = match secret {
        Secret::Value(_) => "✓".to_owned(),
        Secret::Unavailable(_) => text(cx, "dialogs.agentAssistant.secureStorageUnavailable"),
        _ => text(cx, "assistant.stateMissing"),
    };
    let (paste_name, remove_name) = (name.to_owned(), name.to_owned());
    let (paste_instance, remove_instance) = (instance.to_owned(), instance.to_owned());
    let paste_label = format!(
        "{} · {} {name}",
        text(cx, "menu.paste"),
        text(cx, "assistant.secret")
    );
    let remove_label = format!("{} {name}", text(cx, "assistant.removeEnvironment"));
    div()
        .id(("assistant-secret", index))
        .flex()
        .items_center()
        .justify_between()
        .gap_1()
        .px_2()
        .text_xs()
        .child(div().flex_1().min_w_0().child(format!("{name} · {state}")))
        .child(secret_control(
            ("assistant-secret-paste", index),
            paste_label,
            theme,
            move |_, cx| {
                let value = cx
                    .read_from_clipboard()
                    .and_then(|c| c.text())
                    .map(|t| t.trim().to_owned())
                    .unwrap_or_default();
                if !value.is_empty() {
                    let _ = runtime::store_secret(&paste_instance, &paste_name, &value, cx);
                }
                cx.refresh_windows();
            },
            text(cx, "menu.paste"),
        ))
        .child(secret_control(
            ("assistant-secret-remove", index),
            remove_label,
            theme,
            move |_, cx| {
                let _ = runtime::revoke_secret(&remove_instance, &remove_name, cx);
                cx.refresh_windows();
            },
            "✕".into(),
        ))
        .into_any_element()
}

pub(super) fn render_header(
    owner: &DocumentTab,
    close_viewer: Entity<Viewer>,
    heading: String,
    close_focus: FocusHandle,
    theme: Theme,
    cx: &App,
) -> AnyElement {
    let close_target = owner.clone();
    div()
        .flex()
        .items_center()
        .justify_between()
        .px_2()
        .py_1()
        .border_b_1()
        .border_color(theme.border)
        .child(
            div()
                .id("assistant-heading")
                .role(A11y::Heading)
                .aria_label(heading.clone())
                .flex_1()
                .min_w_0()
                .truncate()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(heading),
        )
        .child(
            crate::ui::IconButton::new("assistant-close", "ph:x", text(cx, "assistant.close"))
                .size(px(28.))
                .icon_size(px(18.))
                .icon_color(theme.primary)
                .hover_bg(theme.selected)
                .focus_handle(close_focus)
                .on_click(move |_, window, cx| {
                    set_open(&close_target, Some(&close_viewer), false, window, cx)
                }),
        )
        .into_any_element()
}

pub(super) fn render_tools(
    owner: &DocumentTab,
    target: Rc<Target>,
    instance_name: Option<String>,
    buttons: &[FocusHandle],
    theme: Theme,
    cx: &App,
) -> AnyElement {
    let provider_label = format!(
        "{}: {}",
        text(cx, "assistant.provider"),
        instance_name
            .clone()
            .unwrap_or_else(|| text(cx, "assistant.instanceMissing"))
    );
    let new_target = target;
    let provider_owner = owner.clone();
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2()
        .py_1()
        .child(control(
            "assistant-provider",
            provider_label,
            &buttons[0],
            theme,
            div()
                .text_xs()
                .child(instance_name.unwrap_or_default())
                .into_any_element(),
            move |_, cx| next_instance(&provider_owner, cx),
        ))
        .child(
            crate::ui::IconButton::new(
                "assistant-new-chat",
                "ph:plus",
                text(cx, "assistant.newChat"),
            )
            .size(px(28.))
            .icon_size(px(18.))
            .icon_color(theme.primary)
            .hover_bg(theme.selected)
            .focus_handle(buttons[1].clone())
            .on_click(move |_, _, cx| new_chat(&new_target, cx)),
        )
        .into_any_element()
}
