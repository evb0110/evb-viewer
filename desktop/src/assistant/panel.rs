//! The assistant panel beside a window's panes (section 12.1, panel row).
//! It shows the conversation of the selected provider instance for the tab
//! in front; it holds none itself, so closing it changes nothing. Every
//! control is a tab stop with a label and answers Enter and Space.
use super::{
    chat::{Role, Status},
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

fn ensure(window_id: u64, cx: &mut App) {
    if cx.global::<Assistant>().panels.contains_key(&window_id) {
        return;
    }
    let field = cx.new(Field::note);
    let panel = Panel {
        open: false,
        field,
        scroll: ScrollHandle::new(),
        buttons: (0..4).map(|_| cx.focus_handle().tab_stop(true)).collect(),
        strip: cx.focus_handle().tab_stop(true),
    };
    cx.global_mut::<Assistant>().panels.insert(window_id, panel);
}

fn set_open(window_id: u64, open: bool, window: &mut Window, cx: &mut App) {
    if open {
        runtime::load_instances(cx);
    }
    let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&window_id) else {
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
    tab: String,
    viewer: Entity<Viewer>,
}

fn key_of(target: &Target, cx: &App) -> Option<(super::chat::Key, Guard)> {
    let selected = cx.global::<Assistant>().selected.clone()?;
    let state = target.viewer.read(cx).agent_tab(cx);
    state.path.as_ref()?;
    let guard = Guard {
        tab_id: target.tab.clone(),
        instance: state.instance,
        revision: state.revision,
    };
    Some((
        runtime::conversation_key(&selected, &target.tab, state.instance),
        guard,
    ))
}

fn send(window_id: u64, target: &Target, window: &mut Window, cx: &mut App) {
    let Some((key, guard)) = key_of(target, cx) else {
        return;
    };
    let Some(field) = cx
        .global::<Assistant>()
        .panels
        .get(&window_id)
        .map(|p| p.field.clone())
    else {
        return;
    };
    let message = field.read(cx).text().trim().to_owned();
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
    if let Some(chats) = runtime::chats(cx) {
        chats.send(&key, &instance, window_id, guard, message, None);
    }
    runtime::trace(cx);
    field.update(cx, |field, cx| {
        field.clear(cx);
    });
    let _ = window;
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

/// The panel for the window being rendered, or a strip that opens it.
/// Nothing at all while the assistant is off.
pub fn mount(
    tab: Option<String>,
    viewer: Option<Entity<Viewer>>,
    window: &mut Window,
    cx: &mut Context<WorkspaceWindow>,
) -> Option<AnyElement> {
    if !runtime::enabled(cx) {
        return None;
    }
    let window_id = window.window_handle().window_id().as_u64();
    ensure(window_id, cx);
    let theme = Theme::new(cx.global::<Settings>().active.dark);
    let assistant = cx.global::<Assistant>();
    let panel = assistant.panels.get(&window_id)?;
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
                    move |window, cx| set_open(window_id, true, window, cx),
                ))
                .into_any_element(),
        );
    }
    let strings = cx.global::<Settings>().active.strings.clone();
    let target = tab.zip(viewer).map(|(tab, viewer)| Target { tab, viewer });
    let state = target.as_ref().map(|t| t.viewer.read(cx).agent_tab(cx));
    let has_document = state.as_ref().is_some_and(|s| s.path.is_some());
    let key = target.as_ref().and_then(|t| key_of(t, cx));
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
                let name = state
                    .as_ref()
                    .and_then(|s| s.file_name.clone())
                    .unwrap_or_default();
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

    let close_target = window_id;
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
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(text(cx, "assistant.title")),
        )
        .child(control(
            "assistant-close",
            text(cx, "assistant.close"),
            &buttons[3],
            theme,
            icon("ph:x", theme),
            move |window, cx| set_open(close_target, false, window, cx),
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
            move |_, cx| {
                if let Some(target) = new_target.as_ref() {
                    new_chat(target, cx);
                }
            },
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
            move |_, cx| {
                if let Some(target) = act_target.as_ref() {
                    stop(target, cx);
                }
            },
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
            move |window, cx| {
                if let Some(target) = act_target.as_ref() {
                    send(window_id, target, window, cx);
                }
            },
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
            if let Some(target) = send_target.as_ref() {
                send(window_id, target, window, cx);
            }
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
            .on_action(move |_: &ClosePanel, window, cx| set_open(window_id, false, window, cx))
            .on_action(|_: &PanelNext, window, cx| window.focus_next(cx))
            .on_action(|_: &PanelPrevious, window, cx| window.focus_prev(cx))
            // Reader and workspace shortcuts (Ctrl+W, Ctrl+Tab, Ctrl+S, Ctrl+Q…)
            // belong to the document view; the composer keeps text editing.
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if crate::shell::commands::Action::shortcut(event).is_none() {
                    return;
                }
                if let Some(target) = forward_target.as_ref() {
                    let focus = target.viewer.read(cx).focus_handle(cx);
                    window.focus(&focus, cx);
                    window.dispatch_keystroke(event.keystroke.clone(), cx);
                    cx.stop_propagation();
                }
            })
            .child(header)
            .child(tools)
            .children(secret_rows)
            .child(messages)
            .child(composer)
            .into_any_element(),
    )
}
