//! The assistant panel beside a window's panes (section 12.1, panel row).
//! It shows the conversation of the selected provider instance for the tab
//! in front; it holds none itself, so closing it changes nothing. Every
//! control is a tab stop with a label and answers Enter and Space.
use super::{
    chat::{DocumentTab, Key, Role, Status},
    codex_registration::State as Registration,
    runtime::{self, Assistant, Panel},
    secrets::Secret,
    workspace::Guard,
};
use crate::{
    field::Field,
    shell::{icons, settings::Settings, theme::Theme},
    viewport::Viewer,
    workspace::window::WorkspaceWindow,
};
use gpui::{
    AnyElement, App, AppContext, ClickEvent, Context, Entity, FocusHandle, Focusable, KeyBinding,
    KeyDownEvent, Role as A11y, ScrollHandle, SharedString, Window, actions, div, prelude::*, px,
    svg,
};

actions!(
    assistant,
    [SendMessage, ClosePanel, PanelNext, PanelPrevious]
);

const WIDTH: f32 = 384.0;

pub fn bind(cx: &mut App) {
    cx.bind_keys([
        // The composer sends on Enter, as Electron's does; Shift+Enter breaks the line.
        KeyBinding::new("enter", SendMessage, Some("AssistantComposer > TextField")),
        KeyBinding::new(
            "shift-enter",
            crate::field::Newline,
            Some("AssistantComposer > TextField"),
        ),
        KeyBinding::new("escape", ClosePanel, Some("AssistantPanel")),
        KeyBinding::new("tab", PanelNext, Some("AssistantPanel")),
        KeyBinding::new("shift-tab", PanelPrevious, Some("AssistantPanel")),
    ]);
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

fn ensure(owner: &DocumentTab, cx: &mut App) {
    if cx.global::<Assistant>().panels.contains_key(owner) {
        return;
    }
    // Panel border, two 8px insets and the text field’s own 6px padding.
    let field = cx.new(|cx| Field::composer(WIDTH - 1. - 16. - 12., cx));
    let panel = Panel {
        open: false,
        field,
        scroll: ScrollHandle::new(),
        buttons: (0..4).map(|_| cx.focus_handle().tab_stop(true)).collect(),
        strip: cx.focus_handle().tab_stop(true),
    };
    cx.global_mut::<Assistant>()
        .panels
        .insert(owner.clone(), panel);
}

fn set_open(owner: &DocumentTab, open: bool, window: &mut Window, cx: &mut App) {
    if open {
        runtime::load_instances(cx);
    }
    let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) else {
        return;
    };
    panel.open = open;
    let (field, strip) = (panel.field.clone(), panel.strip.clone());
    let focus = if open {
        field.read(cx).focus_handle(cx)
    } else {
        strip
    };
    window.focus(&focus, cx);
    cx.refresh_windows();
}

struct Target {
    owner: DocumentTab,
    viewer: Entity<Viewer>,
}

fn key_of(target: &Target, cx: &App) -> Option<(Key, Guard)> {
    let selected = cx.global::<Assistant>().selected.clone()?;
    let state = target.viewer.read(cx).agent_tab(cx);
    state.path.as_ref()?;
    // An input from an earlier frame must never go to a replacement document.
    if state.instance != target.owner.document {
        return None;
    }
    let guard = Guard {
        tab_id: target.owner.tab.clone(),
        instance: state.instance,
        revision: state.revision,
    };
    Some((
        Key {
            instance: selected,
            owner: target.owner.clone(),
        },
        guard,
    ))
}

fn send(target: &Target, window: &mut Window, cx: &mut App) {
    let Some((key, guard)) = key_of(target, cx) else {
        return;
    };
    let Some(field) = cx
        .global::<Assistant>()
        .panels
        .get(&target.owner)
        .filter(|p| p.open)
        .map(|p| p.field.clone())
    else {
        return;
    };
    let Some(message) = field.read(cx).entry().map(|text| text.trim().to_owned()) else {
        return;
    };
    if message.is_empty() {
        return;
    }
    let Some(instance) = cx
        .global::<Assistant>()
        .instances
        .as_ref()
        .and_then(|all| all.iter().find(|i| i.id == key.instance).cloned())
    else {
        return;
    };
    let busy = cx
        .global::<Assistant>()
        .chats
        .as_ref()
        .and_then(|c| c.get(&key))
        .is_some_and(|c| c.busy());
    if busy {
        return;
    }
    let Some(chats) = runtime::chats(cx) else {
        return;
    };
    chats.send(
        &key,
        &instance,
        window.window_handle().window_id().as_u64(),
        guard,
        message,
        None,
    );
    runtime::trace(cx);
    field.update(cx, |field, cx| field.clear_text(cx));
    cx.refresh_windows();
}

fn stop(target: &Target, cx: &mut App) {
    if let Some((key, _)) = key_of(target, cx)
        && let Some(chats) = cx.global_mut::<Assistant>().chats.as_mut()
    {
        chats.stop(&key);
    }
    runtime::trace(cx);
    cx.refresh_windows();
}

fn new_chat(target: &Target, cx: &mut App) {
    if let Some((key, _)) = key_of(target, cx)
        && let Some(chats) = cx.global_mut::<Assistant>().chats.as_mut()
    {
        chats.discard(&key);
    }
    runtime::trace(cx);
    cx.refresh_windows();
}

fn next_instance(cx: &mut App) {
    runtime::load_instances(cx);
    let assistant = cx.global_mut::<Assistant>();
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
    let at = assistant
        .selected
        .as_ref()
        .and_then(|s| enabled.iter().position(|id| *id == s))
        .map_or(0, |i| (i + 1) % enabled.len());
    assistant.selected = Some(enabled[at].clone());
    runtime::refresh_secrets(cx);
    cx.refresh_windows();
}

/// A labelled control: a tab stop that runs `act` on click, Enter or Space.
fn control(
    id: &'static str,
    label: String,
    focus: &FocusHandle,
    theme: Theme,
    body: AnyElement,
    act: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let key_act = act.clone();
    div()
        .id(id)
        .role(A11y::Button)
        .aria_label(SharedString::from(label))
        .track_focus(focus)
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .text_color(theme.primary)
        .hover(move |s| s.bg(theme.selected))
        .focus(move |s| s.border_1().border_color(theme.primary))
        .child(body)
        .on_click(move |_: &ClickEvent, window, cx| act(window, cx))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                && !event.keystroke.modifiers.modified()
            {
                key_act(window, cx);
                cx.stop_propagation();
            }
        })
        .into_any_element()
}

fn icon(name: &str, theme: Theme) -> AnyElement {
    match icons::svg(name) {
        Some(data) => svg()
            .data(data)
            .size(px(18.))
            .text_color(theme.primary)
            .into_any_element(),
        None => div().into_any_element(),
    }
}

/// One secret field of the selected instance. A value comes from the
/// clipboard and goes straight to the credential service: it is never shown
/// or placed in a text field.
fn secret_row(index: usize, name: &str, secret: &Secret, theme: Theme, cx: &App) -> AnyElement {
    let state = match secret {
        Secret::Value(_) => "✓".to_owned(),
        Secret::Unavailable(_) => text(cx, "dialogs.agentAssistant.secureStorageUnavailable"),
        _ => text(cx, "assistant.stateMissing"),
    };
    let (paste_name, remove_name) = (name.to_owned(), name.to_owned());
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
                    let _ = runtime::store_secret(&paste_name, &value, cx);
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
                let _ = runtime::revoke_secret(&remove_name, cx);
                cx.refresh_windows();
            },
            "✕".into(),
        ))
        .into_any_element()
}

fn secret_control(
    id: (&'static str, usize),
    label: String,
    theme: Theme,
    act: impl Fn(&mut Window, &mut App) + Clone + 'static,
    body: String,
) -> AnyElement {
    let key_act = act.clone();
    div()
        .id(id)
        .role(A11y::Button)
        .aria_label(SharedString::from(label))
        .tab_index(0)
        .px_1()
        .rounded_md()
        .cursor_pointer()
        .text_color(theme.primary)
        .hover(move |s| s.bg(theme.selected))
        .focus(move |s| s.border_1().border_color(theme.primary))
        .child(body)
        .on_click(move |_: &ClickEvent, window, cx| act(window, cx))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                && !event.keystroke.modifiers.modified()
            {
                key_act(window, cx);
                cx.stop_propagation();
            }
        })
        .into_any_element()
}

/// Opens the External MCP setup guide beside this window's panes.
pub fn open_guide(window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id().as_u64();
    cx.global_mut::<Assistant>().guides.insert(id);
    runtime::refresh_guide(cx);
    cx.refresh_windows();
}

fn button(
    id: &'static str,
    label: String,
    theme: Theme,
    act: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    secret_control((id, 0), label.clone(), theme, act, label)
}

/// The External MCP setup guide, after Electron's "Connect External MCP":
/// the server and URL, a pending confirmation, the Codex registration state
/// and the Codex, Claude Code and Cursor setup with copy buttons.
/// Returns focus to the document, as closing a dialog does.
fn refocus(viewer: &Option<Entity<Viewer>>, window: &mut Window, cx: &mut App) {
    if let Some(viewer) = viewer {
        let focus = viewer.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }
}

fn guide(window_id: u64, theme: Theme, viewer: Option<Entity<Viewer>>, cx: &App) -> AnyElement {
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
                                .focus(move |s| s.border_1().border_color(theme.primary))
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
                label.clone(),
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
        // As in the assistant panel, document shortcuts go to the document view.
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if crate::shell::commands::Action::shortcut(event).is_some() && viewer.is_some() {
                refocus(&viewer, window, cx);
                window.dispatch_keystroke(event.keystroke.clone(), cx);
                cx.stop_propagation();
            }
        })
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

/// The panel for the window being rendered, or a strip that opens it.
/// Nothing at all while the assistant is off.
pub fn mount(
    tab: Option<String>,
    viewer: Option<Entity<Viewer>>,
    window: &mut Window,
    cx: &mut Context<WorkspaceWindow>,
) -> Option<AnyElement> {
    let window_id = window.window_handle().window_id().as_u64();
    if cx.global::<Assistant>().guides.contains(&window_id) {
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        return Some(guide(window_id, theme, viewer, cx));
    }
    if !runtime::enabled(cx) {
        return None;
    }
    let (tab, viewer) = tab.zip(viewer)?;
    let owner = DocumentTab::of(tab, viewer.read(cx), cx);
    ensure(&owner, cx);
    let theme = Theme::new(cx.global::<Settings>().active.dark);
    let assistant = cx.global::<Assistant>();
    let panel = assistant.panels.get(&owner)?;
    if !panel.open {
        let strip = panel.strip.clone();
        return Some(
            div()
                .flex_none()
                .w(px(36.))
                .h_full()
                .border_l_1()
                .border_color(theme.border)
                .bg(theme.chrome)
                .flex()
                .flex_col()
                .items_center()
                .pt_2()
                .child(control(
                    "assistant-open",
                    text(cx, "assistant.open"),
                    &strip,
                    theme,
                    icon("ph:chat-circle-dots", theme),
                    move |window, cx| set_open(&owner, true, window, cx),
                ))
                .into_any_element(),
        );
    }
    let strings = cx.global::<Settings>().active.strings.clone();
    let target = Target {
        owner: owner.clone(),
        viewer,
    };
    let state = target.viewer.read(cx).agent_tab(cx);
    let has_document = state.path.is_some();
    let key = key_of(&target, cx);
    let assistant = cx.global::<Assistant>();
    let conversation = key
        .as_ref()
        .and_then(|(key, _)| assistant.chats.as_ref().and_then(|c| c.get(key)));
    let instance_name = assistant
        .selected
        .as_ref()
        .and_then(|id| assistant.instances.as_ref()?.iter().find(|i| &i.id == id))
        .map(|i| i.display_name.clone());
    let busy = conversation.is_some_and(|c| c.busy());
    let secret_rows: Vec<AnyElement> = assistant
        .secrets
        .iter()
        .enumerate()
        .map(|(index, (name, secret))| secret_row(index, name, secret, theme, cx))
        .collect();
    let buttons = panel.buttons.clone();
    let field = panel.field.clone();
    let scroll = panel.scroll.clone();
    let target = std::rc::Rc::new(target);
    let forward_target = target.clone();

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
        .track_scroll(&scroll);
    match conversation.filter(|c| !c.messages.is_empty()) {
        None => {
            let (title, body) = if has_document {
                let name = state.file_name.clone().unwrap_or_default();
                (
                    text(cx, "assistant.emptyDocumentTitle"),
                    strings
                        .text("assistant.emptyDocumentDescriptionNamed")
                        .replace("{name}", &name),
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
                    .map_or_else(|| message.text.clone(), |n| n.render(&strings));
                let spoken = if who.is_empty() {
                    body.clone()
                } else {
                    format!("{who}: {body}")
                };
                messages = messages.child(
                    div()
                        .id(("assistant-message", index))
                        .role(A11y::ListItem)
                        .aria_label(SharedString::from(spoken))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .when(!who.is_empty(), |d| {
                            d.child(div().text_xs().text_color(theme.muted).child(who))
                        })
                        .child(
                            div()
                                .text_sm()
                                .text_color(color)
                                .whitespace_normal()
                                .child(body),
                        ),
                );
            }
        }
    }
    if let Some(conversation) = conversation.filter(|c| c.busy()) {
        let mut working = text(cx, "assistant.working");
        if let Some(tool) = &conversation.tool {
            working = format!("{working} · {tool}");
        }
        if matches!(conversation.status, Status::Stopping) {
            working = text(cx, "assistant.interrupted");
        }
        messages = messages.child(
            div()
                .id("assistant-status")
                .role(A11y::Status)
                .aria_label(SharedString::from(working.clone()))
                .text_xs()
                .text_color(theme.muted)
                .child(working),
        );
    }

    let close_target = owner.clone();
    let heading = state
        .file_name
        .filter(|_| has_document)
        .unwrap_or_else(|| text(cx, "assistant.title"));
    let header = div()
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
        .child(control(
            "assistant-close",
            text(cx, "assistant.close"),
            &buttons[3],
            theme,
            icon("ph:x", theme),
            move |window, cx| set_open(&close_target, false, window, cx),
        ));
    let provider_label = format!(
        "{}: {}",
        text(cx, "assistant.provider"),
        instance_name
            .clone()
            .unwrap_or_else(|| text(cx, "assistant.instanceMissing"))
    );
    let new_target = target.clone();
    let tools = div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2()
        .py_1()
        .child(control(
            "assistant-provider",
            provider_label.clone(),
            &buttons[0],
            theme,
            div()
                .text_xs()
                .child(instance_name.unwrap_or_default())
                .into_any_element(),
            |_, cx| next_instance(cx),
        ))
        .child(control(
            "assistant-new-chat",
            text(cx, "assistant.newChat"),
            &buttons[1],
            theme,
            icon("ph:plus", theme),
            move |_, cx| new_chat(&new_target, cx),
        ));
    let act_target = target.clone();
    let action = if busy {
        control(
            "assistant-stop",
            text(cx, "assistant.stop"),
            &buttons[2],
            theme,
            div()
                .text_sm()
                .child(text(cx, "assistant.stop"))
                .into_any_element(),
            move |_, cx| stop(&act_target, cx),
        )
    } else {
        control(
            "assistant-send",
            text(cx, "assistant.send"),
            &buttons[2],
            theme,
            div()
                .text_sm()
                .child(text(cx, "assistant.send"))
                .into_any_element(),
            move |window, cx| send(&act_target, window, cx),
        )
    };
    let placeholder = if has_document {
        text(cx, "assistant.documentPlaceholder")
    } else {
        text(cx, "assistant.workspacePlaceholder")
    };
    let send_target = target.clone();
    let composer = div()
        .id("assistant-composer")
        .key_context("AssistantComposer")
        .aria_label(SharedString::from(placeholder))
        .border_t_1()
        .border_color(theme.border)
        .p_2()
        .flex()
        .flex_col()
        .gap_1()
        .when(has_document, |d| d.child(field.clone()))
        .child(div().flex().justify_end().child(action))
        .on_action(move |_: &SendMessage, window, cx| {
            send(&send_target, window, cx);
        });
    Some(
        div()
            .id("assistant-panel")
            .key_context("AssistantPanel")
            .role(A11y::Complementary)
            .aria_label(SharedString::from(text(cx, "assistant.title")))
            .flex_none()
            .w(px(WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(theme.border)
            .bg(theme.chrome)
            .text_color(theme.text)
            .on_action(move |_: &ClosePanel, window, cx| set_open(&owner, false, window, cx))
            .on_action(|_: &PanelNext, window, cx| window.focus_next(cx))
            .on_action(|_: &PanelPrevious, window, cx| window.focus_prev(cx))
            // Reader and workspace shortcuts (Ctrl+W, Ctrl+Tab, Ctrl+S, Ctrl+Q…)
            // belong to the document view; the composer keeps text editing.
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if crate::shell::commands::Action::shortcut(event).is_none() {
                    return;
                }
                let focus = forward_target.viewer.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
                window.dispatch_keystroke(event.keystroke.clone(), cx);
                cx.stop_propagation();
            })
            .child(header)
            .child(tools)
            .children(secret_rows)
            .child(messages)
            .child(composer)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::EntityInputHandler;

    #[gpui::test]
    fn unsent_text_belongs_to_one_view_of_one_document(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            runtime::install_with(None, false, Vec::new(), cx);
        });
        let (_, cx) = cx.add_window_view(|_, cx| Field::probe(cx));
        cx.update(|window, cx| {
            let owner = DocumentTab {
                tab: "a".into(),
                document: Some(17),
            };
            ensure(&owner, cx);
            set_open(&owner, true, window, cx);
            let field = cx.global::<Assistant>().panels[&owner].field.clone();
            field.update(cx, |field, cx| {
                field.replace_text_in_range(None, "private draft", window, cx);
            });
            for other in [
                DocumentTab {
                    tab: "linked view".into(),
                    ..owner.clone()
                },
                DocumentTab {
                    document: Some(18),
                    ..owner.clone()
                },
            ] {
                ensure(&other, cx);
                let panel = &cx.global::<Assistant>().panels[&other];
                assert!(!panel.open);
                assert_eq!(panel.field.read(cx).entry(), Some(""));
            }
            ensure(&owner, cx);
            let panel = &cx.global::<Assistant>().panels[&owner];
            assert!(panel.open);
            assert_eq!(panel.field.read(cx).entry(), Some("private draft"));
            assert!(cx.global::<Assistant>().chats.is_none());
        });
    }
}
