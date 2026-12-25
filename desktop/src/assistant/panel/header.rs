//! Single-row panel header, dismissible `AssistantProviderBanner`, new-chat
//! action, and secret fields matching Stable's `AgentAssistantPanel.vue` and
//! `AssistantProviderBanner.vue`.
use super::{Target, key_of, secret_control, selected_instance, set_open, sign_in_needed, text};
use crate::{
    assistant::{
        chat::DocumentTab,
        runtime::{self, Assistant, Catalog},
        secrets::Secret,
    },
    shell::{
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{IconButton, TooltipExt as _, tokens},
    viewport::Viewer,
};
use gpui::{
    AnyElement, App, ClickEvent, Entity, FocusHandle, FontWeight, KeyDownEvent, Role as A11y,
    SharedString, div, prelude::*, px, svg,
};
use std::rc::Rc;

pub(super) fn new_chat(target: &Target, cx: &mut App) {
    if let Some((key, _)) = key_of(target, cx)
        && let Some(chats) = cx.global_mut::<Assistant>().chats.as_mut()
    {
        chats.discard(&key);
    }
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&target.owner) {
        panel.copied = None;
        panel.error = None;
    }
    runtime::trace(cx);
    cx.refresh_windows();
}

#[cfg(test)]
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

pub(super) fn dismiss_banner(owner: &DocumentTab, status_key: String, cx: &mut App) {
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        panel.dismissed_banner = Some(status_key);
    }
    cx.refresh_windows();
}

pub(super) fn refresh_status(owner: &DocumentTab, cx: &mut App) {
    runtime::load_instances(cx);
    if let Some(instance) = selected_instance(owner, cx) {
        // Clear any failed/ready catalog entry so Refresh re-probes cleanly.
        cx.global_mut::<Assistant>().catalogs.remove(&instance.id);
        runtime::probe(&instance, cx);
    } else {
        runtime::probe_enabled(cx);
    }
    cx.refresh_windows();
}

/// Says in the panel why a change of a secret was refused, once the credential service answers.
pub(super) fn show_refusal(owner: &DocumentTab, saved: runtime::Saved, cx: &mut App) {
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        panel.error = None;
    }
    let owner = owner.clone();
    cx.spawn(async move |cx| {
        let Ok(Err(refused)) = saved.await else {
            return;
        };
        cx.update(|cx| {
            let why = refused.render(&cx.global::<Settings>().active.strings);
            if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&owner) {
                panel.error = Some(why);
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// One secret field of the selected instance. A value comes from the
/// clipboard and goes straight to the credential service: it is never shown
/// or placed in a text field.
pub(super) fn secret_row(
    owner: &DocumentTab,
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
    let (paste_owner, remove_owner) = (owner.clone(), owner.clone());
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
                let value = evb_pointer::clipboard::Wanted::Text
                    .read(|| cx.read_from_clipboard())
                    .and_then(|c| c.text())
                    .map(|t| t.trim().to_owned())
                    .unwrap_or_default();
                if !value.is_empty() {
                    let saved = runtime::store_secret(&paste_instance, &paste_name, &value, cx);
                    show_refusal(&paste_owner, saved, cx);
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
                let saved = runtime::revoke_secret(&remove_instance, &remove_name, cx);
                show_refusal(&remove_owner, saved, cx);
                cx.refresh_windows();
            },
            "✕".into(),
        ))
        .into_any_element()
}

/// Stable's single-row panel header: leading `ph:chat-circle-dots`, truncated
/// document title with tooltip, New chat (`ph:plus`), and Close (`ph:x`).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_header(
    owner: &DocumentTab,
    target: Rc<Target>,
    close_viewer: Entity<Viewer>,
    heading: String,
    has_document: bool,
    new_chat_focus: FocusHandle,
    close_focus: FocusHandle,
    theme: Theme,
    cx: &App,
) -> AnyElement {
    let close_target = owner.clone();
    let new_target = target;
    div()
        .id("assistant-header")
        .flex_none()
        .flex()
        .items_center()
        .min_w_0()
        .gap(px(tokens::SPACE_3XL))
        .px(px(tokens::SPACE_9XL))
        .py(px(tokens::SPACE_3XL))
        .border_b_1()
        .border_color(theme.border)
        .child(
            svg()
                .path("ph:chat-circle-dots")
                .size(px(tokens::ICON_SIZE_MD))
                .flex_none()
                .text_color(theme.primary),
        )
        .child(
            div()
                .id("assistant-heading")
                .role(A11y::Heading)
                .aria_label(SharedString::from(heading.clone()))
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(tokens::TEXT_SIZE_BODY))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .child(heading.clone())
                .app_tooltip(SharedString::from(heading), ""),
        )
        .child(
            IconButton::new(
                "assistant-new-chat",
                "ph:plus",
                text(cx, "assistant.newChat"),
            )
            .size(px(tokens::CONTROL_HEIGHT_XS))
            .icon_size(px(tokens::ICON_SIZE_XS))
            .icon_color(theme.muted)
            .hover_bg(theme.hover)
            .disabled(!has_document)
            .focus_handle(new_chat_focus)
            .on_click(move |_, _, cx| new_chat(&new_target, cx)),
        )
        .child(
            IconButton::new("assistant-close", "ph:x", text(cx, "assistant.close"))
                .size(px(tokens::CONTROL_HEIGHT_XS))
                .icon_size(px(tokens::ICON_SIZE_XS))
                .icon_color(theme.muted)
                .hover_bg(theme.hover)
                .focus_handle(close_focus)
                .on_click(move |_, window, cx| {
                    set_open(&close_target, Some(&close_viewer), false, window, cx)
                }),
        )
        .into_any_element()
}

/// Dismissible provider status strip/banner matching Stable's `AssistantProviderBanner.vue`.
pub(super) fn render_provider_banner(
    owner: &DocumentTab,
    dismissed: Option<&str>,
    theme: Theme,
    cx: &App,
) -> Option<AnyElement> {
    let assistant = cx.global::<Assistant>();
    let instance = selected_instance(owner, cx);

    enum BannerKind {
        Checking {
            label: String,
        },
        Alert {
            title: String,
            body: String,
            status_key: String,
        },
    }

    let kind = match instance {
        None => {
            let body = assistant
                .instances_error
                .clone()
                .unwrap_or_else(|| text(cx, "assistant.instanceMissing"));
            let status_key = format!("missing:{body}");
            if dismissed == Some(status_key.as_str()) {
                return None;
            }
            BannerKind::Alert {
                title: text(cx, "assistant.title"),
                body,
                status_key,
            }
        }
        Some(ref inst) if !inst.enabled => {
            let body = text(cx, "assistant.instanceDisabled");
            let status_key = format!("{}:disabled", inst.id);
            if dismissed == Some(status_key.as_str()) {
                return None;
            }
            BannerKind::Alert {
                title: inst.label(),
                body,
                status_key,
            }
        }
        Some(ref inst) if let Some(body) = sign_in_needed(inst, cx) => {
            let status_key = format!("{}:signed-out", inst.id);
            if dismissed == Some(status_key.as_str()) {
                return None;
            }
            BannerKind::Alert {
                title: inst.label(),
                body,
                status_key,
            }
        }
        Some(ref inst) => match assistant.catalogs.get(&inst.id) {
            Some(Catalog::Checking) => BannerKind::Checking {
                label: inst.label(),
            },
            Some(Catalog::Failed(why)) => {
                let status_key = format!("{}:failed:{why}", inst.id);
                if dismissed == Some(status_key.as_str()) {
                    return None;
                }
                BannerKind::Alert {
                    title: inst.label(),
                    body: why.clone(),
                    status_key,
                }
            }
            Some(Catalog::Ready(_)) | None => return None,
        },
    };

    let refresh_owner = owner.clone();
    match kind {
        BannerKind::Checking { label } => {
            if !runtime::checking_indicator_shown(cx) {
                return None;
            }
            let checking_text = text(cx, "assistant.checkingInstance").replace("{label}", &label);
            Some(
                div()
                    .id("assistant-provider-banner")
                    .role(A11y::Status)
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(tokens::SPACE_LG))
                    .mx(px(tokens::SPACE_9XL))
                    .mt(px(tokens::SPACE_9XL))
                    .py(px(tokens::SPACE_SM))
                    .text_size(px(tokens::TEXT_SIZE_BODY_SM))
                    .text_color(theme.muted)
                    .child(crate::ui::motion::icon(
                        "ph:circle-notch",
                        px(tokens::ICON_SIZE_XS),
                        theme.muted,
                    ))
                    .child(checking_text)
                    .child(
                        IconButton::new(
                            "assistant-banner-refresh",
                            "ph:arrows-clockwise",
                            text(cx, "assistant.refresh"),
                        )
                        .size(px(tokens::CONTROL_HEIGHT_XS))
                        .icon_size(px(tokens::ICON_SIZE_XS))
                        .icon_color(theme.muted)
                        .hover_bg(theme.hover)
                        .on_click(move |_, _, cx| refresh_status(&refresh_owner, cx)),
                    )
                    .into_any_element(),
            )
        }
        BannerKind::Alert {
            title,
            body,
            status_key,
        } => {
            let dismiss_owner = owner.clone();
            let refresh_label = text(cx, "assistant.refresh");
            let refresh_key_owner = owner.clone();
            Some(
                div()
                    .id("assistant-provider-banner")
                    .role(A11y::Alert)
                    .flex_none()
                    .min_w_0()
                    .mx(px(tokens::SPACE_9XL))
                    .mt(px(tokens::SPACE_9XL))
                    .p(px(tokens::SPACE_9XL))
                    .rounded(px(tokens::RADIUS_3XL))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.elevated)
                    .text_size(px(tokens::TEXT_SIZE_BODY_SM))
                    .text_color(theme.text)
                    .flex()
                    .flex_col()
                    .gap(px(tokens::SPACE_LG))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(tokens::SPACE_SM))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(
                                IconButton::new(
                                    "assistant-banner-dismiss",
                                    "ph:x",
                                    text(cx, "assistant.dismissStatus"),
                                )
                                .size(px(tokens::CONTROL_HEIGHT_XS))
                                .icon_size(px(tokens::ICON_SIZE_XS))
                                .icon_color(theme.muted)
                                .hover_bg(theme.hover)
                                .on_click(move |_, _, cx| {
                                    dismiss_banner(&dismiss_owner, status_key.clone(), cx);
                                }),
                            ),
                    )
                    .child(div().whitespace_normal().text_color(theme.text).child(body))
                    .child(
                        div().flex().items_center().child(
                            div()
                                .id("assistant-banner-refresh-btn")
                                .role(A11y::Button)
                                .aria_label(SharedString::from(refresh_label.clone()))
                                .keyboard_control(theme)
                                .flex()
                                .items_center()
                                .gap(px(tokens::SPACE_SM))
                                .px(px(tokens::SPACE_3XL))
                                .py(px(tokens::SPACE_SM))
                                .rounded(px(tokens::RADIUS_SM))
                                .text_size(px(tokens::TEXT_SIZE_KICKER))
                                .text_color(theme.text)
                                .hover(move |s| s.bg(theme.hover))
                                .on_click(move |_: &ClickEvent, _, cx| {
                                    refresh_status(&refresh_owner, cx);
                                })
                                .on_key_down(move |event: &KeyDownEvent, _, cx| {
                                    if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                        && !event.keystroke.modifiers.modified()
                                    {
                                        refresh_status(&refresh_key_owner, cx);
                                        cx.stop_propagation();
                                    }
                                })
                                .child(
                                    svg()
                                        .path("ph:arrows-clockwise")
                                        .size(px(tokens::ICON_SIZE_XS))
                                        .text_color(theme.muted),
                                )
                                .child(refresh_label),
                        ),
                    )
                    .into_any_element(),
            )
        }
    }
}
