//! The assistant panel beside a window's panes (section 12.1, panel row).
//! It shows the conversation of the selected provider instance for the tab
//! in front; it holds none itself, so closing it changes nothing. Every
//! control is a tab stop with a label and answers Enter and Space.
mod composer;
mod guide;
mod header;
mod picker;
pub(crate) mod provider_icon;
#[cfg(test)]
mod tests;
mod timeline;
mod work;

pub use picker::PickerState;

use super::{
    attachments::Attachment,
    chat::{DocumentTab, Key},
    runtime::{self, Assistant, Panel},
    workspace::Guard,
};
use crate::{
    field::Field,
    shell::{
        settings::{ASSISTANT_WIDTH_MAX, ASSISTANT_WIDTH_MIN, PreferenceEdit, Settings},
        theme::{KeyboardControl, Theme},
    },
    viewport::Viewer,
};
use gpui::{
    AnyElement, App, AppContext, ClickEvent, Entity, Focusable, KeyBinding, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Role as A11y, ScrollHandle,
    SharedString, Window, actions, div, prelude::*, px,
};

actions!(
    assistant,
    [SendMessage, ClosePanel, PanelNext, PanelPrevious]
);

pub(super) const WIDTH: f32 = 384.0;

/// A pasted image and its thumbnail, decoded once.
pub struct Pasted {
    pub attachment: Attachment,
    pub(super) thumb: std::sync::Arc<gpui::Image>,
}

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

pub(super) fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

pub(super) fn ensure(owner: &DocumentTab, cx: &mut App) {
    if cx.global::<Assistant>().panels.contains_key(owner) {
        return;
    }
    let width = cx.global::<Settings>().active.assistant_width as f32;
    let field = cx.new(|cx| Field::composer(composer::composer_field_width(width), cx));
    let search_label = text(cx, "assistant.searchModels");
    let picker_search = cx.new(|cx| Field::inline_search("", search_label, cx));
    let popover = crate::ui::Popover::new(cx);
    let picker_state = picker::PickerState::new(cx);
    let panel = Panel {
        open: false,
        field,
        scroll: ScrollHandle::new(),
        buttons: (0..4).map(|_| cx.focus_handle().tab_stop(true)).collect(),
        images: Vec::new(),
        error: None,
        popover,
        picker_search,
        picker_state,
        expanded_image: None,
        dismissed_banner: None,
        instance: None,
        copied: None,
    };
    cx.global_mut::<Assistant>()
        .panels
        .insert(owner.clone(), panel);
}

pub fn is_open(tab: &str, viewer: &Viewer, cx: &App) -> bool {
    if !runtime::enabled(cx) {
        return false;
    }
    let owner = DocumentTab::of(tab.to_owned(), viewer, cx);
    cx.try_global::<Assistant>()
        .and_then(|assistant| assistant.panels.get(&owner))
        .is_some_and(|panel| panel.open)
}

pub(super) fn set_open(
    owner: &DocumentTab,
    viewer: Option<&Entity<Viewer>>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) {
    if open {
        runtime::load_instances(cx);
        #[cfg(not(test))]
        runtime::probe_enabled(cx);
    }
    let Some((field, popover)) = cx
        .global_mut::<Assistant>()
        .panels
        .get_mut(owner)
        .map(|panel| {
            panel.open = open;
            if !open {
                panel.expanded_image = None;
            }
            (panel.field.clone(), panel.popover.clone())
        })
    else {
        return;
    };
    if !open {
        popover.update(cx, |p, cx| p.close(false, window, cx));
    }
    let focus = if open {
        Some(field.read(cx).focus_handle(cx))
    } else {
        viewer.map(|viewer| viewer.read(cx).focus_handle(cx))
    };
    if let Some(focus) = focus {
        window.focus(&focus, cx);
    }
    cx.refresh_windows();
}

pub(super) struct Target {
    pub owner: DocumentTab,
    pub viewer: Entity<Viewer>,
}

fn key_of_state(
    owner: &DocumentTab,
    state: &crate::viewport::agent::AgentTab,
    cx: &App,
) -> Option<(Key, Guard)> {
    let selected = runtime::selected_for(owner, cx)?;
    state.path.as_ref()?;
    // An input from an earlier frame must never go to a replacement document.
    if state.instance != owner.document {
        return None;
    }
    let guard = Guard {
        tab_id: owner.tab.clone(),
        instance: state.instance,
        revision: state.revision.clone(),
    };
    Some((
        Key {
            instance: selected,
            owner: owner.clone(),
        },
        guard,
    ))
}

pub(super) fn key_of(target: &Target, cx: &App) -> Option<(Key, Guard)> {
    let state = target.viewer.read(cx).agent_tab(cx);
    key_of_state(&target.owner, &state, cx)
}

pub(super) fn selected_instance(
    owner: &DocumentTab,
    cx: &App,
) -> Option<super::providers::Instance> {
    let id = runtime::selected_for(owner, cx)?;
    cx.global::<Assistant>()
        .instances
        .as_ref()?
        .iter()
        .find(|i| i.id == id)
        .cloned()
}

/// Returns focus to the composer when the focused control goes away.
pub(super) fn focus_composer(owner: &DocumentTab, window: &mut Window, cx: &mut App) {
    if let Some(field) = cx
        .global::<Assistant>()
        .panels
        .get(owner)
        .map(|p| p.field.clone())
    {
        let focus = field.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }
}

/// A labelled control: a tab stop that runs `act` on click, Enter or Space.
#[cfg(test)]
pub(super) fn control(
    id: &'static str,
    label: String,
    focus: &gpui::FocusHandle,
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
        .keyboard_control(theme)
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

pub(super) fn secret_control(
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
        .keyboard_control(theme)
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

pub(super) fn button(
    id: &'static str,
    label: String,
    theme: Theme,
    act: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    secret_control((id, 0), label.clone(), theme, act, label)
}

/// Toggles the assistant panel for the active tab (Cmd/Ctrl+Shift+A, W32).
pub fn toggle(
    tab: Option<String>,
    viewer: Option<Entity<Viewer>>,
    window: &mut Window,
    cx: &mut App,
) {
    if !runtime::enabled(cx) {
        return;
    }
    let Some((tab, viewer)) = tab.zip(viewer) else {
        return;
    };
    let owner = DocumentTab::of(tab, viewer.read(cx), cx);
    ensure(&owner, cx);
    let open = cx
        .global::<Assistant>()
        .panels
        .get(&owner)
        .is_some_and(|panel| panel.open);
    set_open(&owner, Some(&viewer), !open, window, cx);
}

/// Opens the External MCP setup guide beside this window's panes.
pub fn open_guide(window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id().as_u64();
    cx.global_mut::<Assistant>().guides.insert(id);
    runtime::refresh_guide(cx);
    cx.refresh_windows();
}

/// The panel for the window being rendered when open, or `None` when closed or
/// disabled (matching Stable, where the toolbar button is the sole toggle).
pub fn mount(
    tab: Option<String>,
    viewer: Option<Entity<Viewer>>,
    window: &mut Window,
    cx: &mut App,
) -> Option<(AnyElement, gpui::Pixels)> {
    let window_id = window.window_handle().window_id().as_u64();
    if cx.global::<Assistant>().guides.contains(&window_id) {
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        return Some((guide::guide(window_id, theme, viewer, cx), px(WIDTH)));
    }
    let (tab, viewer) = tab.zip(viewer)?;
    let (owner, state) = {
        let v = viewer.read(cx);
        (DocumentTab::of(tab, v, cx), v.agent_tab(cx))
    };
    mount_with_state(owner, state, viewer, window, cx)
}

/// Mounts the assistant panel (or External MCP guide) from inside `Viewer::render`
/// using the already-borrowed `&Viewer`, avoiding any re-entrant `viewer.read(cx)`.
pub(crate) fn mount_for_viewer(
    tab: String,
    viewer_ref: &Viewer,
    viewer: Entity<Viewer>,
    window: &mut Window,
    cx: &mut App,
) -> Option<(AnyElement, gpui::Pixels)> {
    let window_id = window.window_handle().window_id().as_u64();
    if cx.global::<Assistant>().guides.contains(&window_id) {
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        return Some((guide::guide(window_id, theme, Some(viewer), cx), px(WIDTH)));
    }
    let owner = DocumentTab::of(tab, viewer_ref, cx);
    let state = viewer_ref.agent_tab(cx);
    mount_with_state(owner, state, viewer, window, cx)
}

fn mount_with_state(
    owner: DocumentTab,
    state: crate::viewport::agent::AgentTab,
    viewer: Entity<Viewer>,
    window: &mut Window,
    cx: &mut App,
) -> Option<(AnyElement, gpui::Pixels)> {
    if !runtime::enabled(cx) {
        return None;
    }
    ensure(&owner, cx);
    let theme = Theme::new(cx.global::<Settings>().active.dark);
    let assistant = cx.global::<Assistant>();
    let panel = assistant.panels.get(&owner)?;
    if !panel.open {
        return None;
    }
    let strings = cx.global::<Settings>().active.strings.clone();
    let target = Target {
        owner: owner.clone(),
        viewer,
    };
    let has_document = state.path.is_some();
    let key = key_of_state(&owner, &state, cx);
    let assistant = cx.global::<Assistant>();
    let conversation = key
        .as_ref()
        .and_then(|(key, _)| assistant.chats.as_ref().and_then(|c| c.get(key)));
    let instance_id = runtime::selected_for(&owner, cx).unwrap_or_default();
    let has_messages = conversation.is_some_and(|c| {
        !c.messages.is_empty() || !c.work_items.is_empty() || !c.queued().is_empty() || c.busy()
    });
    let conversation_status = conversation.map(|c| c.status.clone());
    let secret_rows: Vec<AnyElement> = assistant
        .secrets
        .get(&instance_id)
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, (name, secret))| {
            header::secret_row(&instance_id, index, name, secret, theme, cx)
        })
        .collect();
    let buttons = panel.buttons.clone();
    let field = panel.field.clone();
    let scroll = panel.scroll.clone();
    let panel_copied = panel.copied;
    let popover_entity = panel.popover.clone();
    let expanded_image = panel.expanded_image;
    let dismissed_banner = panel.dismissed_banner.clone();
    let pasted: Vec<(u64, String, std::sync::Arc<gpui::Image>)> = panel
        .images
        .iter()
        .map(|i| (i.attachment.id, i.attachment.name.clone(), i.thumb.clone()))
        .collect();
    let composer_error = panel.error.clone();
    let target = std::rc::Rc::new(target);

    let presets_disabled =
        !has_document || selected_instance(&owner, cx).is_none_or(|inst| !inst.enabled);
    let empty_presets = (has_document && !has_messages)
        .then(|| composer::render_presets(target.clone(), presets_disabled, theme, cx));

    let messages = timeline::render_timeline(
        &owner,
        Some(target.clone()),
        key.as_ref().map(|(k, _)| k),
        has_document,
        state.file_name.as_deref(),
        &scroll,
        panel_copied,
        empty_presets,
        &strings,
        theme,
        window,
        cx,
    );

    let heading = state
        .file_name
        .filter(|_| has_document)
        .unwrap_or_else(|| text(cx, "assistant.title"));
    let header_el = header::render_header(
        &owner,
        target.clone(),
        target.viewer.clone(),
        heading,
        has_document,
        buttons[1].clone(),
        buttons[3].clone(),
        theme,
        cx,
    );
    let banner_el = header::render_provider_banner(&owner, dismissed_banner.as_deref(), theme, cx);
    let lightbox_el = composer::render_lightbox(&owner, &pasted, expanded_image, theme, window, cx);

    let persisted_width = cx.global::<Settings>().active.assistant_width as f32;
    let drag_state = window.use_state(cx, |_, _| None::<(f32, f32, f32)>);
    let panel_width = drag_state
        .read(cx)
        .map(|(_, _, live)| live)
        .unwrap_or(persisted_width);
    composer::sync_composer_width(&field, panel_width, cx);
    let action_viewer = target.viewer.clone();
    let composer_el = composer::render_composer(
        &owner,
        target,
        has_document,
        has_messages,
        conversation_status.as_ref(),
        field,
        popover_entity,
        buttons[2].clone(),
        pasted,
        composer_error,
        theme,
        window,
        cx,
    );

    let drag_down = drag_state.clone();
    let drag_move = drag_state.clone();
    let drag_up = drag_state.clone();
    let sash = div()
        .id("assistant-resize-sash")
        .role(A11y::Splitter)
        .keyboard_control(theme)
        .aria_label(SharedString::from(text(cx, "assistant.title")))
        .flex_none()
        .w(px(4.0))
        .h_full()
        .bg(theme.border)
        .hover(move |s| s.bg(theme.primary.opacity(0.6)))
        .cursor_col_resize()
        .on_mouse_down(
            MouseButton::Left,
            move |event: &MouseDownEvent, window, cx| {
                window.prevent_default();
                let start_x = f32::from(event.position.x);
                drag_down.write(cx, Some((start_x, panel_width, panel_width)));
            },
        )
        .on_key_down(move |event: &KeyDownEvent, _, cx| {
            let step = if event.keystroke.modifiers.shift {
                32.0
            } else {
                16.0
            };
            let current = cx.global::<Settings>().active.assistant_width;
            let next = match event.keystroke.key.as_str() {
                // Left widens the right-docked panel; Right narrows it.
                "left" => Some((current + step).clamp(ASSISTANT_WIDTH_MIN, ASSISTANT_WIDTH_MAX)),
                "right" => Some((current - step).clamp(ASSISTANT_WIDTH_MIN, ASSISTANT_WIDTH_MAX)),
                "home" => Some(ASSISTANT_WIDTH_MIN),
                "end" => Some(ASSISTANT_WIDTH_MAX),
                _ => None,
            };
            if let Some(width) = next {
                Settings::set_preference(PreferenceEdit::AssistantWidth(width), cx);
                cx.stop_propagation();
            }
        });
    Some((
        div()
            .id("assistant-panel-host")
            .flex_none()
            .flex()
            .flex_row()
            .h_full()
            .on_mouse_move(move |event: &MouseMoveEvent, _, cx| {
                let Some((start_x, start_w, _)) = *drag_move.read(cx) else {
                    return;
                };
                if !event.dragging() {
                    if let Some((_, _, live)) = drag_move.read(cx).to_owned() {
                        drag_move.write(cx, None);
                        Settings::set_preference(
                            PreferenceEdit::AssistantWidth(f64::from(live)),
                            cx,
                        );
                    }
                    return;
                }
                let delta = start_x - f32::from(event.position.x);
                let live =
                    (start_w + delta).clamp(ASSISTANT_WIDTH_MIN as f32, ASSISTANT_WIDTH_MAX as f32);
                drag_move.write(cx, Some((start_x, start_w, live)));
            })
            .on_mouse_up(MouseButton::Left, move |_: &MouseUpEvent, _, cx| {
                if let Some((_, _, live)) = *drag_up.read(cx) {
                    drag_up.write(cx, None);
                    Settings::set_preference(PreferenceEdit::AssistantWidth(f64::from(live)), cx);
                }
            })
            .child(sash)
            .child(
                div()
                    .id("assistant-panel")
                    .key_context("AssistantPanel")
                    .role(A11y::Complementary)
                    .aria_label(SharedString::from(text(cx, "assistant.title")))
                    .flex_none()
                    .w(px(panel_width))
                    .h_full()
                    .min_h_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .bg(theme.chrome)
                    .text_color(theme.text)
                    .on_action(move |_: &ClosePanel, window, cx| {
                        let had_lightbox = cx
                            .global::<Assistant>()
                            .panels
                            .get(&owner)
                            .is_some_and(|p| p.expanded_image.is_some());
                        if had_lightbox {
                            composer::close_image_preview(&owner, cx);
                            return;
                        }
                        let had_popover = cx
                            .global::<Assistant>()
                            .panels
                            .get(&owner)
                            .is_some_and(|p| p.popover.read(cx).is_open());
                        if had_popover {
                            picker::close_picker(&owner, true, window, cx);
                            return;
                        }
                        set_open(&owner, Some(&action_viewer), false, window, cx)
                    })
                    .on_action(|_: &PanelNext, window, cx| window.focus_next(cx))
                    .on_action(|_: &PanelPrevious, window, cx| window.focus_prev(cx))
                    .child(header_el)
                    .when_some(banner_el, |el, banner| el.child(banner))
                    .children(secret_rows)
                    .child(messages)
                    .child(composer_el),
            )
            .when_some(lightbox_el, |el, overlay| el.child(overlay))
            .into_any_element(),
        px(panel_width + 4.0),
    ))
}
