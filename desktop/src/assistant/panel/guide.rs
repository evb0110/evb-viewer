//! External MCP setup guide and pending confirmation view.
use super::{ClosePanel, PanelNext, PanelPrevious, WIDTH, button, secret_control, text};
use crate::{
    assistant::{
        codex_registration::State as Registration,
        runtime::{self, Assistant},
    },
    shell::theme::{KeyboardControl, Theme},
    viewport::Viewer,
};
use gpui::{
    AnyElement, App, ClickEvent, Entity, KeyDownEvent, Role as A11y, SharedString, Window, div,
    prelude::*, px,
};

/// Returns focus to the document, as closing a dialog does.
fn refocus(viewer: &Option<Entity<Viewer>>, window: &mut Window, cx: &mut App) {
    if let Some(viewer) = viewer {
        let focus = viewer.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }
}

/// The External MCP setup guide, after Electron's "Connect External MCP":
/// the server and URL, a pending confirmation, the Codex registration state
/// and the Codex, Claude Code and Cursor setup with copy buttons.
pub(super) fn guide(
    window_id: u64,
    theme: Theme,
    viewer: Option<Entity<Viewer>>,
    cx: &App,
) -> AnyElement {
    let assistant = cx.global::<Assistant>();
    let g = &assistant.guide;
    let t = |key: &'static str| text(cx, key);
    let section = |title: String| {
        div()
            .pt_2()
            .text_sm()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(title)
    };
    let note = |body: String| {
        div()
            .text_xs()
            .text_color(theme.muted)
            .whitespace_normal()
            .child(body)
    };
    let mut body = div()
        .id("mcp-guide-body")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .child(note(t("settings.agentMcpSetupDescription")))
        .child(div().text_xs().child(format!(
            "{}: {}",
            t("settings.agentMcpServerName"),
            g.server
        )))
        .child(
            div()
                .text_xs()
                .child(format!("{}: {}", t("settings.agentMcpUrl"), g.url)),
        )
        .child(note(t("settings.agentMcpSetupAvailability")));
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
                .replace("{server}", &g.server)
                .replace("{url}", &g.url)
        };
        body = body.child(
            div()
                .id("mcp-guide-confirm")
                .role(A11y::AlertDialog)
                .aria_label(SharedString::from(t(title)))
                .mt_1()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(theme.primary)
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(t(title)),
                )
                .child(div().text_sm().whitespace_normal().child(t(message)))
                .child(note(detail))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .justify_end()
                        .child({
                            let label = t(allow);
                            let back = viewer.clone();
                            let act = move |window: &mut Window, cx: &mut App| {
                                runtime::answer(true, cx);
                                refocus(&back, window, cx);
                            };
                            let key_act = act.clone();
                            let mut allow = div()
                                .id("mcp-guide-allow")
                                .role(A11y::Button)
                                .aria_label(SharedString::from(label.clone()))
                                .px_2()
                                .rounded_md()
                                .cursor_pointer()
                                .text_color(theme.primary)
                                .hover(move |s| s.bg(theme.selected))
                                .keyboard_control(theme)
                                .child(label)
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
                                allow = allow.track_focus(focus);
                            }
                            allow
                        })
                        .child({
                            let back = viewer.clone();
                            button("mcp-guide-cancel", t(cancel), theme, move |window, cx| {
                                runtime::answer(false, cx);
                                refocus(&back, window, cx);
                            })
                        }),
                ),
        );
    }
    let status = match (&g.codex, &g.registration, g.busy) {
        (_, _, true) => t("settings.agentMcpStatusStarting"),
        (None, ..) => format!(
            "{} — {}",
            t("settings.agentMcpStatusCodexMissing"),
            t("settings.agentMcpInstallHint")
        ),
        (Some(_), Some(Registration::Configured), _) => t("settings.agentMcpStatusReady"),
        (Some(_), Some(Registration::Missing), _) => t("settings.agentMcpStatusMissing"),
        (Some(_), Some(Registration::Mismatched), _) => {
            format!(
                "{} — {}",
                t("settings.agentMcpStatusMismatched"),
                t("settings.agentMcpStatusMismatchedHint")
            )
        }
        (Some(_), None, _) => t("settings.agentMcpStatusStarting"),
    };
    let running = assistant.external.is_some();
    body = body
        .child(section(t("settings.agentMcpCodex")))
        .child(
            div()
                .id("mcp-guide-status")
                .role(A11y::Status)
                .aria_label(SharedString::from(status.clone()))
                .text_xs()
                .whitespace_normal()
                .child(status),
        )
        .when(!running, |d| {
            d.child(note(t("settings.agentMcpStatusServerStopped")))
        })
        .when_some(g.error.clone(), |d, error| {
            d.child(
                div()
                    .text_xs()
                    .text_color(theme.warning)
                    .whitespace_normal()
                    .child(format!("{}: {error}", t("settings.agentMcpStatusError"))),
            )
        })
        .when(
            matches!(g.registration, Some(Registration::Mismatched)) && running,
            |d| {
                d.child(button(
                    "mcp-guide-repair",
                    t("settings.agentMcpRepair"),
                    theme,
                    |_, cx| runtime::repair(cx),
                ))
            },
        );
    for (client, snippet) in &g.snippets {
        let (title, lines): (&'static str, &[&'static str]) = match *client {
            "codex" => (
                "settings.agentMcpSetupCodexTitle",
                &[
                    "settings.agentMcpSetupCodexAccess",
                    "settings.agentMcpSetupCodexEnable",
                ],
            ),
            "claude" => (
                "settings.agentMcpSetupClaudeTitle",
                &["settings.agentMcpSetupClaudeDescription"],
            ),
            _ => (
                "settings.agentMcpSetupCursorTitle",
                &["settings.agentMcpSetupCursorDescription"],
            ),
        };
        let copied = g.copied == Some(*client);
        let value = snippet.clone();
        let name: &'static str = client;
        body = body
            .child(section(t(title)))
            .children(lines.iter().map(|k| note(t(k))));
        body = body.child(
            div()
                .p_1()
                .rounded_md()
                .bg(theme.overlay)
                .text_xs()
                .font_family("monospace")
                .whitespace_normal()
                .child(snippet.clone()),
        );
        let label = if copied {
            t("assistant.copyMessageCopied")
        } else {
            format!("{} · {}", t("menu.copy"), t(title))
        };
        body = body.child(
            div().flex().justify_end().child(secret_control(
                (
                    "mcp-guide-copy",
                    g.snippets
                        .iter()
                        .position(|(c, _)| c == client)
                        .unwrap_or(0),
                ),
                label,
                theme,
                move |_, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(value.clone()));
                    cx.global_mut::<Assistant>().guide.copied = Some(name);
                    runtime::trace_guide(cx);
                    cx.refresh_windows();
                },
                if copied {
                    t("assistant.copyMessageCopied")
                } else {
                    t("menu.copy")
                },
            )),
        );
        if name == "codex" {
            body = body.child(note(t("settings.agentMcpSetupCodexVerify")));
        }
    }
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
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .id("mcp-guide-heading")
                        .role(A11y::Heading)
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(t("settings.agentMcpSetupTitle")),
                )
                .child(secret_control(
                    ("mcp-guide-close", 0),
                    t("common.close"),
                    theme,
                    move |_, cx| close_guide(window_id, cx),
                    "✕".into(),
                )),
        )
        .child(body)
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
