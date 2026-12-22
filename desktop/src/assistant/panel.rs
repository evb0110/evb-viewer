//! The assistant panel beside a window's panes (section 12.1, panel row).
//! It shows the conversation of the selected provider instance for the tab
//! in front; it holds none itself, so closing it changes nothing. Every
//! control is a tab stop with a label and answers Enter and Space.
use super::{
    attachments::{self, Attachment},
    chat::{DocumentTab, Key, Outgoing, Role, Status},
    codex_registration::State as Registration,
    models,
    runtime::{self, Assistant, Catalog, CopiedTarget, Panel},
    secrets::Secret,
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
    AnyElement, App, AppContext, ClickEvent, Entity, FocusHandle, Focusable, KeyBinding,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Role as A11y,
    ScrollHandle, SharedString, Window, actions, div, prelude::*, px,
};

actions!(
    assistant,
    [SendMessage, ClosePanel, PanelNext, PanelPrevious]
);

const WIDTH: f32 = 384.0;

/// A pasted image and its thumbnail, decoded once.
pub struct Pasted {
    pub attachment: Attachment,
    thumb: std::sync::Arc<gpui::Image>,
}

/// Electron's presets (`assistantPresets.ts`) and the MCP prompt carrying
/// each one's workflow: the captured `promptTexts` are byte-identical to
/// `resolveAssistantPresetInstructions` at the pin.
const PRESETS: [(&str, &str, &str); 3] = [
    (
        "add-bookmarks",
        "assistant.presetAddBookmarks",
        "evb_rebuild_verified_bookmarks",
    ),
    (
        "number-pages",
        "assistant.presetNumberPages",
        "evb_number_pages_from_printed_pages",
    ),
    (
        "check-ocr-readiness",
        "assistant.presetCheckOcr",
        "evb_check_document_prep",
    ),
];

fn workflow(prompt: &str) -> &'static str {
    super::mcp::contract()
        .prompt_texts
        .get(prompt)
        .and_then(|t| t.as_str())
        .unwrap_or_default()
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

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

/// Content width inside the composer field for a panel of `panel_width` px:
/// subtracts the panel border, two 8 px composer insets, and the field's own
/// 6 px horizontal padding.
fn composer_field_width(panel_width: f32) -> f32 {
    (panel_width - 1. - 16. - 12.).max(1.)
}

fn sync_composer_width(field: &Entity<Field>, panel_width: f32, cx: &mut App) {
    let width = composer_field_width(panel_width);
    field.update(cx, |field, _| field.set_composer_width(width));
}

fn busy_status_text(status: &Status, tool: Option<&str>, cx: &App) -> String {
    if matches!(status, Status::Stopping) {
        return text(cx, "assistant.stopping");
    }
    let mut working = text(cx, "assistant.working");
    if let Some(tool) = tool {
        working = format!("{working} · {tool}");
    }
    working
}

fn ensure(owner: &DocumentTab, cx: &mut App) {
    if cx.global::<Assistant>().panels.contains_key(owner) {
        return;
    }
    let width = cx.global::<Settings>().active.assistant_width as f32;
    let field = cx.new(|cx| Field::composer(composer_field_width(width), cx));
    let panel = Panel {
        open: false,
        field,
        scroll: ScrollHandle::new(),
        buttons: (0..4).map(|_| cx.focus_handle().tab_stop(true)).collect(),
        images: Vec::new(),
        error: None,
        picker: false,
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

fn set_open(
    owner: &DocumentTab,
    viewer: Option<&Entity<Viewer>>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) {
    if open {
        runtime::load_instances(cx);
    }
    let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) else {
        return;
    };
    panel.open = open;
    let field = panel.field.clone();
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

struct Target {
    owner: DocumentTab,
    viewer: Entity<Viewer>,
}

fn key_of(target: &Target, cx: &App) -> Option<(Key, Guard)> {
    let selected = runtime::selected_for(&target.owner, cx)?;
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

fn selected_instance(owner: &DocumentTab, cx: &App) -> Option<super::providers::Instance> {
    let id = runtime::selected_for(owner, cx)?;
    cx.global::<Assistant>()
        .instances
        .as_ref()?
        .iter()
        .find(|i| i.id == id)
        .cloned()
}

/// Sends `outgoing` for the tab's document; a refusal stays in the composer.
fn deliver(target: &Target, outgoing: Outgoing, window: &mut Window, cx: &mut App) -> bool {
    let Some((key, guard)) = key_of(target, cx) else {
        return false;
    };
    let Some(instance) = selected_instance(&target.owner, cx) else {
        return false;
    };
    let window_id = window.window_handle().window_id().as_u64();
    let Some(chats) = runtime::chats(cx) else {
        return false;
    };
    let result = chats.send(&key, &instance, window_id, guard, outgoing);
    let strings = cx.global::<Settings>().active.strings.clone();
    let sent = match result {
        Ok(()) => true,
        Err(refused) => {
            if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&target.owner) {
                panel.error = Some(refused.render(&strings));
            }
            false
        }
    };
    runtime::trace(cx);
    cx.refresh_windows();
    sent
}

/// The composer's draft and images. While a turn runs this steers it.
fn send(target: &Target, window: &mut Window, cx: &mut App) {
    let Some((field, images)) = cx
        .global::<Assistant>()
        .panels
        .get(&target.owner)
        .filter(|p| p.open)
        .map(|p| {
            (
                p.field.clone(),
                p.images
                    .iter()
                    .map(|i| i.attachment.clone())
                    .collect::<Vec<_>>(),
            )
        })
    else {
        return;
    };
    let message = field.read(cx).entry().unwrap_or_default().trim().to_owned();
    if message.is_empty() && images.is_empty() {
        return;
    }
    let Some(instance) = selected_instance(&target.owner, cx) else {
        return;
    };
    let outgoing = Outgoing {
        shown: message.clone(),
        text: message,
        images,
        settings: runtime::settings_for(&target.owner, &instance, cx),
    };
    if deliver(target, outgoing, window, cx) {
        field.update(cx, |field, cx| field.clear_text(cx));
        if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&target.owner) {
            panel.images.clear();
            panel.error = None;
        }
        runtime::trace(cx);
        cx.refresh_windows();
    }
}

/// A preset sends its label, which the transcript shows, with its workflow.
/// The composer keeps what is being typed.
fn send_preset(target: &Target, label: String, prompt: &str, window: &mut Window, cx: &mut App) {
    let Some(instance) = selected_instance(&target.owner, cx) else {
        return;
    };
    let outgoing = Outgoing {
        text: format!("{label}\n\n{}", workflow(prompt)),
        shown: label,
        images: Vec::new(),
        settings: runtime::settings_for(&target.owner, &instance, cx),
    };
    deliver(target, outgoing, window, cx);
}

static NEXT_IMAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Ctrl+V with an image on the clipboard attaches it; text pastes as before.
fn paste_image(owner: &DocumentTab, cx: &mut App) -> bool {
    let Some(item) = cx.read_from_clipboard() else {
        return false;
    };
    let pasted: Vec<gpui::Image> = item
        .entries()
        .iter()
        .filter_map(|e| match e {
            gpui::ClipboardEntry::Image(image) => Some(image.clone()),
            _ => None,
        })
        .collect();
    if pasted.is_empty() {
        return false;
    }
    let strings = cx.global::<Settings>().active.strings.clone();
    let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) else {
        return true;
    };
    panel.error = None;
    for image in pasted {
        let name = strings
            .text("assistant.imageAttachmentFallbackName")
            .replace("{count}", &(panel.images.len() + 1).to_string());
        let id = NEXT_IMAGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match attachments::admit(
            panel.images.len(),
            id,
            name,
            image.format.mime_type(),
            image.bytes.clone(),
        ) {
            Ok(attachment) => panel.images.push(Pasted {
                attachment,
                thumb: std::sync::Arc::new(image),
            }),
            Err(refused) => {
                let limit = refused == attachments::Refused::Limit;
                panel.error = Some(refused.render(&strings));
                if limit {
                    break;
                }
            }
        }
    }
    runtime::trace(cx);
    cx.refresh_windows();
    true
}

/// Returns focus to the composer when the focused control goes away.
fn focus_composer(owner: &DocumentTab, window: &mut Window, cx: &mut App) {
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

fn remove_image(owner: &DocumentTab, id: u64, window: &mut Window, cx: &mut App) {
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        panel.images.retain(|i| i.attachment.id != id);
        panel.error = None;
    }
    focus_composer(owner, window, cx);
    runtime::trace(cx);
    cx.refresh_windows();
}

fn toggle_picker(owner: &DocumentTab, cx: &mut App) {
    let open = {
        let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) else {
            return;
        };
        panel.picker = !panel.picker;
        panel.picker
    };
    if open && let Some(instance) = selected_instance(owner, cx) {
        runtime::probe(&instance, cx);
    }
    runtime::trace(cx);
    cx.refresh_windows();
}

fn choose(owner: &DocumentTab, cx: &mut App, change: impl FnOnce(&mut models::Choice)) {
    let Some(instance) = runtime::selected_for(owner, cx) else {
        return;
    };
    runtime::update_choice(owner, &instance, cx, change);
}

fn copy_transcript_text(owner: &DocumentTab, target: CopiedTarget, content: String, cx: &mut App) {
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(content));
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        panel.copied = Some(target);
    }
    cx.refresh_windows();
}

fn render_markdown(
    owner: &DocumentTab,
    message_index: usize,
    body: &str,
    copied: Option<CopiedTarget>,
    cx: &App,
) -> AnyElement {
    let copied_block = match copied {
        Some(CopiedTarget::Code(msg, block)) if msg == message_index => Some(block),
        _ => None,
    };
    let copy_owner = owner.clone();
    let on_copy: crate::ui::CodeCopyHandler = std::sync::Arc::new(move |block_key, code, cx| {
        copy_transcript_text(
            &copy_owner,
            CopiedTarget::Code(message_index, block_key),
            code,
            cx,
        );
    });
    let labels = crate::ui::MarkdownLabels {
        copy_code: text(cx, "assistant.copyCode").into(),
        copied_code: text(cx, "assistant.copyMessageCopied").into(),
    };
    crate::ui::markdown(
        ("assistant-markdown", message_index),
        body.to_owned(),
        labels,
        copied_block,
        Some(on_copy),
        cx,
    )
    .into_any_element()
}

/// The model, its efforts and its speed: only what the provider reports.
fn picker(owner: &DocumentTab, theme: Theme, cx: &App) -> AnyElement {
    let t = |key: &'static str| text(cx, key);
    let mut list = div()
        .id("assistant-model-picker")
        .role(A11y::Group)
        .aria_label(SharedString::from(t("assistant.model")))
        .flex()
        .flex_col()
        .gap_1()
        .p_1()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .text_xs();
    let Some(instance) = selected_instance(owner, cx) else {
        return list
            .child(t("assistant.instanceMissing"))
            .into_any_element();
    };
    let assistant = cx.global::<Assistant>();
    let catalog = runtime::catalog(&instance, cx);
    let choice = runtime::choice_for(owner, &instance.id, cx);
    let chosen = models::chosen(&catalog, &choice).cloned();
    match assistant.catalogs.get(&instance.id) {
        Some(Catalog::Checking) => {
            list = list.child(
                div()
                    .id("assistant-model-status")
                    .role(A11y::Status)
                    .text_color(theme.muted)
                    .child(t("assistant.statusChecking")),
            );
        }
        Some(Catalog::Failed(why)) => {
            list = list.child(
                div()
                    .text_color(theme.warning)
                    .whitespace_normal()
                    .child(format!("{} · {why}", t("assistant.statusUnavailable"))),
            );
        }
        _ if catalog.is_empty() => {
            list = list.child(
                div()
                    .text_color(theme.muted)
                    .child(t("assistant.noReportedModels")),
            );
        }
        _ => {}
    }
    let close = owner.clone();
    // Sort favorites first (W38) while keeping catalog order inside each group.
    let mut ordered: Vec<(usize, &models::Model, bool)> = catalog
        .iter()
        .enumerate()
        .map(|(i, m)| (i, m, runtime::is_favorite(&instance.id, &m.id, cx)))
        .collect();
    ordered.sort_by_key(|(i, _, fav)| (!*fav, *i));
    let any_favorites = ordered.iter().any(|(_, _, fav)| *fav);
    if any_favorites {
        list = list.child(
            div()
                .text_xs()
                .text_color(theme.muted)
                .px_1()
                .child(t("assistant.favorites")),
        );
    }
    for (render_idx, (_, model, is_fav)) in ordered.into_iter().enumerate() {
        let on = chosen.as_ref().is_some_and(|c| c.id == model.id);
        let id = model.id.clone();
        let owner = close.clone();
        let fav_instance = instance.id.clone();
        let fav_model = model.id.clone();
        let fav_label = format!(
            "{}: {}",
            t(if is_fav {
                "assistant.removeFavorite"
            } else {
                "assistant.addFavorite"
            }),
            model.label
        );
        list = list.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_1()
                .child(div().flex_1().min_w_0().child(option(
                    ("assistant-model", render_idx),
                    format!("{}: {}", t("assistant.model"), model.label),
                    on,
                    theme,
                    model.label.clone(),
                    move |window, cx| {
                        let id = id.clone();
                        choose(&owner, cx, |c| c.model = Some(id));
                        if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&owner) {
                            panel.picker = false;
                        }
                        focus_composer(&owner, window, cx);
                    },
                )))
                .child(secret_control(
                    ("assistant-model-favorite", render_idx),
                    fav_label,
                    theme,
                    move |_, cx| runtime::toggle_favorite(&fav_instance, &fav_model, cx),
                    if is_fav { "★".into() } else { "☆".into() },
                )),
        );
    }
    if let Some(model) = &chosen {
        let effort = models::resolve(&catalog, &choice).effort;
        if let Some(efforts) = model.efforts.as_ref().filter(|e| !e.is_empty()) {
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(t("assistant.reasoning"));
            for (index, level) in efforts.iter().enumerate() {
                let id = level.id.clone();
                let owner = close.clone();
                row = row.child(option(
                    ("assistant-effort", index),
                    format!("{}: {}", t("assistant.reasoning"), level.label),
                    effort.as_deref() == Some(level.id.as_str()),
                    theme,
                    level.label.clone(),
                    move |_, cx| {
                        let id = id.clone();
                        choose(&owner, cx, |c| c.effort = Some(id));
                    },
                ));
            }
            list = list.child(row);
        }
        if model
            .tiers
            .iter()
            .any(|t| matches!(t.as_str(), "priority" | "fast"))
        {
            let mut row = div()
                .flex()
                .items_center()
                .gap_1()
                .child(t("assistant.speed"));
            for (index, (fast, key)) in [
                (true, "assistant.speedFast"),
                (false, "assistant.speedStandard"),
            ]
            .into_iter()
            .enumerate()
            {
                let owner = close.clone();
                row = row.child(option(
                    ("assistant-speed", index),
                    format!("{}: {}", t("assistant.speedMode"), t(key)),
                    choice.fast == fast,
                    theme,
                    t(key),
                    move |_, cx| choose(&owner, cx, |c| c.fast = fast),
                ));
            }
            list = list.child(row);
        }
    }
    list.into_any_element()
}

/// One choice in the picker; the chosen one is marked.
fn option(
    id: (&'static str, usize),
    label: String,
    selected: bool,
    theme: Theme,
    body: String,
    act: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let key_act = act.clone();
    div()
        .id(id)
        .role(A11y::Button)
        .aria_label(SharedString::from(label))
        .aria_selected(selected)
        .tab_index(0)
        .px_1()
        .rounded_md()
        .cursor_pointer()
        .when(selected, |d| {
            d.bg(theme.selected).font_weight(gpui::FontWeight::SEMIBOLD)
        })
        .hover(move |s| s.bg(theme.selected))
        .keyboard_control(theme)
        .child(if selected {
            format!("✓ {body}")
        } else {
            body
        })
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

/// The model choice's summary: model · effort · Fast.
fn model_summary(owner: &DocumentTab, cx: &App) -> String {
    let Some(instance) = selected_instance(owner, cx) else {
        return text(cx, "assistant.effortDefault");
    };
    let catalog = runtime::catalog(&instance, cx);
    let choice = runtime::choice_for(owner, &instance.id, cx);
    let settings = models::resolve(&catalog, &choice);
    let chosen = models::chosen(&catalog, &choice);
    let mut parts = vec![chosen.map_or_else(
        || {
            choice
                .model
                .clone()
                .unwrap_or_else(|| text(cx, "assistant.effortDefault"))
        },
        |m| m.label.clone(),
    )];
    if let Some(effort) = &settings.effort {
        parts.push(
            chosen
                .and_then(|m| m.efforts.as_ref())
                .and_then(|e| e.iter().find(|l| &l.id == effort))
                .map_or_else(|| effort.clone(), |l| l.label.clone()),
        );
    }
    if settings.tier.is_some() {
        parts.push(text(cx, "assistant.speedFast"));
    }
    parts.join(" · ")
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

fn next_instance(owner: &DocumentTab, cx: &mut App) {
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

/// One secret field of the selected instance. A value comes from the
/// clipboard and goes straight to the credential service: it is never shown
/// or placed in a text field.
fn secret_row(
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

/// Opens the External MCP setup guide beside this window's panes.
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
        return Some((guide(window_id, theme, viewer, cx), px(WIDTH)));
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
        return None;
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
    let instance_id = runtime::selected_for(&owner, cx).unwrap_or_default();
    let instance_name = Some(&instance_id)
        .and_then(|id| assistant.instances.as_ref()?.iter().find(|i| &i.id == id))
        .map(|i| i.display_name.clone());
    let busy = conversation.is_some_and(|c| c.busy());
    let secret_rows: Vec<AnyElement> = assistant
        .secrets
        .get(&instance_id)
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, (name, secret))| secret_row(&instance_id, index, name, secret, theme, cx))
        .collect();
    let buttons = panel.buttons.clone();
    let field = panel.field.clone();
    let scroll = panel.scroll.clone();
    let panel_copied = panel.copied;
    let target = std::rc::Rc::new(target);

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
                let images = message.images.join(", ");
                let mut spoken = if who.is_empty() {
                    body.clone()
                } else {
                    format!("{who}: {body}")
                };
                if !images.is_empty() {
                    spoken = format!(
                        "{spoken} · {}: {images}",
                        text(cx, "assistant.imageAttachments")
                    );
                }
                let can_copy = !matches!(message.role, Role::Notice) && !body.trim().is_empty();
                let is_copied = panel_copied == Some(CopiedTarget::Message(index));
                let copy_label = if is_copied {
                    text(cx, "assistant.copyMessageCopied")
                } else {
                    text(cx, "assistant.copyMessage")
                };
                let copy_owner = owner.clone();
                let copy_body = body.clone();
                let rendered_body = if message.role == Role::Assistant {
                    render_markdown(&owner, index, &body, panel_copied, cx)
                } else {
                    div()
                        .text_sm()
                        .text_color(color)
                        .whitespace_normal()
                        .child(body)
                        .into_any_element()
                };
                messages = messages.child(
                    div()
                        .id(("assistant-message", index))
                        .role(A11y::ListItem)
                        .aria_label(SharedString::from(spoken))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .when(!who.is_empty() || can_copy, |d| {
                            d.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(div().text_xs().text_color(theme.muted).child(who))
                                    .when(can_copy, |row| {
                                        row.child(secret_control(
                                            ("assistant-copy-message", index),
                                            copy_label.clone(),
                                            theme,
                                            move |_, cx| {
                                                copy_transcript_text(
                                                    &copy_owner,
                                                    CopiedTarget::Message(index),
                                                    copy_body.clone(),
                                                    cx,
                                                );
                                            },
                                            copy_label,
                                        ))
                                    }),
                            )
                        })
                        .child(rendered_body)
                        .when(!images.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted)
                                    .child(format!("🖼 {images}")),
                            )
                        }),
                );
            }
        }
    }
    // A steer waits, shown, until the interrupted turn settles.
    for (index, queued) in conversation
        .map(|c| c.queued())
        .unwrap_or_default()
        .into_iter()
        .enumerate()
    {
        let who = text(cx, "assistant.roleUser");
        let line = format!("{who} · {}", text(cx, "assistant.sending"));
        messages = messages.child(
            div()
                .id(("assistant-queued", index))
                .role(A11y::ListItem)
                .aria_label(SharedString::from(format!("{line}: {queued}")))
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().text_color(theme.muted).child(line))
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(queued.to_owned()),
                ),
        );
    }
    if let Some(conversation) = conversation.filter(|c| !c.tool_history.is_empty()) {
        let trail = conversation.tool_history.join(" → ");
        messages = messages.child(
            div()
                .id("assistant-tool-activity")
                .role(A11y::Status)
                .aria_label(SharedString::from(trail.clone()))
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.overlay)
                .text_xs()
                .text_color(theme.muted)
                .whitespace_normal()
                .child(trail),
        );
    }
    if let Some(conversation) = conversation.filter(|c| c.busy()) {
        let working = busy_status_text(&conversation.status, conversation.tool.as_deref(), cx);
        let show_tool =
            conversation.tool.is_some() && !matches!(conversation.status, Status::Stopping);
        messages = messages.child(
            div()
                .id("assistant-status")
                .role(A11y::Status)
                .aria_label(SharedString::from(working.clone()))
                .px_2()
                .py_1()
                .rounded_md()
                .when(show_tool, |d| {
                    d.border_1().border_color(theme.primary).bg(theme.selected)
                })
                .text_xs()
                .text_color(if show_tool {
                    theme.primary
                } else {
                    theme.muted
                })
                .child(working),
        );
    }

    let close_target = owner.clone();
    let close_viewer = target.viewer.clone();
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
        .child(
            crate::ui::IconButton::new("assistant-close", "ph:x", text(cx, "assistant.close"))
                .size(px(28.))
                .icon_size(px(18.))
                .icon_color(theme.primary)
                .hover_bg(theme.selected)
                .focus_handle(buttons[3].clone())
                .on_click(move |_, window, cx| {
                    set_open(&close_target, Some(&close_viewer), false, window, cx)
                }),
        );
    let provider_label = format!(
        "{}: {}",
        text(cx, "assistant.provider"),
        instance_name
            .clone()
            .unwrap_or_else(|| text(cx, "assistant.instanceMissing"))
    );
    let new_target = target.clone();
    let provider_owner = owner.clone();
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
        );
    let act_target = target.clone();
    let draft_empty = field.read(cx).entry().is_none_or(|t| t.trim().is_empty());
    let pasted: Vec<(u64, String, std::sync::Arc<gpui::Image>)> = panel
        .images
        .iter()
        .map(|i| (i.attachment.id, i.attachment.name.clone(), i.thumb.clone()))
        .collect();
    let composer_error = panel.error.clone();
    let picker_open = panel.picker;
    // While a turn runs, an empty composer stops it and a draft steers it.
    let action = if busy && draft_empty && pasted.is_empty() {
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
        let key = if busy {
            "assistant.sendSteer"
        } else {
            "assistant.send"
        };
        control(
            "assistant-send",
            text(cx, key),
            &buttons[2],
            theme,
            div().text_sm().child(text(cx, key)).into_any_element(),
            move |window, cx| send(&act_target, window, cx),
        )
    };
    let placeholder = if has_document {
        text(cx, "assistant.documentPlaceholder")
    } else {
        text(cx, "assistant.workspacePlaceholder")
    };
    let send_target = target.clone();
    let paste_owner = owner.clone();
    let mut chips = div()
        .id("assistant-images")
        .role(A11y::List)
        .aria_label(SharedString::from(text(cx, "assistant.imageAttachments")))
        .flex()
        .flex_wrap()
        .gap_1();
    for (index, (id, name, thumb)) in pasted.iter().cloned().enumerate() {
        let remove_owner = owner.clone();
        chips = chips.child(
            div()
                .id(("assistant-image", index))
                .role(A11y::ListItem)
                .aria_label(SharedString::from(name.clone()))
                .flex()
                .items_center()
                .gap_1()
                .p_1()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .child(
                    gpui::img(thumb)
                        .size(px(32.))
                        .object_fit(gpui::ObjectFit::Cover),
                )
                .child(div().text_xs().child(name.clone()))
                .child(secret_control(
                    ("assistant-image-remove", index),
                    text(cx, "assistant.removeImageAttachment").replace("{name}", &name),
                    theme,
                    move |window, cx| remove_image(&remove_owner, id, window, cx),
                    "✕".into(),
                )),
        );
    }
    let mut presets = div().flex().flex_wrap().gap_1();
    for (index, (_, label, prompt)) in PRESETS.iter().enumerate() {
        let label = text(cx, label);
        let preset_target = target.clone();
        let sent = label.clone();
        presets = presets.child(secret_control(
            ("assistant-preset", index),
            label.clone(),
            theme,
            move |window, cx| send_preset(&preset_target, sent.clone(), prompt, window, cx),
            label,
        ));
    }
    let picker_owner = owner.clone();
    let summary = model_summary(&owner, cx);
    let model_button = secret_control(
        ("assistant-model-choice", 0),
        format!("{}: {summary}", text(cx, "assistant.model")),
        theme,
        move |_, cx| toggle_picker(&picker_owner, cx),
        summary.clone(),
    );
    let persisted_width = cx.global::<Settings>().active.assistant_width as f32;
    let drag_state = window.use_state(cx, |_, _| None::<(f32, f32, f32)>);
    let panel_width = drag_state
        .read(cx)
        .map(|(_, _, live)| live)
        .unwrap_or(persisted_width);
    sync_composer_width(&field, panel_width, cx);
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
        .when(has_document, |d| d.child(presets))
        .when(!pasted.is_empty(), |d| d.child(chips))
        .when(has_document, |d| d.child(field.clone()))
        .when_some(composer_error, |d, error| {
            d.child(
                div()
                    .id("assistant-composer-error")
                    .role(A11y::Alert)
                    .aria_label(SharedString::from(error.clone()))
                    .text_xs()
                    .text_color(theme.warning)
                    .whitespace_normal()
                    .child(error),
            )
        })
        .when(picker_open, |d| d.child(picker(&owner, theme, cx)))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .child(model_button),
                )
                .child(action),
        )
        .capture_action(move |_: &crate::field::Paste, _, cx| {
            if paste_image(&paste_owner, cx) {
                cx.stop_propagation();
            }
        })
        .on_action(move |_: &SendMessage, window, cx| {
            send(&send_target, window, cx);
        });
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
                    .flex()
                    .flex_col()
                    .bg(theme.chrome)
                    .text_color(theme.text)
                    .on_action({
                        let action_viewer = target.viewer.clone();
                        move |_: &ClosePanel, window, cx| {
                            set_open(&owner, Some(&action_viewer), false, window, cx)
                        }
                    })
                    .on_action(|_: &PanelNext, window, cx| window.focus_next(cx))
                    .on_action(|_: &PanelPrevious, window, cx| window.focus_prev(cx))
                    .child(header)
                    .child(tools)
                    .children(secret_rows)
                    .child(messages)
                    .child(composer),
            )
            .into_any_element(),
        px(panel_width + 4.0),
    ))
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
            set_open(&owner, None, true, window, cx);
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

    #[gpui::test]
    fn a_pasted_image_attaches_and_is_removed_before_sending(cx: &mut gpui::TestAppContext) {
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
            set_open(&owner, None, true, window, cx);
            let mut png = Vec::new();
            image::RgbImage::new(2, 2)
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .unwrap();
            let clip = |bytes: Vec<u8>, format| {
                gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(format, bytes))
            };
            cx.write_to_clipboard(clip(png.clone(), gpui::ImageFormat::Png));
            assert!(paste_image(&owner, cx));
            assert!(paste_image(&owner, cx));
            let names: Vec<String> = cx.global::<Assistant>().panels[&owner]
                .images
                .iter()
                .map(|i| i.attachment.name.clone())
                .collect();
            assert_eq!(names, ["Image 1", "Image 2"]);
            let first = cx.global::<Assistant>().panels[&owner].images[0]
                .attachment
                .id;
            remove_image(&owner, first, window, cx);
            assert_eq!(cx.global::<Assistant>().panels[&owner].images.len(), 1);
            // A broken image is refused with Electron's message; text pastes as text.
            cx.write_to_clipboard(clip(b"broken".to_vec(), gpui::ImageFormat::Png));
            assert!(paste_image(&owner, cx));
            let panel = &cx.global::<Assistant>().panels[&owner];
            assert_eq!(panel.images.len(), 1);
            assert_eq!(panel.error.as_deref(), Some("Could not read Image 2."));
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("words".into()));
            assert!(!paste_image(&owner, cx));
        });
    }

    #[test]
    fn presets_carry_electrons_workflows() {
        for (_, _, prompt) in PRESETS {
            assert!(workflow(prompt).len() > 900, "{prompt}");
        }
        assert!(
            workflow("evb_rebuild_verified_bookmarks")
                .starts_with("Build or correct PDF bookmarks")
        );
        assert!(
            workflow("evb_number_pages_from_printed_pages")
                .starts_with("Reconstruct the PDF page labels")
        );
        assert!(
            workflow("evb_check_document_prep")
                .starts_with("Check whether the active EVB Viewer document")
        );
    }

    #[gpui::test]
    fn assistant_markdown_renders_via_ui_markdown_wrapper(cx: &mut gpui::TestAppContext) {
        let owner = DocumentTab {
            tab: "tab-md".into(),
            document: Some(1),
        };
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        struct MarkdownHost {
            owner: DocumentTab,
        }
        impl gpui::Render for MarkdownHost {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                let md = "# Title\n\nIntro with **bold**, `code` and [link](https://example.org).\n\n- Bullet one\n2. Numbered\n> Quoted\n\n```rust\nfn main() {}\n```";
                div().size_full().child(render_markdown(
                    &self.owner,
                    0,
                    md,
                    Some(CopiedTarget::Code(0, 0)),
                    cx,
                ))
            }
        }
        let (_, visual) = cx.add_window_view(move |_, _| MarkdownHost { owner });
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
    }

    #[gpui::test]
    fn choosing_a_provider_in_one_tab_leaves_the_other_tabs_alone(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let tab = |name: &str, document| DocumentTab {
            tab: name.into(),
            document: Some(document),
        };
        let (a, b, later) = (tab("tab-a", 1), tab("tab-b", 2), tab("tab-c", 3));
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            runtime::install_with(Some(dir.path().to_path_buf()), false, Vec::new(), cx);
            ensure(&a, cx);
            ensure(&b, cx);
            runtime::load_instances(cx);
            let chosen = |owner, cx: &App| runtime::selected_for(owner, cx).unwrap();
            assert_eq!(chosen(&a, cx), "codex");

            next_instance(&b, cx);
            assert_eq!(chosen(&a, cx), "codex");
            assert_eq!(chosen(&b, cx), "claude");
            // A new tab starts with the last choice.
            ensure(&later, cx);
            assert_eq!(chosen(&later, cx), "claude");

            next_instance(&a, cx);
            assert_eq!(chosen(&a, cx), "claude");
            assert_eq!(chosen(&later, cx), "claude");
            next_instance(&a, cx);
            assert_eq!(chosen(&later, cx), "claude");
            assert_eq!(chosen(&b, cx), "claude");
        });
    }

    #[gpui::test]
    fn per_tab_model_choice_and_favorites_persist_across_reload(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().to_path_buf();
        let tab_a = DocumentTab {
            tab: "tab-a".into(),
            document: Some(1),
        };
        let tab_b = DocumentTab {
            tab: "tab-b".into(),
            document: Some(2),
        };
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            runtime::install_with(Some(profile.clone()), false, Vec::new(), cx);
            ensure(&tab_a, cx);
            ensure(&tab_b, cx);

            // Initially both tabs start from default (None). Switching Tab A freezes Tab B.
            runtime::update_choice(&tab_a, "codex", cx, |c| {
                c.model = Some("gpt-6.1-sol".into());
                c.effort = Some("high".into());
                c.fast = true;
            });
            assert_eq!(
                runtime::choice_for(&tab_a, "codex", cx).model.as_deref(),
                Some("gpt-6.1-sol")
            );
            assert_eq!(runtime::choice_for(&tab_b, "codex", cx).model, None);

            // Switch Tab B independently; Tab A keeps its own choice.
            runtime::update_choice(&tab_b, "codex", cx, |c| {
                c.model = Some("gpt-5-mini".into());
            });
            assert_eq!(
                runtime::choice_for(&tab_a, "codex", cx).model.as_deref(),
                Some("gpt-6.1-sol")
            );
            assert_eq!(
                runtime::choice_for(&tab_b, "codex", cx).model.as_deref(),
                Some("gpt-5-mini")
            );

            // Toggle favorite and verify on-disk persistence for next launch (W38).
            runtime::toggle_favorite("codex", "gpt-6.1-sol", cx);
            assert!(runtime::is_favorite("codex", "gpt-6.1-sol", cx));
        });

        let reloaded = models::Preferences::load(&profile);
        assert_eq!(
            reloaded
                .choices
                .get("codex")
                .and_then(|c| c.model.as_deref()),
            Some("gpt-5-mini")
        );
        assert!(models::Preferences::is_favorite(
            &reloaded.favorites,
            "codex",
            "gpt-6.1-sol"
        ));
    }

    #[gpui::test]
    fn copy_message_writes_transcript_text_to_clipboard(cx: &mut gpui::TestAppContext) {
        let tab = DocumentTab {
            tab: "tab-copy".into(),
            document: Some(3),
        };
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            runtime::install_with(None, false, Vec::new(), cx);
            ensure(&tab, cx);
            copy_transcript_text(&tab, CopiedTarget::Message(0), "Hello **world**".into(), cx);
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some("Hello **world**".into())
            );
            assert_eq!(
                cx.global::<Assistant>().panels[&tab].copied,
                Some(CopiedTarget::Message(0))
            );
        });
    }

    #[gpui::test]
    fn stopping_status_uses_ongoing_copy_instead_of_past_tense_interrupted(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            assert_eq!(busy_status_text(&Status::Starting, None, cx), "Working");
            assert_eq!(
                busy_status_text(&Status::Streaming, Some("read_pages"), cx),
                "Working · read_pages"
            );
            let stopping = busy_status_text(&Status::Stopping, Some("read_pages"), cx);
            assert_eq!(stopping, "Stopping…");
            assert_ne!(stopping, text(cx, "assistant.interrupted"));

            for locale in ["de", "fr", "ru"] {
                Settings::set_preference(
                    PreferenceEdit::Locale(crate::shell::catalog::language(locale)),
                    cx,
                );
                let localized = busy_status_text(&Status::Stopping, None, cx);
                assert_ne!(localized, "assistant.stopping", "missing key for {locale}");
                assert_ne!(
                    localized,
                    text(cx, "assistant.interrupted"),
                    "{locale} stopping status must differ from past-tense interrupted"
                );
            }
        });
    }

    #[gpui::test]
    fn composer_width_tracks_saved_and_resized_panel_width(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let options = crate::viewport::Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: std::time::Duration::ZERO,
            edits: None,
            memory: None,
        };
        let viewer_options = options.clone();
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
            Settings::set_preference(PreferenceEdit::AssistantWidth(520.0), cx);
            crate::ui::install(cx);
            let recent = crate::workspace::recent::Recent::load(None, false).unwrap();
            crate::workspace::session::install(None, None, recent, options, (800., 600.), cx);
            runtime::install_with(Some(dir.path().to_path_buf()), true, Vec::new(), cx);
            assert!(runtime::enabled(cx));
        });

        struct MountHost {
            viewer: Entity<Viewer>,
        }
        impl gpui::Render for MountHost {
            fn render(
                &mut self,
                window: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                let mounted = mount(
                    Some("tab-resize".into()),
                    Some(self.viewer.clone()),
                    window,
                    cx,
                );
                div()
                    .size_full()
                    .children(mounted.map(|(element, _)| element))
            }
        }

        let (_, visual) = cx.add_window_view(move |window, cx| {
            let viewer = cx.new(|cx| {
                Viewer::tab(
                    viewer_options,
                    crate::viewport::TabSeed {
                        tab_id: Some("tab-resize".into()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            MountHost { viewer }
        });

        let owner = DocumentTab {
            tab: "tab-resize".into(),
            document: None,
        };
        visual.update(|window, cx| {
            ensure(&owner, cx);
            // Created at the saved 520 px width instead of hardcoded 384 px.
            assert_eq!(
                cx.global::<Assistant>().panels[&owner]
                    .field
                    .read(cx)
                    .layout_width(),
                composer_field_width(520.0)
            );

            set_open(&owner, None, true, window, cx);
            window.draw(cx).clear(cx);
            assert_eq!(
                cx.global::<Assistant>().panels[&owner]
                    .field
                    .read(cx)
                    .layout_width(),
                composer_field_width(520.0)
            );

            // Narrowing to the minimum width shrinks the composer to fit.
            Settings::set_preference(PreferenceEdit::AssistantWidth(ASSISTANT_WIDTH_MIN), cx);
            window.draw(cx).clear(cx);
            assert_eq!(
                cx.global::<Assistant>().panels[&owner]
                    .field
                    .read(cx)
                    .layout_width(),
                composer_field_width(ASSISTANT_WIDTH_MIN as f32)
            );

            // Widening to the maximum width expands the composer with the panel.
            Settings::set_preference(PreferenceEdit::AssistantWidth(ASSISTANT_WIDTH_MAX), cx);
            window.draw(cx).clear(cx);
            assert_eq!(
                cx.global::<Assistant>().panels[&owner]
                    .field
                    .read(cx)
                    .layout_width(),
                composer_field_width(ASSISTANT_WIDTH_MAX as f32)
            );
        });
    }

    #[gpui::test]
    fn control_focus_ring_does_not_shift_bounds(cx: &mut gpui::TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;

        struct FocusHost {
            first: FocusHandle,
            second: FocusHandle,
            bounds: Rc<RefCell<Vec<gpui::Bounds<gpui::Pixels>>>>,
        }
        impl Render for FocusHost {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let theme = Theme::new(cx.global::<Settings>().active.dark);
                let bounds = self.bounds.clone();
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(control(
                        "preset-a",
                        "Preset A".into(),
                        &self.first,
                        theme,
                        div().child("Preset A").into_any_element(),
                        |_, _| {},
                    ))
                    .child(control(
                        "preset-b",
                        "Preset B".into(),
                        &self.second,
                        theme,
                        div().child("Preset B").into_any_element(),
                        |_, _| {},
                    ))
                    .on_children_prepainted(move |children, _, _| {
                        *bounds.borrow_mut() = children;
                    })
            }
        }

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let bounds = Rc::new(RefCell::new(Vec::new()));
        let bounds_ref = bounds.clone();
        let (host, visual) = cx.add_window_view(move |_, cx| FocusHost {
            first: cx.focus_handle(),
            second: cx.focus_handle(),
            bounds: bounds_ref,
        });

        let before = visual.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
            bounds.borrow().clone()
        });
        assert_eq!(before.len(), 2);

        let after = visual.update(|window, cx| {
            let first = host.read(cx).first.clone();
            window.focus(&first, cx);
            window.refresh();
            window.draw(cx).clear(cx);
            bounds.borrow().clone()
        });
        assert_eq!(after.len(), 2);
        for (idx, (a, b)) in before.iter().zip(after.iter()).enumerate() {
            assert!(
                (f32::from(a.origin.x) - f32::from(b.origin.x)).abs() <= 0.5
                    && (f32::from(a.origin.y) - f32::from(b.origin.y)).abs() <= 0.5
                    && (f32::from(a.size.width) - f32::from(b.size.width)).abs() <= 0.5
                    && (f32::from(a.size.height) - f32::from(b.size.height)).abs() <= 0.5,
                "focusing preset button shifted control {idx}: before={a:?} after={b:?}"
            );
        }
    }

    #[gpui::test]
    fn closed_panel_mounts_no_strip_and_toggle_updates_open_state_and_focus(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let options = crate::viewport::Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: std::time::Duration::ZERO,
            edits: None,
            memory: None,
        };
        let viewer_options = options.clone();
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
            crate::ui::install(cx);
            let recent = crate::workspace::recent::Recent::load(None, false).unwrap();
            crate::workspace::session::install(None, None, recent, options, (800., 600.), cx);
            runtime::install_with(Some(dir.path().to_path_buf()), true, Vec::new(), cx);
            assert!(runtime::enabled(cx));
        });

        struct ToggleHost {
            viewer: Entity<Viewer>,
            last_mounted_width: Option<gpui::Pixels>,
        }
        impl gpui::Render for ToggleHost {
            fn render(
                &mut self,
                window: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                let viewer_focus = self.viewer.read(cx).focus_handle(cx);
                let mounted = mount(
                    Some("tab-no-strip".into()),
                    Some(self.viewer.clone()),
                    window,
                    cx,
                );
                self.last_mounted_width = mounted.as_ref().map(|(_, width)| *width);
                div()
                    .track_focus(&viewer_focus)
                    .size_full()
                    .children(mounted.map(|(element, _)| element))
            }
        }

        let (host, visual) = cx.add_window_view(move |window, cx| {
            let viewer = cx.new(|cx| {
                Viewer::tab(
                    viewer_options,
                    crate::viewport::TabSeed {
                        tab_id: Some("tab-no-strip".into()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            ToggleHost {
                viewer,
                last_mounted_width: None,
            }
        });

        visual.update(|window, cx| {
            let viewer = host.read(cx).viewer.clone();
            window.draw(cx).clear(cx);
            // Closed panel must mount nothing (no 36 px right-edge strip).
            assert!(!is_open("tab-no-strip", viewer.read(cx), cx));
            assert_eq!(host.read(cx).last_mounted_width, None);

            // Toggling opens the panel, updates `is_open`, mounts full width, and focuses composer.
            toggle(
                Some("tab-no-strip".into()),
                Some(viewer.clone()),
                window,
                cx,
            );
            window.draw(cx).clear(cx);
            assert!(is_open("tab-no-strip", viewer.read(cx), cx));
            let width = host
                .read(cx)
                .last_mounted_width
                .expect("open panel must mount");
            assert!(width >= px(ASSISTANT_WIDTH_MIN as f32));

            // Toggling again closes the panel, mounts nothing, and returns focus to the viewer.
            toggle(
                Some("tab-no-strip".into()),
                Some(viewer.clone()),
                window,
                cx,
            );
            window.draw(cx).clear(cx);
            assert!(!is_open("tab-no-strip", viewer.read(cx), cx));
            assert_eq!(host.read(cx).last_mounted_width, None);
            assert!(viewer.read(cx).focus_handle(cx).is_focused(window));
        });
    }
}
