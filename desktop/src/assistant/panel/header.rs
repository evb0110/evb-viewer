//! Single-row panel header, dismissible `AssistantProviderBanner`, new-chat
//! action, and secret fields matching Stable's `AgentAssistantPanel.vue` and
//! `AssistantProviderBanner.vue`.
use super::{
    Target, focus_composer, key_of,
    provider_icon::{instance_badge, render_provider_icon},
    secret_control, selected_instance, set_open, sign_in_needed, text,
};
use crate::ui::ControlStates as _;
use crate::{
    assistant::{
        chat::DocumentTab,
        providers::{self, Instance},
        runtime::{self, Assistant, Catalog},
        secrets::Secret,
    },
    shell::{
        settings::Settings,
        status::{Message as _, Voice},
        theme::{KeyboardControl, Theme},
    },
    ui::{IconButton, TooltipExt as _, tokens},
    viewport::Viewer,
};
use gpui::{
    AnyElement, App, ClickEvent, Entity, FocusHandle, FontWeight, KeyDownEvent, Role as A11y,
    SharedString, Window, div, prelude::*, px, svg,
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
        panel.pending_send = None;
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
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        panel.dismissed_banner = None;
    }
    if let Some(instance) = selected_instance(owner, cx) {
        // Clear any stale auth/catalog entry so Try again re-probes cleanly.
        let assistant = cx.global_mut::<Assistant>();
        assistant.catalogs.remove(&instance.id);
        assistant.statuses.remove(&instance.id);
        if let Some(panel) = assistant.panels.get_mut(owner) {
            panel.checking_requested = true;
        }
        runtime::probe(&instance, cx);
        let checking = matches!(
            cx.global::<Assistant>().catalogs.get(&instance.id),
            Some(Catalog::Checking)
        );
        if !checking && let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
            panel.checking_requested = false;
        }
    } else {
        runtime::probe_enabled(cx);
    }
    cx.refresh_windows();
}

pub(super) fn open_assistant_settings(window: &mut Window, cx: &mut App) {
    let Some(handle) = crate::workspace::window::WorkspaceHandle::of(window.window_handle()) else {
        return;
    };
    // Defer out of `Window::update` so the window is no longer borrowed when updated.
    cx.defer(move |cx| {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.show_assistant_settings(window, cx);
        });
    });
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
        Secret::NeedsReauthorization | Secret::Revoked => {
            text(cx, "assistant.statusNeedsAttention")
        }
        Secret::NotConfigured => text(cx, "assistant.stateMissing"),
    };
    let (paste_name, remove_name) = (name.to_owned(), name.to_owned());
    let (paste_instance, remove_instance) = (instance.to_owned(), instance.to_owned());
    let (paste_owner, remove_owner) = (owner.clone(), owner.clone());
    fn report_secret_save(saved: runtime::Saved, owner: DocumentTab, cx: &mut App) {
        cx.spawn(async move |cx| {
            if let Ok(result) = saved.await {
                cx.update(|cx| {
                    let strings = cx.global::<Settings>().active.strings.clone();
                    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&owner) {
                        panel.error = result.err().map(|refused| refused.render(&strings));
                    }
                    cx.refresh_windows();
                });
            }
        })
        .detach();
    }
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
        .text_size(crate::ui::font_px(cx, tokens::FONT_SIZE_XS))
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
                    report_secret_save(saved, paste_owner.clone(), cx);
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
                report_secret_save(saved, remove_owner.clone(), cx);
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
        .py(px(tokens::SPACE_LG))
        .border_b_1()
        .border_color(theme.border)
        .child(
            svg()
                .path("ph:chat-circle-dots")
                .size(px(tokens::ICON_SIZE_SM))
                .flex_none()
                .text_color(theme.muted),
        )
        .child(
            div()
                .id("assistant-heading")
                .role(A11y::Heading)
                .aria_label(SharedString::from(heading.clone()))
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(crate::ui::font_px(cx, tokens::TEXT_SIZE_BODY_SM))
                .font_weight(FontWeight::MEDIUM)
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
            .states(theme.bar)
            .disabled(!has_document)
            .focus_handle(new_chat_focus)
            .on_click(move |_, _, cx| new_chat(&new_target, cx)),
        )
        .child(
            IconButton::new("assistant-close", "ph:x", text(cx, "assistant.close"))
                .size(px(tokens::CONTROL_HEIGHT_XS))
                .icon_size(px(tokens::ICON_SIZE_XS))
                .icon_color(theme.muted)
                .states(theme.bar)
                .focus_handle(close_focus)
                .on_click(move |_, window, cx| {
                    set_open(&close_target, Some(&close_viewer), false, window, cx)
                }),
        )
        .into_any_element()
}

fn banner_card(cx: &App, theme: Theme) -> gpui::Stateful<gpui::Div> {
    div()
        .id("assistant-provider-banner")
        .debug_selector(|| "assistant-provider-banner".to_owned())
        .flex_none()
        .min_w_0()
        .mx(px(tokens::SPACE_9XL))
        .mt(px(tokens::SPACE_3XL))
        .p(px(tokens::SPACE_9XL))
        .rounded(px(tokens::RADIUS_3XL))
        .border_1()
        .border_color(theme.border)
        .bg(theme.elevated)
        .text_size(crate::ui::font_px(cx, tokens::TEXT_SIZE_BODY_SM))
        .text_color(theme.text)
        .flex()
        .flex_col()
        .gap(px(tokens::SPACE_LG))
}

pub(super) fn shorten_start(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let tail: String = text
        .chars()
        .skip(count - max_chars.saturating_sub(1))
        .collect();
    format!("…{tail}")
}

#[allow(clippy::too_many_arguments)]
fn banner_button(
    cx: &App,
    selector: String,
    label: String,
    detail: Option<(String, String)>,
    tooltip: Option<String>,
    icon: AnyElement,
    focus: Option<FocusHandle>,
    bordered: bool,
    blocked: bool,
    theme: Theme,
    act: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> gpui::Stateful<gpui::Div> {
    let key_act = act.clone();
    let accessible = tooltip.clone().unwrap_or_else(|| label.clone());
    let text_el: AnyElement = match detail {
        Some((detail_sel, detail_text)) => div()
            .flex()
            .flex_col()
            .min_w_0()
            .max_w_full()
            .items_start()
            .child(div().max_w_full().truncate().child(label))
            .child(
                div()
                    .id(SharedString::from(detail_sel.clone()))
                    .debug_selector(move || detail_sel)
                    .max_w_full()
                    .truncate()
                    .text_size(crate::ui::font_px(cx, tokens::TEXT_SIZE_KICKER))
                    .text_color(theme.muted)
                    .child(shorten_start(&detail_text, 24)),
            )
            .into_any_element(),
        None => div().min_w_0().truncate().child(label).into_any_element(),
    };
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .role(A11y::Button)
        .aria_label(SharedString::from(accessible))
        .when_some(tooltip, |el, tip| {
            el.app_tooltip(SharedString::from(tip), "")
        })
        .min_w_0()
        .max_w_full()
        .flex()
        .items_center()
        .gap(px(tokens::SPACE_SM))
        .px(px(tokens::SPACE_3XL))
        .py(px(tokens::SPACE_SM))
        .rounded(px(tokens::RADIUS_SM))
        .when(bordered, |el| {
            el.border_1().border_color(theme.strong_border)
        })
        .text_size(crate::ui::font_px(
            cx,
            if bordered {
                tokens::TEXT_SIZE_BODY_SM
            } else {
                tokens::TEXT_SIZE_KICKER
            },
        ))
        .text_color(theme.text)
        .when(blocked, |el| {
            el.opacity(tokens::OPACITY_DISABLED)
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
        })
        .when(!blocked, |el| {
            el.when_some(focus, |el, fh| el.track_focus(&fh))
                .keyboard_control(theme)
                .control_states(theme.raised, false)
                .on_click(move |_: &ClickEvent, window, cx| act(window, cx))
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space")
                        && !event.keystroke.modifiers.modified()
                    {
                        key_act(window, cx);
                        cx.stop_propagation();
                    }
                })
        })
        .child(div().flex_none().child(icon))
        .child(text_el)
}

pub(super) fn chooser_candidates(owner: &DocumentTab, cx: &App) -> (Vec<Instance>, bool) {
    let assistant = cx.global::<Assistant>();
    if selected_instance(owner, cx).is_some() || assistant.instances_error.is_some() {
        return (Vec::new(), false);
    }
    let mut enabled: Vec<Instance> = assistant
        .instances
        .iter()
        .flatten()
        .filter(|i| i.enabled)
        .cloned()
        .collect();
    let all_missing = enabled.iter().all(|i| {
        assistant
            .catalogs
            .get(&i.id)
            .is_some_and(Catalog::is_missing)
    });
    if enabled.is_empty() || all_missing {
        return (Vec::new(), false);
    }
    let mut hinted = enabled.iter().enumerate().filter(|(_, i)| {
        assistant
            .choices
            .get(&i.id)
            .and_then(|c| c.model.as_deref())
            .is_some_and(|m| !m.trim().is_empty())
    });
    if let (Some((idx, _)), None) = (hinted.next(), hinted.next()) {
        let first = enabled.remove(idx);
        enabled.insert(0, first);
        return (enabled, true);
    }
    (enabled, false)
}

pub(super) fn awaiting_choice(owner: &DocumentTab, cx: &App) -> bool {
    !chooser_candidates(owner, cx).0.is_empty()
}

pub(super) fn choose_inline(owner: &DocumentTab, id: String, window: &mut Window, cx: &mut App) {
    if !chooser_candidates(owner, cx).0.iter().any(|i| i.id == id) {
        focus_composer(owner, window, cx);
        cx.refresh_windows();
        return;
    }
    let current = cx
        .global::<Assistant>()
        .panels
        .get(owner)
        .map(|p| super::composer::current_draft(p, cx));
    let pending = cx
        .global_mut::<Assistant>()
        .panels
        .get_mut(owner)
        .and_then(|p| {
            let q = p.pending_send.as_ref()?;
            if q.instance.is_some() {
                return None;
            }
            if q.draft.is_some() && q.draft != current {
                p.pending_send = None;
                return None;
            }
            p.pending_send.take()
        });
    runtime::select_instance(owner, id.clone(), cx);
    focus_composer(owner, window, cx);
    if let Some(mut pending) = pending {
        pending.instance = Some(id.clone());
        if matches!(
            cx.global::<Assistant>().catalogs.get(&id),
            Some(Catalog::Checking)
        ) {
            if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
                panel.pending_send = Some(pending);
            }
        } else {
            super::composer::complete_pending_send(owner.clone(), pending, cx);
        }
    }
    runtime::trace(cx);
    cx.refresh_windows();
}

pub(super) fn render_provider_banner(
    owner: &DocumentTab,
    dismissed: Option<&str>,
    theme: Theme,
    cx: &App,
) -> Option<AnyElement> {
    let assistant = cx.global::<Assistant>();
    let all = assistant.instances.as_deref().unwrap_or(&[]);
    let (candidates, _) = chooser_candidates(owner, cx);
    if !candidates.is_empty() {
        let title = text(cx, "assistant.chooseProvider");
        let focuses = assistant
            .panels
            .get(owner)
            .map(|p| p.chooser_focus.clone())
            .unwrap_or_default();
        let buttons = candidates.iter().fold(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::SPACE_SM)),
            |row, inst| {
                let icon = render_provider_icon(
                    inst.driver,
                    &instance_badge(inst, all),
                    inst.accent_color.as_deref(),
                    14.0,
                    theme,
                );
                let (own, id) = (owner.clone(), inst.id.clone());
                let (mut primary, mut detail) =
                    providers::clear_label_parts(inst, &candidates, &assistant.statuses, true);
                let auth = assistant.statuses.get(&inst.id).map(|s| &s.auth);
                if auth == Some(&providers::account::Auth::Endpoint) {
                    let endpoint = text(cx, "assistant.authCustomEndpoint");
                    primary = format!("{primary} · {endpoint}");
                    detail = Some(inst.id.clone());
                }
                let mut full = match &detail {
                    Some(d) => format!("{primary} · {d}"),
                    None => primary.clone(),
                };
                let found = assistant.is_found(inst);
                if !found {
                    let missing = assistant.is_checked(inst);
                    let why = ["assistant.stateChecking", "assistant.statusNotFound"];
                    full = format!("{full} · {}", text(cx, why[usize::from(missing)]));
                }
                row.child(banner_button(
                    cx,
                    format!("assistant-choose-{}", inst.id),
                    primary,
                    detail.map(|d| (format!("assistant-choose-detail-{}", inst.id), d)),
                    Some(full),
                    icon,
                    focuses.get(&inst.id).cloned(),
                    true,
                    !found,
                    theme,
                    move |window, cx| choose_inline(&own, id.clone(), window, cx),
                ))
            },
        );
        let note = |k: &'static str| {
            div()
                .whitespace_normal()
                .text_size(crate::ui::font_px(cx, tokens::TEXT_SIZE_KICKER))
                .text_color(theme.muted)
                .child(text(cx, k))
        };
        return Some(
            banner_card(cx, theme)
                .child(
                    div()
                        .id("assistant-chooser-heading")
                        .font_weight(FontWeight::SEMIBOLD)
                        .message(Voice::Status, title.clone())
                        .child(title),
                )
                .child(buttons)
                .child(note("assistant.chooseProviderPrivacy"))
                .when(assistant.choice_session_only(), |el| {
                    el.child(
                        note("assistant.choiceSessionOnly").id("assistant-session-only-notice"),
                    )
                })
                .into_any_element(),
        );
    }

    let instance = selected_instance(owner, cx);
    let label_of = |inst: &Instance| providers::clear_label(inst, all, &assistant.statuses, false);
    // (title, body, status_key, retry, settings); None title means Checking.
    let (title, body, status_key, show_retry, show_settings) = match instance {
        None => {
            let (body, key) = if let Some(err) = &assistant.instances_error {
                (err.clone(), format!("missing:{err}"))
            } else if !all.iter().any(|i| i.enabled) {
                (
                    text(cx, "assistant.noProvidersEnabled"),
                    "none-enabled".into(),
                )
            } else {
                (
                    text(cx, "assistant.noProvidersInstalled"),
                    "none-installed".into(),
                )
            };
            (Some(text(cx, "assistant.title")), body, key, false, true)
        }
        Some(ref inst) if !inst.enabled => (
            Some(label_of(inst)),
            text(cx, "assistant.instanceDisabled"),
            format!("{}:disabled", inst.id),
            false,
            true,
        ),
        Some(ref inst) => {
            if let Some(body) = sign_in_needed(inst, cx) {
                (
                    Some(label_of(inst)),
                    body,
                    format!("{}:signed-out", inst.id),
                    true,
                    false,
                )
            } else {
                match assistant.catalogs.get(&inst.id) {
                    Some(Catalog::Checking) => {
                        if !assistant
                            .panels
                            .get(owner)
                            .is_some_and(|p| p.pending_send.is_some() || p.checking_requested)
                        {
                            return None;
                        }
                        (None, String::new(), String::new(), false, false)
                    }
                    Some(catalog @ (Catalog::Blocked(_) | Catalog::Failed(_))) => {
                        let is_missing = catalog.is_missing();
                        let all_missing = is_missing
                            && all.iter().filter(|i| i.enabled).all(|i| {
                                assistant
                                    .catalogs
                                    .get(&i.id)
                                    .is_some_and(Catalog::is_missing)
                            });
                        let strings = &cx.global::<Settings>().active.strings;
                        let body = if all_missing {
                            text(cx, "assistant.noProvidersInstalled")
                        } else {
                            catalog.reason(inst, strings).unwrap_or_default()
                        };
                        let key = format!("{}:failed:{body}", inst.id);
                        (Some(label_of(inst)), body, key, !is_missing, true)
                    }
                    Some(Catalog::Ready(_)) | None => {
                        if !assistant.choice_session_only() {
                            return None;
                        }
                        (
                            Some(label_of(inst)),
                            text(cx, "assistant.choiceSessionOnly"),
                            "prefs:session-only".into(),
                            false,
                            false,
                        )
                    }
                }
            }
        }
    };

    let Some(title) = title else {
        let checking_text = text(cx, "assistant.checking");
        return Some(
            div()
                .id("assistant-provider-banner")
                .debug_selector(|| "assistant-provider-banner".to_owned())
                .flex_none()
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_LG))
                .mx(px(tokens::SPACE_9XL))
                .mt(px(tokens::SPACE_3XL))
                .py(px(tokens::SPACE_SM))
                .text_size(crate::ui::font_px(cx, tokens::TEXT_SIZE_BODY_SM))
                .text_color(theme.muted)
                .child(crate::ui::motion::icon(
                    "ph:circle-notch",
                    px(tokens::ICON_SIZE_XS),
                    theme.muted,
                ))
                .child(
                    div()
                        .id("assistant-provider-checking-message")
                        .message(Voice::Status, checking_text.clone())
                        .child(checking_text),
                )
                .into_any_element(),
        );
    };
    if dismissed == Some(status_key.as_str()) {
        return None;
    }
    let (dismiss_owner, refresh_owner) = (owner.clone(), owner.clone());
    let spoken = if body.contains(&title) || title == text(cx, "assistant.title") {
        body.clone()
    } else {
        format!("{title}: {body}")
    };
    let icon = |p: &'static str| {
        svg()
            .path(p)
            .size(px(tokens::ICON_SIZE_XS))
            .text_color(theme.muted)
            .into_any_element()
    };
    Some(
        banner_card(cx, theme)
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
                        .states(theme.raised)
                        .on_click(move |_, _, cx| {
                            dismiss_banner(&dismiss_owner, status_key.clone(), cx)
                        }),
                    ),
            )
            .child(
                div()
                    .id("assistant-provider-alert-message")
                    .whitespace_normal()
                    .text_color(theme.text)
                    .message(Voice::Alert, spoken)
                    .child(body),
            )
            .when(show_retry || show_settings, |card| {
                card.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(tokens::SPACE_SM))
                        .when(show_retry, |row| {
                            row.child(banner_button(
                                cx,
                                "assistant-banner-refresh-btn".into(),
                                text(cx, "assistant.tryAgain"),
                                None,
                                None,
                                icon("ph:arrows-clockwise"),
                                None,
                                false,
                                false,
                                theme,
                                move |_, cx| refresh_status(&refresh_owner, cx),
                            ))
                        })
                        .when(show_settings, |row| {
                            row.child(banner_button(
                                cx,
                                "assistant-banner-settings-btn".into(),
                                text(cx, "assistant.openSettings"),
                                None,
                                None,
                                icon("ph:gear"),
                                None,
                                false,
                                false,
                                theme,
                                open_assistant_settings,
                            ))
                        }),
                )
            })
            .into_any_element(),
    )
}
