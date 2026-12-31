//! The assistant panel beside a window's panes (section 12.1, panel row).
//! It shows the conversation of the selected provider instance for the tab
//! in front; it holds none itself, so closing it changes nothing. Every
//! control is a tab stop with a label and answers Enter and Space.
mod composer;
mod guide;
pub(crate) use guide::{OpenGuide, fallback_snippets, retire_guide};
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
use crate::ui::ControlStates as _;
use crate::{
    field::Field,
    shell::{
        settings::{
            ASSISTANT_WIDTH_DEFAULT, ASSISTANT_WIDTH_MAX, ASSISTANT_WIDTH_MIN, PreferenceEdit,
            Settings,
        },
        theme::{KeyboardControl, Theme},
    },
    ui,
    viewport::Viewer,
};
use gpui::{
    AnyElement, App, AppContext, Axis, ClickEvent, Entity, Focusable, KeyBinding, KeyDownEvent,
    Role as A11y, ScrollHandle, SharedString, Window, actions, div, prelude::*, px,
};

actions!(
    assistant,
    [SendMessage, ClosePanel, PanelNext, PanelPrevious]
);

pub(crate) fn sash_id(window: &Window) -> gpui::ElementId {
    (
        "assistant-resize-sash",
        window.window_handle().window_id().as_u64(),
    )
        .into()
}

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

/// How narrow and wide the panel can be in this window. The document keeps the same
/// least width beside it as beside the sidebar.
pub(crate) fn width_limits(window: &Window) -> std::ops::RangeInclusive<f32> {
    let (min, max) = (ASSISTANT_WIDTH_MIN as f32, ASSISTANT_WIDTH_MAX as f32);
    let room = f32::from(window.viewport_size().width)
        - crate::viewport::SIDEBAR_MIN_DOCUMENT_WIDTH
        - ui::Sash::GAP;
    min..=room.clamp(min, max)
}

pub(crate) fn has_open_guide(window_id: u64, cx: &App) -> bool {
    cx.try_global::<Assistant>()
        .is_some_and(|assistant| assistant.guides.contains_key(&window_id))
}

pub(super) fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

pub(super) fn ensure(owner: &DocumentTab, cx: &mut App) {
    if cx.global::<Assistant>().panels.contains_key(owner) {
        return;
    }
    let inherited_open = if owner.document.is_some() {
        cx.global_mut::<Assistant>()
            .panels
            .get_mut(&DocumentTab {
                tab: owner.tab.clone(),
                document: None,
            })
            .is_some_and(|panel| std::mem::take(&mut panel.open))
    } else {
        false
    };
    let width = cx.global::<Settings>().active.assistant_width as f32;
    let field = cx.new(|cx| Field::composer(composer::composer_field_width(width), cx));
    let watch_owner = owner.clone();
    let field_watch = cx.observe(&field, move |_, cx| {
        let changed = cx
            .global::<Assistant>()
            .panels
            .get(&watch_owner)
            .is_some_and(|p| {
                p.pending_send
                    .as_ref()
                    .and_then(|q| q.draft.as_ref())
                    .is_some_and(|s| composer::current_draft(p, cx) != *s)
            });
        if changed && let Some(p) = cx.global_mut::<Assistant>().panels.get_mut(&watch_owner) {
            p.pending_send = None;
            cx.refresh_windows();
        }
    });
    let picker_search = cx.new(|cx| Field::search("", cx).with_inline_style());
    let popover = crate::ui::Popover::new(cx);
    let picker_state = picker::PickerState::new(cx);
    let panel = Panel {
        open: inherited_open,
        field,
        scroll: ScrollHandle::new(),
        buttons: (0..5).map(|_| cx.focus_handle().tab_stop(true)).collect(),
        chooser_focus: std::collections::HashMap::new(),
        focus_chooser: false,
        _field_watch: field_watch,
        images: Vec::new(),
        error: None,
        popover,
        picker_search,
        picker_state,
        expanded_image: None,
        dismissed_banner: None,
        instance: None,
        choose_again: false,
        copied: None,
        pending_send: None,
        checking_requested: false,
        waiting_expanded: false,
        stashed_drafts: Vec::new(),
        timer_task: None,
        timer_rendered: false,
        timer_key: None,
    };
    cx.global_mut::<Assistant>()
        .panels
        .insert(owner.clone(), panel);
}

pub(crate) fn has_unsent(tab: &str, viewer: &Viewer, cx: &App) -> bool {
    cx.try_global::<Assistant>()
        .and_then(|a| a.panels.get(&DocumentTab::of(tab.to_owned(), viewer, cx)))
        .is_some_and(|p| {
            p.pending_send.is_some()
                || !p.images.is_empty()
                || !p.stashed_drafts.is_empty()
                || !composer::empty_message(p.field.read(cx))
        })
}

pub fn is_open(tab: &str, viewer: &Viewer, cx: &App) -> bool {
    if !runtime::enabled(cx) {
        return false;
    }
    let owner = DocumentTab::of(tab.to_owned(), viewer, cx);
    let Some(assistant) = cx.try_global::<Assistant>() else {
        return false;
    };
    if let Some(panel) = assistant.panels.get(&owner) {
        return panel.open;
    }
    owner.document.is_some()
        && assistant
            .panels
            .get(&DocumentTab {
                tab: owner.tab,
                document: None,
            })
            .is_some_and(|panel| panel.open)
}

/// Keeps the panel open for `tab` without moving keyboard focus, e.g. when
/// splitting a pane or opening a document into an empty tab while the panel is open.
pub fn inherit_open(tab: &str, viewer: &Viewer, cx: &mut App) {
    if !runtime::enabled(cx) {
        return;
    }
    let owner = DocumentTab::of(tab.to_owned(), viewer, cx);
    ensure(&owner, cx);
    // A move keeps the live panel, including any pending provider check.
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&owner)
        && !panel.open
    {
        panel.open = true;
        runtime::recheck_on_return(cx);
    }
}

pub(super) fn complete_pending_send(
    owner: DocumentTab,
    pending: runtime::PendingSend,
    cx: &mut App,
) {
    composer::complete_pending_send(owner, pending, cx);
}

pub(super) fn set_open(
    owner: &DocumentTab,
    viewer: Option<&Entity<Viewer>>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) {
    if open {
        runtime::recheck_on_return(cx);
    }
    let want_chooser_focus = open && header::chooser_candidates(owner, cx).1;
    let Some((field, popover)) = cx
        .global_mut::<Assistant>()
        .panels
        .get_mut(owner)
        .map(|panel| {
            panel.open = open;
            panel.focus_chooser = want_chooser_focus;
            if !open {
                panel.expanded_image = None;
                panel.pending_send = None;
                panel.checking_requested = false;
                panel.timer_task = None;
                panel.timer_rendered = false;
                panel.timer_key = None;
            }
            (panel.field.clone(), panel.popover.clone())
        })
    else {
        return;
    };
    if let Some(viewer) = viewer {
        cx.notify(viewer.entity_id());
    }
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
        content: state.content.clone(),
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

fn sign_in_needed(instance: &super::providers::Instance, cx: &App) -> Option<String> {
    let strings = &cx.global::<Settings>().active.strings;
    cx.global::<Assistant>().sign_in_needed(instance, strings)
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
        .text_color(theme.primary)
        .control_states(theme.raised, false)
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
        .debug_selector(move || format!("{}-{}", id.0, id.1))
        .role(A11y::Button)
        .aria_label(SharedString::from(label))
        .tab_index(0)
        .px_1()
        .rounded_md()
        .text_color(theme.primary)
        .control_states(theme.raised, false)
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

/// Opens the External MCP setup guide over the active pane.
pub fn open_guide(window: &mut Window, cx: &mut App) {
    show_guide(window, cx);
    runtime::refresh_guide(cx);
}

pub(super) fn show_guide(window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id().as_u64();
    let opener = window.focused(cx);
    let focus = cx.focus_handle();
    let guide = cx
        .global_mut::<Assistant>()
        .guides
        .entry(id)
        .or_insert(OpenGuide {
            focus,
            opener,
            choice: 0,
        });
    let focus = guide.focus.clone();
    window.focus(&focus, cx);
    cx.refresh_windows();
}

pub(crate) fn guide_dialog(window: &Window, cx: &App) -> Option<AnyElement> {
    guide::guide(window.window_handle().window_id().as_u64(), cx)
}

/// The panel for the window being rendered when open, or `None` when closed or
/// disabled (matching Stable, where the toolbar button is the sole toggle).
pub fn mount(
    tab: Option<String>,
    viewer: Option<Entity<Viewer>>,
    window: &mut Window,
    cx: &mut App,
) -> Option<(AnyElement, gpui::Pixels)> {
    let (tab, viewer) = tab.zip(viewer)?;
    let (owner, state) = {
        let v = viewer.read(cx);
        (DocumentTab::of(tab, v, cx), v.agent_tab(cx))
    };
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
    let (candidates, _) = header::chooser_candidates(&owner, cx);
    let (missing_ids, composer_focus) = match cx.global::<Assistant>().panels.get(&owner) {
        Some(p) if p.open => (
            candidates
                .iter()
                .filter(|i| !p.chooser_focus.contains_key(&i.id))
                .map(|i| i.id.clone())
                .collect::<Vec<_>>(),
            p.field.read(cx).focus_handle(cx),
        ),
        _ => return None,
    };
    let assistant = cx.global::<Assistant>();
    let first_found = candidates.first().is_some_and(|i| assistant.is_found(i));
    let empty = composer::empty_message(assistant.panels.get(&owner)?.field.read(cx));
    let extra: Vec<(String, gpui::FocusHandle)> = missing_ids
        .into_iter()
        .map(|id| (id, cx.focus_handle().tab_stop(true)))
        .collect();
    if let Some(handle) = cx
        .global_mut::<Assistant>()
        .panels
        .get_mut(&owner)
        .and_then(|p| {
            let live = |id: &str| candidates.iter().any(|i| i.id == id);
            let focused_gone = p
                .chooser_focus
                .iter()
                .any(|(id, fh)| !live(id) && fh.is_focused(window));
            p.chooser_focus.retain(|id, _| live(id));
            p.chooser_focus.extend(extra);
            // The wish waits for the check, but never takes the keyboard from a reader at work.
            p.focus_chooser &=
                composer_focus.is_focused(window) && (p.pending_send.is_some() || empty);
            let want = p.focus_chooser && first_found;
            p.focus_chooser &= !want;
            if focused_gone {
                Some(composer_focus)
            } else if want {
                candidates
                    .first()
                    .and_then(|i| p.chooser_focus.get(&i.id).cloned())
            } else {
                None
            }
        })
    {
        window.focus(&handle, cx);
    }
    let theme = Theme::new(cx.global::<Settings>().active.dark);
    let assistant = cx.global::<Assistant>();
    let panel = assistant.panels.get(&owner)?;
    let strings = cx.global::<Settings>().active.strings.clone();
    let target = Target {
        owner: owner.clone(),
        viewer: viewer.clone(),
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
    let conversation_key = key.as_ref().map(|(k, _)| k.clone());
    let conversation_status = conversation.map(|c| c.status.clone());
    let active_turn = conversation.and_then(|c| c.active_turn());
    let queued_items: Vec<(u64, String, usize)> = conversation
        .map(|c| {
            c.queued_entries()
                .into_iter()
                .map(|(submission_id, text, images)| (submission_id, text.to_owned(), images))
                .collect()
        })
        .unwrap_or_default();
    let waiting_expanded = panel.waiting_expanded && queued_items.len() > 1;
    let stashed_previews: Vec<(String, usize)> = panel
        .stashed_drafts
        .iter()
        .map(|d| (d.shown.clone(), d.images.len()))
        .collect();
    let secret_rows: Vec<AnyElement> = assistant
        .secrets
        .get(&instance_id)
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, (name, secret))| {
            header::secret_row(&owner, &instance_id, index, name, secret, theme, cx)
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
    let waiting_on_check = panel.pending_send.is_some();
    let target = std::rc::Rc::new(target);

    let presets_disabled =
        waiting_on_check || composer::provider_disabled_reason(&owner, has_document, cx).is_some();
    let presets = (has_document && !has_messages)
        .then(|| composer::render_presets(target.clone(), presets_disabled, theme, cx));

    let messages = timeline::render_timeline(
        &owner,
        Some(target.clone()),
        key.as_ref().map(|(k, _)| k),
        has_document,
        state.file_name.as_deref(),
        &scroll,
        panel_copied,
        presets,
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

    let persisted_width = viewer
        .read(cx)
        .panel_widths
        .assistant
        .map(f32::from)
        .unwrap_or_else(|| cx.global::<Settings>().active.assistant_width as f32);
    let id = sash_id(window);
    let limits = width_limits(window);
    let panel_width = ui::Sash::live_size(id.clone(), cx)
        .unwrap_or(persisted_width)
        .clamp(*limits.start(), *limits.end());
    composer::sync_composer_width(&field, panel_width, cx);
    let action_viewer = target.viewer.clone();
    let composer_el = composer::render_composer(
        &owner,
        target,
        conversation_key,
        active_turn,
        has_document,
        waiting_on_check,
        conversation_status.as_ref(),
        field,
        popover_entity,
        buttons[0].clone(),
        buttons[2].clone(),
        buttons[4].clone(),
        pasted,
        queued_items,
        waiting_expanded,
        stashed_previews,
        composer_error,
        banner_el,
        theme,
        window,
        cx,
    );

    let sash = ui::Sash::new(
        id,
        SharedString::from(text(cx, "assistant.title")),
        Axis::Horizontal,
        0.0,
        ui::SashPanel::After,
        [ui::SashAdjacent::Scrollbar, ui::SashAdjacent::Panel],
        panel_width,
        limits,
        ASSISTANT_WIDTH_DEFAULT as f32,
        move |next, change, _, cx| {
            if change == ui::SashChange::Finished {
                viewer.update(cx, |viewer, cx| {
                    viewer.panel_widths.assistant = Some(next.round() as u16);
                    cx.notify();
                });
                Settings::set_preference(
                    PreferenceEdit::AssistantWidth(f64::from(next.round())),
                    cx,
                );
            }
        },
    );
    Some((
        div()
            .id("assistant-panel-host")
            .flex_none()
            .flex()
            .flex_row()
            .h_full()
            .relative()
            .child(ui::Sash::placeholder(Axis::Horizontal))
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
                    .children(secret_rows)
                    .child(messages)
                    .child(composer_el),
            )
            .child(sash)
            .when_some(lightbox_el, |el, overlay| el.child(overlay))
            .into_any_element(),
        window.pixel_snap(px(panel_width)) + window.pixel_snap(px(ui::Sash::GAP)),
    ))
}
