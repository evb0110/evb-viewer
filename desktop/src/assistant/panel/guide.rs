//! External MCP setup guide and pending confirmation dialog.
use super::{button, text};
use crate::ui::ControlStates as _;
use crate::{
    assistant::{
        codex_registration::State as Registration,
        runtime::{self, Assistant},
    },
    shell::{
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{Dialog, DialogButton, tokens},
};
use gpui::{
    AnyElement, App, ClickEvent, FocusHandle, FontWeight, Hsla, KeyDownEvent, MouseButton,
    Role as A11y, SharedString, Window, div, prelude::*, px, relative, rgba, svg,
};
use gpui_component::scroll::ScrollableElement as _;

const COPY_BUTTON_WIDTH: f32 = 116.0;

pub(crate) struct OpenGuide {
    pub(super) focus: FocusHandle,
    pub(super) opener: Option<FocusHandle>,
    /// The button of the question that Enter presses. Each question starts at Cancel.
    pub(crate) choice: usize,
}

pub(crate) fn fallback_snippets(server: &str, url: &str) -> Vec<(&'static str, String)> {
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

fn guide_status(
    g: &runtime::Guide,
    running: bool,
    checking_icon: &'static str,
    warning_color: Hsla,
    theme: Theme,
    t: &impl Fn(&'static str) -> String,
) -> (&'static str, Hsla, String) {
    let checking = g.busy || g.checking > 0;
    match (&g.codex, &g.registration, checking) {
        (_, _, true) => (
            checking_icon,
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
        (Some(_), Some(Registration::Configured), false) => (
            "ph:check-circle",
            theme.success,
            t("settings.agentMcpStatusReady"),
        ),
        (Some(_), Some(Registration::Missing), false) => (
            "ph:warning-circle",
            warning_color,
            t("settings.agentMcpStatusMissing"),
        ),
        (Some(_), Some(Registration::Mismatched), false) => (
            "ph:warning-circle",
            warning_color,
            format!(
                "{} · {}",
                t("settings.agentMcpStatusMismatched"),
                t("settings.agentMcpStatusMismatchedHint")
            ),
        ),
        (Some(_), None, false) if !running => (
            "ph:info",
            theme.dimmed,
            t("settings.agentMcpStatusDisabled"),
        ),
        (Some(_), None, false) => (
            "ph:warning-circle",
            warning_color,
            t("settings.agentMcpStatusError"),
        ),
    }
}

pub(super) fn guide(window_id: u64, cx: &App) -> Option<AnyElement> {
    let assistant = cx.try_global::<Assistant>()?;
    let open = assistant.guides.get(&window_id)?;
    let active = &cx.global::<Settings>().active;
    let dark = active.dark;
    let scale = active.scale();
    let palette = crate::ui::contrast::palette(dark);
    let theme = Theme::new(dark);
    let mono = crate::ui::mono_font(cx);
    let warning_color: Hsla = rgba(palette.warning_ink).into();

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
                    .font_family(mono)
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

    let dismiss = move |window: &mut Window, cx: &mut App| close_guide(window_id, window, cx);
    let dialog = Dialog::new(&open.focus, t("settings.agentMcpSetupTitle"))
        .on_dismiss(t("common.close"), dismiss);

    if let Some((_, pending)) = assistant.pending.filter(|(asked, _)| *asked == window_id) {
        let (title, message, allow, cancel) = match pending {
            runtime::Pending::Enable | runtime::Pending::Repair => (
                "dialogs.agentMcp.enableTitle",
                "dialogs.agentMcp.enableMessage",
                "dialogs.agentMcp.enableAllow",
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
        return Some(
            Dialog::new(&open.focus, t(title))
                .description(t(message))
                .on_dismiss(t("common.close"), dismiss)
                .selected(Some(open.choice))
                .on_select(move |choice, _, cx| {
                    if let Some(open) = cx.global_mut::<Assistant>().guides.get_mut(&window_id) {
                        open.choice = choice;
                    }
                    cx.refresh_windows();
                })
                .button(DialogButton::secondary(t(cancel), move |window, cx| {
                    runtime::answer(false, cx);
                    close_guide(window_id, window, cx);
                }))
                .button(DialogButton::primary(t(allow), move |window, cx| {
                    runtime::answer(true, cx);
                    close_guide(window_id, window, cx);
                }))
                .child(note(detail))
                .into_any_element(),
        );
    }

    let mut body = div()
        .id("mcp-guide-body")
        .flex()
        .flex_col()
        .gap(px(tokens::SPACE_10XL * scale))
        .child(note(t("settings.agentMcpSetupDescription")))
        .child(details_card);

    let spin_checking = runtime::checking_indicator_shown(cx);
    let checking_icon = if spin_checking {
        "ph:circle-notch"
    } else {
        "ph:dots-three"
    };
    let running = assistant.external.is_some();
    let (status_icon, status_color, status) =
        guide_status(g, running, checking_icon, warning_color, theme, &t);
    let automatic_setup = div()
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
                    crate::ui::motion::icon(
                        status_icon,
                        px(tokens::ICON_SIZE_SM * scale),
                        status_color,
                    )
                    .mt(px(tokens::SPACE_3XS * scale)),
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
            matches!(g.registration, Some(Registration::Mismatched)) && running && !g.busy,
            |d| {
                d.child(div().flex().pt(px(tokens::SPACE_XS * scale)).child(button(
                    "mcp-guide-repair",
                    t("settings.agentMcpRepair"),
                    theme,
                    runtime::repair,
                )))
            },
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
            .control_states(theme.raised, false)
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
            .flex_none()
            .min_w_0()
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
                                    .font_family(mono)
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
                .items_center()
                .gap(px(tokens::SPACE_SM * scale))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .rounded(px(tokens::RADIUS_MD))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.elevated)
                        .child(
                            div()
                                .id(("mcp-guide-command", idx))
                                .w_full()
                                .min_w_0()
                                .p(px(tokens::SPACE_6XL * scale))
                                .font_family(mono)
                                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                .text_color(theme.text)
                                .whitespace_nowrap()
                                .child(snippet.clone())
                                .overflow_x_scrollbar(),
                        ),
                )
                .child(copy_btn),
        );

        body = body.child(section);
    }

    Some(
        dialog
            .button(DialogButton::secondary(t("settings.close"), dismiss))
            .selected(Some(0))
            .child(
                body.child(automatic_setup)
                    .child(note(t("settings.agentMcpSetupAvailability"))),
            )
            .into_any_element(),
    )
}

fn close_guide(window_id: u64, window: &mut Window, cx: &mut App) {
    let open = retire_guide(window_id, cx);
    if let Some(opener) = open.and_then(|open| open.opener) {
        window.focus(&opener, cx);
    }
    cx.refresh_windows();
}

/// Ends the guide of a dismissed dialog or a closed window, and with it the
/// question that this window asked.
pub(crate) fn retire_guide(window_id: u64, cx: &mut App) -> Option<OpenGuide> {
    let assistant = cx.global_mut::<Assistant>();
    let open = assistant.guides.remove(&window_id)?;
    if assistant
        .pending
        .is_some_and(|(asked, _)| asked == window_id)
    {
        runtime::answer(false, cx);
    }
    Some(open)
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
            "settings.agentMcpStatusDisabled",
            "settings.agentMcpStatusMissing",
            "settings.agentMcpStatusMismatched",
            "settings.agentMcpStatusMismatchedHint",
            "settings.agentMcpStatusCodexMissing",
            "settings.agentMcpStatusServerStopped",
            "settings.agentMcpStatusStarting",
            "settings.agentMcpStatusError",
            "settings.agentMcpTokenPrivate",
            "settings.agentMcpEntryLeft",
            "settings.agentMcpEntryKept",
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
            "dialogs.agentMcp.configDetail",
            "dialogs.agentMcp.enableAllow",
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
            div().size_full().children(guide(self.window_id, cx))
        }
    }

    /// Closing a window ends its guide, and the question only if it is this window's.
    #[gpui::test]
    fn a_closed_window_takes_its_guide_and_its_question(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            runtime::install_with(None, false, Vec::new(), cx);
        });
        let [plain, first, second] = [(); 3].map(|()| {
            cx.open_window(size(px(900.), px(800.)), |window, _| GuideHost {
                window_id: window.window_handle().window_id().as_u64(),
            })
        });
        for host in [first, second] {
            host.update(cx, |_, window, cx| super::super::show_guide(window, cx))
                .unwrap();
        }
        let asked = first.window_id().as_u64();
        cx.update(|cx| {
            cx.global_mut::<Assistant>()
                .ask(asked, runtime::Pending::Enable);
        });
        for (closed, guides, asks) in [(plain, 2, true), (second, 1, true), (first, 0, false)] {
            closed
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
            cx.run_until_parked();
            cx.read(|cx| {
                let assistant = cx.global::<Assistant>();
                assert_eq!(assistant.guides.len(), guides);
                assert_eq!(assistant.pending.is_some(), asks);
                assert!(!cx.global::<Settings>().active.agent_mcp);
            });
        }
    }

    /// The question opens by itself after a search for Codex, so Enter pressed for something else is
    /// no yes. Allow has to be selected first.
    #[gpui::test]
    fn enter_says_no_until_allow_is_selected(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(profile.path())));
            crate::ui::install(cx);
            // No CLI is found, and the port is a free one.
            let port = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let port = port.local_addr().unwrap().port().to_string();
            let env = vec![
                ("TERM".into(), "xterm".into()),
                ("PATH".into(), profile.path().into()),
                ("EVB_MCP_PORT".into(), port.into()),
            ];
            runtime::install_with(Some(profile.path().to_owned()), false, env, cx);
        });
        let handle = cx.open_window(size(px(900.), px(800.)), |window, _| GuideHost {
            window_id: window.window_handle().window_id().as_u64(),
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        let mut answer = |keys: &str| {
            cx.update(|window, cx| {
                window.activate_window();
                super::super::show_guide(window, cx);
                let id = window.window_handle().window_id().as_u64();
                cx.global_mut::<Assistant>()
                    .ask(id, runtime::Pending::Enable);
                window.draw(cx).clear(cx);
            });
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            assert!(cx.read(|cx| cx.global::<Assistant>().pending.is_none()));
            Settings::load(Some(profile.path())).active.agent_mcp
        };
        assert!(!answer("enter"));
        assert!(!answer("tab tab enter"));
        assert!(!answer("escape"));
        assert!(answer("tab enter"));
        cx.update(|_, cx| runtime::shutdown(cx));
    }

    #[gpui::test]
    fn guide_copy_button_copies_snippet_without_reflow(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            runtime::install_with(None, false, Vec::new(), cx);
            let assistant = cx.global_mut::<Assistant>();
            assistant.guide.codex = Some("/usr/bin/codex".into());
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
            runtime::sync_checking_delay(cx);
            assert!(
                !cx.global::<Assistant>().checking_delay.needs_sync(false),
                "disabled External MCP with Codex present must not spin checking_delay forever"
            );
            let theme = Theme::new(false);
            let id = |key: &'static str| key.to_owned();
            assert_eq!(
                guide_status(
                    &cx.global::<Assistant>().guide,
                    false,
                    "ph:dots-three",
                    theme.muted,
                    theme,
                    &id
                )
                .2,
                "settings.agentMcpStatusDisabled"
            );
            assert_eq!(
                guide_status(
                    &cx.global::<Assistant>().guide,
                    true,
                    "ph:dots-three",
                    theme.muted,
                    theme,
                    &id
                )
                .2,
                "settings.agentMcpStatusError"
            );
        });
        let handle = cx.open_window(size(px(900.), px(800.)), |window, _| GuideHost {
            window_id: window.window_handle().window_id().as_u64(),
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Open the guide and measure the copy button in light mode.
        cx.update(|window, cx| {
            window.activate_window();
            super::super::show_guide(window, cx);
            window.draw(cx).clear(cx);
        });
        let copy_before = cx.debug_bounds("mcp-guide-copy-codex").unwrap();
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

        // Dark mode renders cleanly with identical copy button geometry.
        cx.update(|_, cx| Settings::set_preference(PreferenceEdit::Dark(true), cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let copy_dark = cx.debug_bounds("mcp-guide-copy-codex").unwrap();
        assert_eq!(copy_dark, copy_after);
    }
}
