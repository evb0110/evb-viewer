//! External MCP setup guide and pending confirmation view, matching Stable's
//! `SettingsAgentPanel.vue` Setup Guide modal layout.
use super::{ClosePanel, PanelNext, PanelPrevious, WIDTH, button, text};
use crate::{
    assistant::{
        codex_registration::State as Registration,
        runtime::{self, Assistant},
    },
    shell::{
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{IconButton, tokens},
    viewport::Viewer,
};
use gpui::{
    AnyElement, App, ClickEvent, Entity, FontWeight, Hsla, KeyDownEvent, MouseButton, Role as A11y,
    SharedString, Window, div, prelude::*, px, relative, rgba, svg,
};

/// Fixed width for the copy button so toggling between "Copy" and "Copied" across all 9
/// locales never changes button geometry or shifts surrounding layout.
const COPY_BUTTON_WIDTH: f32 = 128.0;

/// Returns focus to the document, as closing a dialog does.
fn refocus(viewer: &Option<Entity<Viewer>>, window: &mut Window, cx: &mut App) {
    if let Some(viewer) = viewer {
        let focus = viewer.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }
}

fn fallback_snippets(server: &str, url: &str) -> Vec<(&'static str, String)> {
    let cursor = serde_json::json!({
        "mcpServers": {
            server: {
                "url": url,
            }
        }
    });
    vec![
        ("codex", format!("codex mcp add {server} --url {url}")),
        (
            "claude",
            format!("claude mcp add --transport http --scope user {server} {url}"),
        ),
        (
            "cursor",
            serde_json::to_string_pretty(&cursor).unwrap_or_default(),
        ),
    ]
}

/// The External MCP setup guide, after Electron's "Connect External MCP":
/// description, server and URL details `<dl>`, pending confirmation alert card,
/// Codex registration status, numbered Codex steps, Codex / Claude Code / Cursor
/// code blocks with zero-reflow `ph:copy` / `ph:check` copy buttons, availability
/// note, and footer Close button.
pub(super) fn guide(
    window_id: u64,
    theme: Theme,
    viewer: Option<Entity<Viewer>>,
    cx: &App,
) -> AnyElement {
    let active = &cx.global::<Settings>().active;
    let dark = active.dark;
    let scale = active.scale();
    let palette = if dark { tokens::DARK } else { tokens::LIGHT };
    let primary_fg: Hsla = rgba(palette.primary_fg).into();
    let primary_hover: Hsla = rgba(palette.primary_hover).into();
    let warning_color: Hsla = rgba(palette.warning).into();

    let assistant = cx.global::<Assistant>();
    let g = &assistant.guide;
    let t = |key: &'static str| text(cx, key);

    let unavailable = t("settings.agentMcpUnavailable");
    let server_name = if g.server.trim().is_empty() {
        unavailable.clone()
    } else {
        g.server.clone()
    };
    let server_url = if g.url.trim().is_empty() {
        unavailable
    } else {
        g.url.clone()
    };

    let section_heading = |title: String| {
        div()
            .text_size(px(tokens::TEXT_SIZE_BODY * scale))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.text)
            .child(title)
    };
    let note = |body: String| {
        div()
            .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
            .text_color(theme.muted)
            .whitespace_normal()
            .child(body)
    };

    // Server / URL details <dl> card matching `.settings-agent-details--guide`.
    let detail_row = |id: &'static str, label: String, value: String| {
        div()
            .id(id)
            .flex()
            .flex_row()
            .items_baseline()
            .gap(px(tokens::SPACE_6XL * scale))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .w(relative(0.32))
                    .flex_none()
                    .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                    .text_color(theme.muted)
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(tokens::FONT_MONO[0])
                    .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                    .text_color(theme.text)
                    .whitespace_normal()
                    .child(value),
            )
    };
    let details_card = div()
        .id("mcp-guide-details")
        .role(A11y::Group)
        .aria_label(SharedString::from(t("settings.agentMcpSetupTitle")))
        .flex()
        .flex_col()
        .gap(px(tokens::SPACE_MD * scale))
        .w_full()
        .py(px(tokens::SPACE_6XL * scale))
        .border_y_1()
        .border_color(theme.border)
        .child(detail_row(
            "mcp-guide-detail-server",
            t("settings.agentMcpServerName"),
            server_name.clone(),
        ))
        .child(detail_row(
            "mcp-guide-detail-url",
            t("settings.agentMcpUrl"),
            server_url.clone(),
        ));

    let mut body = div()
        .id("mcp-guide-body")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(tokens::SPACE_9XL * scale))
        .p(px(tokens::SPACE_12XL * scale))
        .child(note(t("settings.agentMcpSetupDescription")))
        .child(details_card);

    if let Some(pending) = assistant.pending {
        let (title, message, allow, cancel) = match pending {
            runtime::Pending::Enable | runtime::Pending::Repair => (
                "dialogs.agentMcp.enableTitle",
                "dialogs.agentMcp.enableMessage",
                "dialogs.agentMcp.enableAllow",
                "dialogs.agentMcp.cancel",
            ),
            runtime::Pending::Disable => (
                "dialogs.agentMcp.disableTitle",
                "dialogs.agentMcp.disableMessage",
                "dialogs.agentMcp.disableAllow",
                "dialogs.agentMcp.cancel",
            ),
            runtime::Pending::InstallCodex => (
                "dialogs.agentMcp.codexMissingTitle",
                "dialogs.agentMcp.codexMissingMessage",
                "dialogs.agentMcp.openInstall",
                "dialogs.agentMcp.cancel",
            ),
        };
        let detail = if pending == runtime::Pending::InstallCodex {
            t("dialogs.agentMcp.codexMissingDetail")
        } else {
            t("dialogs.agentMcp.configDetail")
                .replace("{server}", &server_name)
                .replace("{url}", &server_url)
        };
        let allow_btn = {
            let label = t(allow);
            let back = viewer.clone();
            let act = move |window: &mut Window, cx: &mut App| {
                runtime::answer(true, cx);
                refocus(&back, window, cx);
            };
            let key_act = act.clone();
            let mut el = div()
                .id("mcp-guide-allow")
                .debug_selector(|| "mcp-guide-allow".into())
                .role(A11y::Button)
                .aria_label(SharedString::from(label.clone()))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(px(tokens::CONTROL_HEIGHT_SM * scale))
                .px(px(tokens::SPACE_9XL * scale))
                .rounded(px(tokens::CONTROL_RADIUS))
                .border_1()
                .border_color(theme.primary)
                .bg(theme.primary)
                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(primary_fg)
                .cursor_pointer()
                .hover(move |s| s.bg(primary_hover).border_color(primary_hover))
                .keyboard_control(theme)
                .child(label)
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_: &ClickEvent, window, cx| act(window, cx))
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space")
                        && !event.keystroke.modifiers.modified()
                    {
                        key_act(window, cx);
                        cx.stop_propagation();
                    }
                });
            if let Some(focus) = &g.allow {
                el = el.track_focus(focus);
            }
            el
        };
        let cancel_btn = {
            let label = t(cancel);
            let back = viewer.clone();
            let act = move |window: &mut Window, cx: &mut App| {
                runtime::answer(false, cx);
                refocus(&back, window, cx);
            };
            let key_act = act.clone();
            div()
                .id("mcp-guide-cancel")
                .debug_selector(|| "mcp-guide-cancel".into())
                .role(A11y::Button)
                .aria_label(SharedString::from(label.clone()))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(px(tokens::CONTROL_HEIGHT_SM * scale))
                .px(px(tokens::SPACE_9XL * scale))
                .rounded(px(tokens::CONTROL_RADIUS))
                .border_1()
                .border_color(theme.border)
                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text)
                .cursor_pointer()
                .hover(move |s| s.bg(theme.hover))
                .keyboard_control(theme)
                .child(label)
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_: &ClickEvent, window, cx| act(window, cx))
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space")
                        && !event.keystroke.modifiers.modified()
                    {
                        key_act(window, cx);
                        cx.stop_propagation();
                    }
                })
        };

        body = body.child(
            div()
                .id("mcp-guide-confirm")
                .role(A11y::AlertDialog)
                .aria_label(SharedString::from(t(title)))
                .p(px(tokens::SPACE_9XL * scale))
                .rounded(px(tokens::RADIUS_2XL))
                .border_1()
                .border_color(theme.primary)
                .bg(theme.elevated)
                .flex()
                .flex_col()
                .gap(px(tokens::SPACE_6XL * scale))
                .child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.strong)
                        .child(t(title)),
                )
                .child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .text_color(theme.text)
                        .whitespace_normal()
                        .child(t(message)),
                )
                .child(note(detail))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(tokens::SPACE_MD * scale))
                        .justify_end()
                        .child(cancel_btn)
                        .child(allow_btn),
                ),
        );
    }

    let (status_icon, status_color, status) = match (&g.codex, &g.registration, g.busy) {
        (_, _, true) => (
            "ph:circle-notch",
            theme.dimmed,
            t("settings.agentMcpStatusStarting"),
        ),
        (None, ..) => (
            "ph:warning-circle",
            warning_color,
            format!(
                "{} · {}",
                t("settings.agentMcpStatusCodexMissing"),
                t("settings.agentMcpInstallHint")
            ),
        ),
        (Some(_), Some(Registration::Configured), _) => (
            "ph:check-circle",
            theme.success,
            t("settings.agentMcpStatusReady"),
        ),
        (Some(_), Some(Registration::Missing), _) => (
            "ph:warning-circle",
            warning_color,
            t("settings.agentMcpStatusMissing"),
        ),
        (Some(_), Some(Registration::Mismatched), _) => (
            "ph:warning-circle",
            warning_color,
            format!(
                "{} · {}",
                t("settings.agentMcpStatusMismatched"),
                t("settings.agentMcpStatusMismatchedHint")
            ),
        ),
        (Some(_), None, _) => (
            "ph:circle-notch",
            theme.dimmed,
            t("settings.agentMcpStatusStarting"),
        ),
    };
    let running = assistant.external.is_some();
    body = body.child(
        div()
            .flex()
            .flex_col()
            .gap(px(tokens::SPACE_SM * scale))
            .child(section_heading(t("settings.agentMcpCodex")))
            .child(
                div()
                    .id("mcp-guide-status")
                    .role(A11y::Status)
                    .aria_label(SharedString::from(status.clone()))
                    .flex()
                    .items_start()
                    .gap(px(tokens::SPACE_SM * scale))
                    .child(
                        svg()
                            .path(status_icon)
                            .size(px(tokens::ICON_SIZE_SM * scale))
                            .flex_none()
                            .mt(px(tokens::SPACE_3XS * scale))
                            .text_color(status_color),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                            .text_color(theme.text)
                            .whitespace_normal()
                            .child(status),
                    ),
            )
            .when(!running, |d| {
                d.child(note(t("settings.agentMcpStatusServerStopped")))
            })
            .when_some(g.error.clone(), |d, error| {
                d.child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .text_color(theme.error)
                        .whitespace_normal()
                        .child(format!("{}: {error}", t("settings.agentMcpStatusError"))),
                )
            })
            .when(
                matches!(g.registration, Some(Registration::Mismatched)) && running,
                |d| {
                    d.child(div().flex().pt(px(tokens::SPACE_XS * scale)).child(button(
                        "mcp-guide-repair",
                        t("settings.agentMcpRepair"),
                        theme,
                        |_, cx| runtime::repair(cx),
                    )))
                },
            ),
    );

    let owned_fallback;
    let snippets: &[(&'static str, String)] = if g.snippets.is_empty() {
        owned_fallback = fallback_snippets(&server_name, &server_url);
        &owned_fallback
    } else {
        &g.snippets
    };

    for (idx, (client, snippet)) in snippets.iter().enumerate() {
        let name: &'static str = client;
        let copied = g.copied == Some(name);
        let value = snippet.clone();
        let (title_key, numbered_steps, desc_key): (
            &'static str,
            &[&'static str],
            Option<&'static str>,
        ) = match name {
            "codex" => (
                "settings.agentMcpSetupCodexTitle",
                &[
                    "settings.agentMcpSetupCodexAccess",
                    "settings.agentMcpSetupCodexEnable",
                    "settings.agentMcpSetupCodexVerify",
                ],
                None,
            ),
            "claude" => (
                "settings.agentMcpSetupClaudeTitle",
                &[],
                Some("settings.agentMcpSetupClaudeDescription"),
            ),
            _ => (
                "settings.agentMcpSetupCursorTitle",
                &[],
                Some("settings.agentMcpSetupCursorDescription"),
            ),
        };
        let copy_text = t(if copied {
            "assistant.copyMessageCopied"
        } else {
            "menu.copy"
        });
        let copy_aria = if copied {
            copy_text.clone()
        } else {
            format!("{} · {}", t("menu.copy"), t(title_key))
        };
        let copy_icon = if copied { "ph:check" } else { "ph:copy" };
        let copy_act = move |_: &mut Window, cx: &mut App| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(value.clone()));
            cx.global_mut::<Assistant>().guide.copied = Some(name);
            runtime::trace_guide(cx);
            cx.refresh_windows();
        };
        let copy_key_act = copy_act.clone();

        let copy_btn = div()
            .id(("mcp-guide-copy", idx))
            .debug_selector(move || format!("mcp-guide-copy-{name}"))
            .role(A11y::Button)
            .aria_label(SharedString::from(copy_aria))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(tokens::SPACE_SM * scale))
            .w(px(COPY_BUTTON_WIDTH * scale))
            .h(px(tokens::CONTROL_HEIGHT_XS * scale))
            .px(px(tokens::SPACE_3XL * scale))
            .rounded(px(tokens::CONTROL_RADIUS))
            .border_1()
            .border_color(if copied { theme.success } else { theme.border })
            .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if copied { theme.success } else { theme.text })
            .cursor_pointer()
            .hover(move |s| s.bg(theme.hover))
            .keyboard_control(theme)
            .child(
                svg()
                    .path(copy_icon)
                    .size(px(tokens::ICON_SIZE_XS * scale))
                    .flex_none()
                    .text_color(if copied { theme.success } else { theme.muted }),
            )
            .child(div().min_w_0().truncate().child(copy_text))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(move |_: &ClickEvent, window, cx| copy_act(window, cx))
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                    && !event.keystroke.modifiers.modified()
                {
                    copy_key_act(window, cx);
                    cx.stop_propagation();
                }
            });

        let mut section = div()
            .id(("mcp-guide-section", idx))
            .flex()
            .flex_col()
            .gap(px(tokens::SPACE_3XL * scale))
            .child(section_heading(t(title_key)));

        if !numbered_steps.is_empty() {
            section = section.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(tokens::SPACE_XS * scale))
                    .children(numbered_steps.iter().enumerate().map(|(step_idx, key)| {
                        div()
                            .flex()
                            .items_start()
                            .gap(px(tokens::SPACE_SM * scale))
                            .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                            .text_color(theme.muted)
                            .child(
                                div()
                                    .w(px(tokens::SPACE_12XL * scale))
                                    .flex_none()
                                    .font_family(tokens::FONT_MONO[0])
                                    .child(format!("{}.", step_idx + 1)),
                            )
                            .child(div().flex_1().min_w_0().whitespace_normal().child(t(key)))
                    })),
            );
        } else if let Some(desc) = desc_key {
            section = section.child(note(t(desc)));
        }

        section = section.child(
            div()
                .flex()
                .flex_col()
                .gap(px(tokens::SPACE_SM * scale))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .p(px(tokens::SPACE_6XL * scale))
                        .rounded(px(tokens::RADIUS_MD))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.elevated)
                        .font_family(tokens::FONT_MONO[0])
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .text_color(theme.text)
                        .whitespace_normal()
                        .child(snippet.clone()),
                )
                .child(div().flex().justify_end().child(copy_btn)),
        );

        body = body.child(section);
    }

    body = body.child(note(t("settings.agentMcpSetupAvailability")));

    let footer_close = {
        let label = t("settings.close");
        let close_act = move |_: &mut Window, cx: &mut App| close_guide(window_id, cx);
        let key_close = close_act;
        div()
            .id("mcp-guide-footer-close")
            .debug_selector(|| "mcp-guide-footer-close".into())
            .role(A11y::Button)
            .aria_label(SharedString::from(label.clone()))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(tokens::CONTROL_HEIGHT_SM * scale))
            .px(px(tokens::SPACE_9XL * scale))
            .rounded(px(tokens::CONTROL_RADIUS))
            .border_1()
            .border_color(theme.border)
            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text)
            .cursor_pointer()
            .hover(move |s| s.bg(theme.hover))
            .keyboard_control(theme)
            .child(label)
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(move |_: &ClickEvent, window, cx| close_act(window, cx))
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                    && !event.keystroke.modifiers.modified()
                {
                    key_close(window, cx);
                    cx.stop_propagation();
                }
            })
    };

    div()
        .id("mcp-guide")
        .key_context("AssistantPanel")
        .role(A11y::Complementary)
        .aria_label(SharedString::from(t("settings.agentMcpSetupTitle")))
        .flex_none()
        .w(px(WIDTH))
        .h_full()
        .flex()
        .flex_col()
        .border_l_1()
        .border_color(theme.border)
        .bg(theme.chrome)
        .text_color(theme.text)
        .on_action(|_: &PanelNext, window, cx| window.focus_next(cx))
        .on_action(|_: &PanelPrevious, window, cx| window.focus_prev(cx))
        .on_action(move |_: &ClosePanel, _, cx| close_guide(window_id, cx))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(tokens::SPACE_6XL * scale))
                .px(px(tokens::SPACE_12XL * scale))
                .py(px(tokens::SPACE_6XL * scale))
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .id("mcp-guide-heading")
                        .role(A11y::Heading)
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.strong)
                        .child(t("settings.agentMcpSetupTitle")),
                )
                .child(
                    IconButton::new("mcp-guide-close", "ph:x", t("common.close"))
                        .size(px(28.0 * scale))
                        .icon_size(px(tokens::ICON_SIZE_SM * scale))
                        .icon_color(theme.muted)
                        .hover_fg(theme.text)
                        .hover_bg(theme.hover)
                        .on_click(move |_, _, cx| close_guide(window_id, cx)),
                ),
        )
        .child(body)
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .px(px(tokens::SPACE_12XL * scale))
                .py(px(tokens::SPACE_6XL * scale))
                .border_t_1()
                .border_color(theme.border)
                .child(footer_close),
        )
        .into_any_element()
}

fn close_guide(window_id: u64, cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    assistant.guides.remove(&window_id);
    let open = !assistant.guides.is_empty();
    let pending = assistant.pending.is_some();
    // Closing the guide with a change still unanswered cancels it.
    if pending && !open {
        runtime::answer(false, cx);
    }
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::{
        catalog::{LANGUAGES, Strings},
        settings::PreferenceEdit,
    };
    use gpui::{Context, Modifiers, Render, TestAppContext, VisualTestContext, size};

    #[test]
    fn every_mcp_guide_key_exists_in_all_nine_locales() {
        let keys = [
            "settings.agentMcpSetupTitle",
            "settings.agentMcpSetupDescription",
            "settings.agentMcpServerName",
            "settings.agentMcpUrl",
            "settings.agentMcpUnavailable",
            "settings.agentMcpCodex",
            "settings.agentMcpRepair",
            "settings.agentMcpInstallHint",
            "settings.agentMcpStatusReady",
            "settings.agentMcpStatusMissing",
            "settings.agentMcpStatusMismatched",
            "settings.agentMcpStatusMismatchedHint",
            "settings.agentMcpStatusCodexMissing",
            "settings.agentMcpStatusServerStopped",
            "settings.agentMcpStatusStarting",
            "settings.agentMcpStatusError",
            "settings.agentMcpSetupCodexTitle",
            "settings.agentMcpSetupCodexAccess",
            "settings.agentMcpSetupCodexEnable",
            "settings.agentMcpSetupCodexVerify",
            "settings.agentMcpSetupClaudeTitle",
            "settings.agentMcpSetupClaudeDescription",
            "settings.agentMcpSetupCursorTitle",
            "settings.agentMcpSetupCursorDescription",
            "settings.agentMcpSetupAvailability",
            "settings.close",
            "common.close",
            "menu.copy",
            "assistant.copyMessageCopied",
            "dialogs.agentMcp.enableTitle",
            "dialogs.agentMcp.enableMessage",
            "dialogs.agentMcp.disableTitle",
            "dialogs.agentMcp.disableMessage",
            "dialogs.agentMcp.configDetail",
            "dialogs.agentMcp.enableAllow",
            "dialogs.agentMcp.disableAllow",
            "dialogs.agentMcp.cancel",
            "dialogs.agentMcp.openInstall",
            "dialogs.agentMcp.codexMissingTitle",
            "dialogs.agentMcp.codexMissingMessage",
            "dialogs.agentMcp.codexMissingDetail",
        ];
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            for key in keys {
                let value = strings.text(key);
                assert!(
                    value != key && !value.trim().is_empty(),
                    "{code} missing key {key}"
                );
            }
        }
    }

    struct GuideHost {
        window_id: u64,
    }

    impl Render for GuideHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            div()
                .size_full()
                .child(guide(self.window_id, theme, None, cx))
        }
    }

    #[gpui::test]
    fn guide_copy_button_copies_snippet_with_zero_reflow_and_stable_focus_bounds(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            runtime::install_with(None, false, Vec::new(), cx);
            let assistant = cx.global_mut::<Assistant>();
            assistant.guide.server = "evb_viewer".into();
            assistant.guide.url = "http://127.0.0.1:38671".into();
            assistant.guide.snippets = vec![
                (
                    "codex",
                    "codex mcp add evb_viewer --url http://127.0.0.1:38671".into(),
                ),
                (
                    "claude",
                    "claude mcp add evb_viewer http://127.0.0.1:38671".into(),
                ),
                ("cursor", "{\"mcpServers\":{}}".into()),
            ];
            assistant.pending = Some(runtime::Pending::Enable);
        });
        let handle = cx.open_window(size(px(WIDTH), px(1200.)), |window, _| GuideHost {
            window_id: window.window_handle().window_id().as_u64(),
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Render in light mode and measure copy button and confirmation buttons.
        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        });
        let copy_before = cx.debug_bounds("mcp-guide-copy-codex").unwrap();
        let allow_before = cx.debug_bounds("mcp-guide-allow").unwrap();
        let cancel_before = cx.debug_bounds("mcp-guide-cancel").unwrap();

        // Clicking Copy copies the Codex snippet and flips to Copied with zero reflow.
        cx.simulate_click(copy_before.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let copy_after = cx.debug_bounds("mcp-guide-copy-codex").unwrap();
        assert!(
            (f32::from(copy_before.origin.x) - f32::from(copy_after.origin.x)).abs() <= 0.5
                && (f32::from(copy_before.origin.y) - f32::from(copy_after.origin.y)).abs() <= 0.5
                && (f32::from(copy_before.size.width) - f32::from(copy_after.size.width)).abs()
                    <= 0.5
                && (f32::from(copy_before.size.height) - f32::from(copy_after.size.height)).abs()
                    <= 0.5,
            "copy toggle shifted button bounds: before={copy_before:?} after={copy_after:?}"
        );
        cx.update(|_, cx| {
            assert_eq!(cx.global::<Assistant>().guide.copied, Some("codex"));
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some("codex mcp add evb_viewer --url http://127.0.0.1:38671".into())
            );
        });

        // Focusing Allow keeps confirmation button bounds stable (zero shift).
        cx.update(|window, cx| {
            if let Some(allow) = cx.global::<Assistant>().guide.allow.clone() {
                window.focus(&allow, cx);
            }
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let allow_after = cx.debug_bounds("mcp-guide-allow").unwrap();
        let cancel_after = cx.debug_bounds("mcp-guide-cancel").unwrap();
        assert!(
            (f32::from(allow_before.size.width) - f32::from(allow_after.size.width)).abs() <= 0.5
                && (f32::from(allow_before.size.height) - f32::from(allow_after.size.height)).abs()
                    <= 0.5
                && (f32::from(cancel_before.origin.x) - f32::from(cancel_after.origin.x)).abs()
                    <= 0.5,
            "focusing confirmation button shifted bounds: allow={allow_before:?}->{allow_after:?} cancel={cancel_before:?}->{cancel_after:?}"
        );

        // Dark mode renders cleanly with identical copy button geometry.
        cx.update(|_, cx| Settings::set_preference(PreferenceEdit::Dark(true), cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let copy_dark = cx.debug_bounds("mcp-guide-copy-codex").unwrap();
        assert_eq!(copy_dark, copy_after);
    }
}
